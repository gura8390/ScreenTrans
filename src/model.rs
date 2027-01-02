//! 翻译模型进程管理：启动/停止 llama-server，调用 /completion 完成日→中翻译。

use std::fs::OpenOptions;
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use serde_json::json;

use crate::config::Config;
use crate::http;
use crate::shared::Shared;

pub const MODEL_ID: &str = "zhiyi-0.5b";
pub const MODEL_NAME: &str = "zhiyi-ime-translator-0.5B";
pub const MODEL_VARIANT: &str = "V5-1226 · Q4_K_M · 470M 参数";
pub const GGUF_REL: &str = "runtime/models/zhiyi-mt-v5-1226-Q4_K_M.gguf";
pub const GGUF_SHA256: &str = "33aa67c7abf3b9edf1e61383921c9e39bc7b1653de999ce1a47beda275c9e309";
pub const GGUF_BYTES: u64 = 321_517_856;

pub enum ModelMsg {
    Start { cfg: Config },
    Stop,
    Translate {
        text: String,
        history: String,
        max_tokens: u32,
        reply: Sender<Result<String, String>>,
    },
    /// 停止翻译后收缩 llama-server 的工作集（释放文件缓存页，不卸载模型）。
    Trim,
    /// 监控线程检测到 llama-server 进程已经退出（崩溃/被外部结束）；携带子进程 PID 以丢弃过期信号。
    Crashed(u32),
    Shutdown,
}

struct Running {
    child: Child,
    port: u16,
}

/// 仅当崩溃信号携带的 PID 与当前运行的子进程一致时才取走它；过期信号（快速停启后旧监控线程迟到）返回 None 并保留 running。
fn take_crashed_if_pid(running: &mut Option<Running>, pid: u32) -> Option<Running> {
    if running.as_ref().map(|r| r.child.id()) == Some(pid) {
        running.take()
    } else {
        None
    }
}

enum WaitOutcome {
    Ready,
    Stopped,
    Shutdown,
    Failed(String),
}

pub fn spawn_model_worker(shared: Arc<Shared>) -> (Sender<ModelMsg>, std::thread::JoinHandle<()>) {
    let (tx, rx) = std::sync::mpsc::channel::<ModelMsg>();
    let self_tx = tx.clone();
    let handle = std::thread::Builder::new()
        .name("model-worker".into())
        .spawn(move || worker_loop(shared, rx, self_tx))
        .expect("spawn model worker");
    (tx, handle)
}

/// 阻塞监控 llama-server 进程句柄：进程退出时向 worker 发送 `Crashed`。
/// 使用独立线程阻塞在 `WaitForSingleObject`，空闲零 CPU；句柄用 DuplicateHandle 复制，避免与 Child 所有权竞争。
fn spawn_crash_monitor(child: &Child, tx: Sender<ModelMsg>) {
    let pid = child.id();
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::{
            CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE,
        };
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcess, INFINITE, WaitForSingleObject,
        };
        unsafe {
            let src = child.as_raw_handle() as HANDLE;
            let mut dup: HANDLE = std::ptr::null_mut();
            let ok = DuplicateHandle(
                GetCurrentProcess(),
                src,
                GetCurrentProcess(),
                &mut dup,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            );
            if ok == 0 || dup.is_null() {
                return;
            }
            let dup_addr = dup as usize;
            let _ = std::thread::Builder::new()
                .name("model-monitor".into())
                .spawn(move || {
                    let handle = dup_addr as HANDLE;
                    WaitForSingleObject(handle, INFINITE);
                    CloseHandle(handle);
                    let _ = tx.send(ModelMsg::Crashed(pid));
                });
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (child, tx);
    }
}

