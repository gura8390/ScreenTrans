//! MCP 服务（Streamable HTTP，仅本机 127.0.0.1），JSON-RPC 2.0：initialize / tools/list / tools/call。

use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::{Value, json};
use tiny_http::{Header, Response, Server};

use crate::model::{ModelMsg, MODEL_ID};
use crate::shared::{AppCommand, Notify, Shared};

pub struct McpHandle {
    shutdown: Arc<AtomicBool>,
    server: Arc<Server>,
    join: Option<JoinHandle<()>>,
}

impl McpHandle {
    pub fn stop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        self.server.unblock();
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for McpHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn spawn_mcp(
    shared: Arc<Shared>,
    port: u16,
    notify: Notify,
) -> Result<(McpHandle, String), String> {
    let addr = format!("127.0.0.1:{port}");
    let server = Arc::new(Server::http(&addr).map_err(|e| format!("MCP 端口 {port} 监听失败：{e}"))?);
    let url = format!("http://127.0.0.1:{port}/mcp");
    let shutdown = Arc::new(AtomicBool::new(false));
    let sd = shutdown.clone();
    let srv = server.clone();
    let join = std::thread::Builder::new()
        .name("mcp".into())
        .spawn(move || {
            loop {
                if sd.load(Ordering::SeqCst) {
                    break;
                }
                // 阻塞式接收：无请求时线程完全休眠（空闲零唤醒）
                match srv.recv() {
                    Ok(req) => {
                        if sd.load(Ordering::SeqCst) {
                            let _ = req.respond(Response::empty(503));
                            break;
                        }
                        handle_request(req, &shared, &notify);
                    }
                    Err(_) => {
                        if sd.load(Ordering::SeqCst) {
                            break;
                        }
                    }
                }
            }
        })
        .map_err(|e| format!("MCP 线程启动失败：{e}"))?;
    Ok((
        McpHandle {
            shutdown,
            server,
            join: Some(join),
        },
        url,
    ))
}

fn respond_json(req: tiny_http::Request, status: u16, body: &Value) {
    let text = body.to_string();
    let header = Header::from_bytes("Content-Type", "application/json; charset=utf-8").unwrap();
    let _ = req.respond(
        Response::from_string(text)
            .with_status_code(status)
            .with_header(header),
    );
}

fn handle_request(req: tiny_http::Request, shared: &Arc<Shared>, notify: &Notify) {
    let mut req = req;
    let url = req.url().to_string();
    let path = url.split('?').next().unwrap_or("");
    if path != "/mcp" && path != "/mcp/" {
        respond_json(
            req,
            404,
            &json!({"jsonrpc":"2.0","id":null,"error":{"code":-32601,"message":"未找到接口，MCP 端点位于 /mcp"}}),
        );
        return;
    }
    if *req.method() != tiny_http::Method::Post {
        respond_json(
            req,
            405,
            &json!({"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"仅支持 POST /mcp（Streamable HTTP）"}}),
        );
        return;
    }
    let mut body = String::new();
    if let Err(e) = req.as_reader().take(8 * 1024 * 1024).read_to_string(&mut body) {
        respond_json(
            req,
            400,
            &json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":format!("读取请求失败：{e}")}}),
        );
        return;
    }
    let rpc: Value = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(e) => {
            respond_json(
                req,
                400,
                &json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":format!("JSON 解析失败：{e}")}}),
            );
            return;
        }
    };
    let id = rpc.get("id").cloned();
    let method = rpc.get("method").and_then(|m| m.as_str()).unwrap_or("");
    if id.is_none() {
        // 通知类消息（如 notifications/initialized）不需要响应体
        let _ = req.respond(Response::empty(202));
        return;
    }
    let result: Result<Value, (i64, String)> = match method {
        "initialize" => Ok(json!({
            "protocolVersion": "2025-03-26",
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "ScreenTrans", "version": env!("CARGO_PKG_VERSION") },
            "instructions": "屏幕实译：日文 Galgame 选区实时翻译覆盖工具的本地 MCP 服务。"
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_defs() })),
        "tools/call" => {
            let params = rpc.get("params").cloned().unwrap_or(json!({}));
            let name = params
                .get("name")
                .and_then(|n| n.as_str())
                .unwrap_or("")
                .to_string();
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            Ok(wrap_tool_result(call_tool(&name, &args, shared, notify)))
        }
        other => Err((-32601, format!("未知方法：{other}"))),
    };
    let response = match result {
        Ok(r) => json!({"jsonrpc":"2.0","id":id, "result": r}),
        Err((code, message)) => json!({"jsonrpc":"2.0","id":id, "error":{"code":code,"message":message}}),
    };
    respond_json(req, 200, &response);
}

fn call_tool(
    name: &str,
    args: &Value,
    shared: &Arc<Shared>,
    notify: &Notify,
) -> Result<Value, String> {
    if name == "translate_text" {
        let text = args
            .get("text")
            .and_then(|t| t.as_str())
            .ok_or_else(|| "缺少 text 参数".to_string())?;
        let history = args.get("history").and_then(|t| t.as_str()).unwrap_or("");
        let max_tokens = shared.config_snapshot().max_tokens;
        let tx = shared
            .model_tx
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| "模型通道未就绪".to_string())?;
        let (rtx, rrx) = std::sync::mpsc::channel::<Result<String, String>>();
        tx.send(ModelMsg::Translate {
            text: text.to_string(),
            history: history.to_string(),
            max_tokens,
            reply: rtx,
        })
        .map_err(|_| "模型进程已退出".to_string())?;
        let tr = rrx
            .recv_timeout(Duration::from_secs(75))
            .map_err(|_| "翻译超时".to_string())??;
        shared.touch_activity();
        return Ok(json!({"model": MODEL_ID, "translation": tr}));
    }
    // 其余工具交给 UI 线程执行，保证与界面状态同步
    let (tx, rx) = std::sync::mpsc::channel::<Result<Value, String>>();
    let app_tx = shared
        .app_tx
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| "界面通道未就绪".to_string())?;
    app_tx
        .send(AppCommand {
            tool: name.to_string(),
            args: args.clone(),
            reply: tx,
        })
        .map_err(|_| "界面通道已关闭".to_string())?;
    (notify)();
    let res = rx
        .recv_timeout(Duration::from_secs(60))
        .map_err(|_| "界面未响应".to_string())?;
    // translation_start 的 OCR 探测与启动在流水线线程完成：在 MCP 线程等待最终状态，
    // 失败时如实返回错误（isError: true），成功时返回 pipeline=running。
    if name == "translation_start" {
        let mut val = res?;
        let deadline = std::time::Instant::now() + Duration::from_millis(4500);
        loop {
            let st = shared.status_snapshot();
            if st.pipeline != "starting" || std::time::Instant::now() >= deadline {
                if st.pipeline != "running" && !st.pipeline_error.is_empty() {
                    return Err(st.pipeline_error);
                }
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("pipeline".into(), serde_json::Value::String(st.pipeline.clone()));
                    obj.insert("pipeline_error".into(), serde_json::Value::String(st.pipeline_error.clone()));
                }
                return Ok(val);
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    }
    res
}