fn worker_loop(shared: Arc<Shared>, rx: Receiver<ModelMsg>, self_tx: Sender<ModelMsg>) {
    let mut running: Option<Running> = None;
    loop {
        let msg = match rx.recv() {
            Ok(m) => m,
            Err(_) => break,
        };
        match msg {
            ModelMsg::Start { cfg } => {
                if running.is_some() {
                    continue;
                }
                shared.set_status(|s| {
                    s.model_phase = "starting".into();
                    s.model_error.clear();
                });
                match start_server(&cfg) {
                    Ok(mut r) => {
                        shared
                            .model_pid
                            .store(r.child.id(), std::sync::atomic::Ordering::SeqCst);
                        let outcome = wait_ready(&mut r.child, r.port, &rx);
                        match outcome {
                            WaitOutcome::Ready => {
                                shared.touch_activity();
                                shared.set_status(|s| {
                                    s.model_phase = "ready".into();
                                    s.model_error.clear();
                                    s.model_port = r.port;
                                });
                                spawn_crash_monitor(&r.child, self_tx.clone());
                                running = Some(r);
                            }
                            WaitOutcome::Stopped => {
                                kill_child(&mut r.child);
                                shared.model_pid.store(0, std::sync::atomic::Ordering::SeqCst);
                                shared.set_status(|s| {
                                    s.model_phase = "stopped".into();
                                    s.model_error.clear();
                                    s.model_port = 0;
                                });
                            }
                            WaitOutcome::Shutdown => {
                                kill_child(&mut r.child);
                                shared.model_pid.store(0, std::sync::atomic::Ordering::SeqCst);
                                break;
                            }
                            WaitOutcome::Failed(e) => {
                                kill_child(&mut r.child);
                                shared.model_pid.store(0, std::sync::atomic::Ordering::SeqCst);
                                shared.set_status(|s| {
                                    s.model_phase = "failed".into();
                                    s.model_error = e;
                                    s.model_port = 0;
                                });
                            }
                        }
                    }
                    Err(e) => {
                        shared.set_status(|s| {
                            s.model_phase = "failed".into();
                            s.model_error = e;
                            s.model_port = 0;
                        });
                    }
                }
            }
            ModelMsg::Stop => {
                if let Some(mut r) = running.take() {
                    kill_child(&mut r.child);
                }
                shared.model_pid.store(0, std::sync::atomic::Ordering::SeqCst);
                crate::winutil::trim_current_process();
                shared.set_status(|s| {
                    s.model_phase = "stopped".into();
                    s.model_error.clear();
                    s.model_port = 0;
                });
            }
            ModelMsg::Trim => {
                if let Some(r) = running.as_ref() {
                    crate::winutil::trim_process(r.child.id());
                }
                crate::winutil::trim_current_process();
            }
            ModelMsg::Crashed(pid) => {
                // 仅当信号指向当前运行的子进程才按崩溃处理；快速停启后旧监控线程迟到的过期信号直接丢弃，
                // 避免误拿走新进程并阻塞在 child.wait() 上。
                if let Some(mut r) = take_crashed_if_pid(&mut running, pid) {
                    let _ = r.child.wait();
                    shared.model_pid.store(0, std::sync::atomic::Ordering::SeqCst);
                    let is_ready = shared.status.lock().unwrap().model_phase == "ready";
                    if is_ready {
                        shared.set_status(|s| {
                            s.model_phase = "failed".into();
                            s.model_error = "本地翻译进程意外退出（详情见 logs/llama-server.log）；请重新点击「启动模型」。".into();
                            s.model_port = 0;
                        });
                    }
                    crate::winutil::trim_current_process();
                }
            }
            ModelMsg::Translate {
                text,
                history,
                max_tokens,
                reply,
            } => match running.as_ref() {
                Some(r) => {
                    let res = translate(r.port, &text, &history, max_tokens);
                    let _ = reply.send(res);
                }
                None => {
                    let _ = reply.send(Err("模型未启动".into()));
                }
            },
            ModelMsg::Shutdown => {
                if let Some(mut r) = running.take() {
                    kill_child(&mut r.child);
                }
                shared.model_pid.store(0, std::sync::atomic::Ordering::SeqCst);
                crate::winutil::trim_current_process();
                break;
            }
        }
    }
}

fn resource_candidates(rel: &str) -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            v.push(dir.join(rel));
            v.push(dir.join("..").join("..").join(rel));
            v.push(dir.join("..").join("..").join("..").join(rel));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        v.push(cwd.join(rel));
    }
    v
}

fn find_resource(rel: &str) -> Option<PathBuf> {
    resource_candidates(rel).into_iter().find(|p| p.exists())
}

fn start_server(cfg: &Config) -> Result<Running, String> {
    let exe_dir = std::env::current_exe()
        .map_err(|e| format!("无法获取程序目录：{e}"))?
        .parent()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let gguf = find_resource(GGUF_REL).ok_or_else(|| {
        format!(
            "未找到模型文件 {}\n请先运行 tools/fetch-runtime.ps1 下载运行时（程序目录或工程根目录下的 runtime/）。",
            exe_dir.join(GGUF_REL).display()
        )
    })?;
    let actual_bytes = std::fs::metadata(&gguf).map(|m| m.len()).unwrap_or(0);
    if actual_bytes != GGUF_BYTES {
        return Err(format!(
            "模型文件大小不符（{} 字节，应为 {} 字节，sha256 {}），请重新运行 tools/fetch-runtime.ps1。",
            actual_bytes, GGUF_BYTES, GGUF_SHA256
        ));
    }
    let server = find_resource("runtime/llama-vulkan/llama-server.exe")
        .or_else(|| find_resource("runtime/llama-cpu/llama-server.exe"))
        .ok_or_else(|| {
            "未找到 llama-server.exe（runtime/llama-vulkan 或 runtime/llama-cpu）".to_string()
        })?;
    let port = pick_port()?;
    let log_path = crate::config::log_dir().join("llama-server.log");
    if let Some(parent) = log_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    // 日志轮转：超过 8 MB 时把当前日志改名为 llama-server.log.1（只保留一份历史），再重新追加
    const LOG_ROTATE_BYTES: u64 = 8 * 1024 * 1024;
    if let Ok(meta) = std::fs::metadata(&log_path) {
        if meta.len() > LOG_ROTATE_BYTES {
            let old = log_path.with_file_name("llama-server.log.1");
            let _ = std::fs::remove_file(&old);
            let _ = std::fs::rename(&log_path, &old);
        }
    }
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .ok();
    let mut cmd = Command::new(&server);
    cmd.arg("-m")
        .arg(&gguf)
        .arg("--host")
        .arg("127.0.0.1")
        .arg("--port")
        .arg(port.to_string())
        .arg("-c")
        .arg(cfg.ctx_size.to_string())
        .arg("-ngl")
        .arg("99")
        // 内存优化参数（实测：提交内存 -116 MB、峰值工作集 -90 MB，延迟不变）：
        // 单槽位、关闭内置 WebUI、KV 缓存 q8_0、FlashAttention。
        .arg("--no-webui")
        .arg("-np")
        .arg("1")
        .arg("-ctk")
        .arg("q8_0")
        .arg("-ctv")
        .arg("q8_0")
        .arg("-fa")
        .arg("on")
        // 空闲 30 秒后进入休眠（释放模型/计算缓冲区，WS 499→120 MB）；下一次请求自动唤醒（实测 ~0.9 s）
        .arg("--sleep-idle-seconds")
        .arg("30")
        .current_dir(server.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| exe_dir.clone()))
        .stdin(Stdio::null());
    match log {
        Some(f) => {
            let f2 = f.try_clone().ok();
            cmd.stdout(Stdio::from(f));
            if let Some(f2) = f2 {
                cmd.stderr(Stdio::from(f2));
            } else {
                cmd.stderr(Stdio::null());
            }
        }
        None => {
            cmd.stdout(Stdio::null());
            cmd.stderr(Stdio::null());
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let child = cmd
        .spawn()
        .map_err(|e| format!("启动 llama-server 失败（{}）：{e}", server.display()))?;
    Ok(Running { child, port })
}

fn pick_port() -> Result<u16, String> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|e| format!("无法分配本地端口：{e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| e.to_string())?
        .port();
    drop(listener);
    Ok(port)
}

fn wait_ready(child: &mut Child, port: u16, rx: &Receiver<ModelMsg>) -> WaitOutcome {
    let deadline = Instant::now() + Duration::from_secs(90);
    let url = format!("http://127.0.0.1:{port}/health");
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            let _ = status;
            return WaitOutcome::Failed(
                "llama-server 提前退出，请查看日志 logs/llama-server.log".into(),
            );
        }
        if let Ok((200, _)) = http::request("GET", &url, None, Duration::from_millis(400)) {
            return WaitOutcome::Ready;
        }
        if Instant::now() > deadline {
            return WaitOutcome::Failed("模型加载超时（90 秒）".into());
        }
        while let Ok(m) = rx.try_recv() {
            match m {
                ModelMsg::Stop => return WaitOutcome::Stopped,
                ModelMsg::Shutdown => return WaitOutcome::Shutdown,
                ModelMsg::Translate { reply, .. } => {
                    let _ = reply.send(Err("模型加载中，请稍候".into()));
                }
                ModelMsg::Trim => {
                    crate::winutil::trim_process(child.id());
                }
                ModelMsg::Start { .. } | ModelMsg::Crashed(_) => {}
            }
        }
        std::thread::sleep(Duration::from_millis(120));
    }
}