pub fn tool_result_ok(value: Value) -> Value {
    json!({
        "content": [{"type": "text", "text": value.to_string()}],
        "structuredContent": value,
        "isError": false
    })
}

pub fn tool_result_err(message: &str) -> Value {
    json!({
        "content": [{"type": "text", "text": format!("[错误] {message}")}],
        "isError": true
    })
}

/// 把 call_tool 的 Result 包成 MCP tools/call 结果对象。
pub fn wrap_tool_result(r: Result<Value, String>) -> Value {
    match r {
        Ok(v) => tool_result_ok(v),
        Err(e) => tool_result_err(&e),
    }
}

fn tool_defs() -> Value {
    let empty = || json!({"type":"object","properties":{}});
    json!([
        {"name":"app_get_status","description":"读取应用总体状态：模型、本地 OCR、选区、翻译流水线、覆盖层与服务地址。","inputSchema": empty()},
        {"name":"model_start","description":"加载并启动本地翻译模型（zhiyi-ime-translator-0.5B，llama-server）。等同点击「启动模型」。","inputSchema": empty()},
        {"name":"model_stop","description":"关闭本地翻译模型进程。等同点击「关闭模型」。","inputSchema": empty()},
        {"name":"region_select","description":"进入屏幕选区模式，由用户在屏幕上拖动选择翻译区域。等同点击「选择区域」。","inputSchema": empty()},
        {"name":"region_set","description":"直接设置翻译区域（物理像素坐标），不经过鼠标拖选。","inputSchema":{"type":"object","properties":{"x":{"type":"integer","description":"左上角 X（物理像素）"},"y":{"type":"integer","description":"左上角 Y（物理像素）"},"width":{"type":"integer","minimum":8,"description":"宽度（像素）"},"height":{"type":"integer","minimum":8,"description":"高度（像素）"}},"required":["x","y","width","height"]}},
        {"name":"region_clear","description":"清除翻译区域；若正在翻译则先停止翻译并隐藏覆盖层。","inputSchema": empty()},
        {"name":"translation_start","description":"开始实时翻译：要求模型已就绪、已设置区域，且本机 OCR HTTP 服务在线（仅探测，不启动 OCR）。","inputSchema": empty()},
        {"name":"translation_stop","description":"停止实时翻译并隐藏覆盖层，保留翻译区域与已加载模型。","inputSchema": empty()},
        {"name":"get_translations","description":"读取译文记录列表。","inputSchema":{"type":"object","properties":{"limit":{"type":"integer","minimum":1,"maximum":10000,"description":"最多返回条数，默认 100"}}}},
        {"name":"get_current_frame","description":"读取最近一次识别到的段落（原文、译文、矩形、状态、耗时）。","inputSchema": empty()},
        {"name":"translate_text","description":"直接调用翻译引擎翻译一段日文（调试用）。","inputSchema":{"type":"object","properties":{"text":{"type":"string","description":"日文文本"},"history":{"type":"string","description":"可选的前文 Context"}},"required":["text"]}},
        {"name":"ocr_probe","description":"探测本机 OCR HTTP 服务是否在线（不会启动或结束 OCR 进程）。","inputSchema": empty()},
        {"name":"ocr_current","description":"对当前翻译区域截屏并执行一次 OCR，返回识别到的文本行（不会启动 OCR 进程）。","inputSchema": empty()},
        {"name":"get_config","description":"读取全部配置。","inputSchema": empty()},
        {"name":"update_config","description":"按字段局部更新配置并持久化（字段名同 get_config 返回的键；可直接传键值，也可放在 patch 对象中）。","inputSchema":{"type":"object","properties":{"patch":{"type":"object","description":"要修改的配置键值对"}},"additionalProperties":true}},
        {"name":"window_show","description":"显示并聚焦主窗口。","inputSchema": empty()},
        {"name":"window_hide","description":"隐藏主窗口到系统托盘。","inputSchema": empty()},
        {"name":"app_exit","description":"退出应用：停止模型、隐藏覆盖层、移除托盘图标。","inputSchema": empty()}
    ])
}