fn kill_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// 翻译请求（阻塞，供 pipeline 工作线程与调试接口使用）。
pub fn translate(port: u16, text: &str, history: &str, max_tokens: u32) -> Result<String, String> {
    let prompt = build_prompt(text, history);
    let body = json!({
        "prompt": prompt,
        "n_predict": max_tokens,
        "temperature": 0.0,
        "top_p": 1.0,
        "repeat_penalty": 1.0,
        "stop": ["<|im_end|>"],
        "stream": false,
        "cache_prompt": true
    })
    .to_string();
    let url = format!("http://127.0.0.1:{port}/completion");
    let (status, resp) = http::request("POST", &url, Some(body.as_bytes()), Duration::from_secs(60))?;
    if status != 200 {
        return Err(format!("翻译引擎返回 HTTP {status}"));
    }
    let v: serde_json::Value =
        serde_json::from_slice(&resp).map_err(|e| format!("翻译响应解析失败：{e}"))?;
    if let Some(err) = v.get("error").and_then(|e| e.as_str()) {
        return Err(format!("翻译引擎错误：{err}"));
    }
    let content = v
        .get("content")
        .and_then(|c| c.as_str())
        .ok_or_else(|| "翻译响应缺少 content".to_string())?;
    let out = clean_output(content);
    if out.is_empty() {
        return Err("翻译引擎返回空结果".to_string());
    }
    Ok(out)
}

/// zhiyi-ime-translator-0.5B 官方 prompt（按模型卡原文，勿改动措辞）。
pub fn build_prompt(text: &str, history: &str) -> String {
    let mut p = String::with_capacity(256 + text.len());
    p.push_str("<|im_start|>system\n");
    p.push_str(
        "Translate the input method candidate into Chinese. Use the context only to pick the meaning. Output only the translation.<|im_end|>\n",
    );
    p.push_str("<|im_start|>user\n");
    if !history.is_empty() {
        p.push_str("Context: ");
        p.push_str(history);
        p.push('\n');
    }
    p.push_str("Japanese: ");
    p.push_str(text);
    p.push_str("<|im_end|>\n<|im_start|>assistant\n");
    p
}

pub fn clean_output(raw: &str) -> String {
    let mut s = raw;
    if let Some(i) = s.find("<|im_end|>") {
        s = &s[..i];
    }
    if let Some(i) = s.find("<|im_start|>") {
        s = &s[..i];
    }
    s.trim()
        .trim_matches(|c| c == '"' || c == '“' || c == '”')
        .trim()
        .to_string()
}

/// 取字符串末尾至多 `n` 个字符（用于 zhiyi 的 Context，模型卡规定为光标前最后 80 字符）。
pub fn tail_chars(s: &str, n: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= n {
        s.to_string()
    } else {
        chars[chars.len() - n..].iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_output_trims_markers_quotes_and_space() {
        assert_eq!(clean_output("  今天天气真好。<|im_end|>\n"), "今天天气真好。");
        assert_eq!(clean_output("\"你好。\""), "你好。");
        assert_eq!(clean_output("“你好。”"), "你好。");
        assert_eq!(clean_output("你好<|im_start|>user"), "你好");
        assert_eq!(clean_output("   "), "");
        assert_eq!(clean_output("a<|im_start|>b<|im_end|>c"), "a");
    }

    #[test]
    fn build_prompt_includes_context_only_when_present() {
        let p = build_prompt("こんにちは", "");
        assert!(p.starts_with("<|im_start|>system\n"));
        assert!(p.contains("Japanese: こんにちは<|im_end|>"));
        assert!(!p.contains("Context:"));
        assert!(p.ends_with("<|im_start|>assistant\n"));
        let p2 = build_prompt("こんにちは", "前の文");
        assert!(p2.contains("Context: 前の文\nJapanese: こんにちは"));
    }

    #[test]
    fn tail_chars_counts_chars_not_bytes() {
        let s = "今日はいい天気だね。";
        assert_eq!(tail_chars(s, 4), "気だね。");
        assert_eq!(tail_chars("abc", 10), "abc");
        assert_eq!(tail_chars("日本語テスト", 0), "");
    }

    #[test]
    fn stale_crashed_signal_is_ignored_by_pid() {
        // 用快速退出的子进程模拟 llama-server：只有 PID 匹配的 Crashed 才能取走 running
        let child = Command::new("cmd")
            .args(["/C", "exit 0"])
            .spawn()
            .expect("spawn cmd");
        let pid = child.id();
        let mut running = Some(Running { child, port: 0 });
        // 旧监控线程迟到信号（PID 不匹配）：不得取走新进程
        assert!(take_crashed_if_pid(&mut running, pid.wrapping_add(1)).is_none());
        assert!(running.is_some(), "stale Crashed must keep the new running child");
        // 匹配 PID：取走并按崩溃处理
        let taken = take_crashed_if_pid(&mut running, pid);
        assert!(taken.is_some());
        assert!(running.is_none(), "matching Crashed takes the child once");
        if let Some(mut r) = taken {
            let _ = r.child.wait();
        }
        // 已经取走后再次收到同一信号的重复投递：忽略
        assert!(take_crashed_if_pid(&mut running, pid).is_none());
    }
}
