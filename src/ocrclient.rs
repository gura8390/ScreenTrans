//! 本机 OCR 服务客户端（只做探测与识别请求；任何情况下都不启动、不结束 OCR 进程）。

use std::time::{Duration, Instant};

use base64::Engine as _;
use serde::Deserialize;
use serde_json::json;

use crate::http;

#[derive(Clone, Debug, Deserialize)]
struct RawBlock {
    #[serde(default)]
    text: String,
    #[serde(default)]
    score: f32,
    #[serde(default, rename = "box")]
    box_: [[i32; 2]; 4],
}

#[derive(Clone, Debug)]
pub struct OcrLine {
    pub text: String,
    pub score: f32,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// 探测本机 OCR 的本地 HTTP 服务。返回 Ok(latency_ms) 或 Err(可读原因)。
pub fn probe(base: &str, timeout: Duration) -> Result<u128, String> {
    let url = format!("{}/api/ocr/get_options", base.trim_end_matches('/'));
    let t0 = Instant::now();
    let (status, body) = http::request("GET", &url, None, timeout)?;
    if status != 200 {
        return Err(format!("OCR 服务返回 HTTP {status}"));
    }
    let text = String::from_utf8_lossy(&body);
    if !text.contains("ocr.language") {
        return Err("该地址的响应不是 OCR 服务接口".into());
    }
    Ok(t0.elapsed().as_millis())
}

/// 对一张 PNG 图片执行 OCR，返回带坐标的文本行。
pub fn recognize(
    base: &str,
    png: &[u8],
    language: &str,
    cls: bool,
    side_limit: u32,
) -> Result<Vec<OcrLine>, String> {
    let b64 = base64::engine::general_purpose::STANDARD.encode(png);
    let payload = json!({
        "base64": b64,
        "options": {
            "ocr.language": language,
            "ocr.cls": cls,
            "ocr.limit_side_len": side_limit,
            "tbpu.parser": "none",
            "data.format": "dict"
        }
    });
    let url = format!("{}/api/ocr", base.trim_end_matches('/'));
    let body = payload.to_string();
    let (status, resp) = http::request(
        "POST",
        &url,
        Some(body.as_bytes()),
        Duration::from_secs(30),
    )?;
    if status != 200 {
        return Err(format!("OCR 服务返回 HTTP {status}"));
    }
    let v: serde_json::Value =
        serde_json::from_slice(&resp).map_err(|e| format!("OCR 响应解析失败：{e}"))?;
    let code = v.get("code").and_then(|c| c.as_u64()).unwrap_or(0);
    match code {
        100 => {
            let data = v.get("data").cloned().unwrap_or(serde_json::Value::Null);
            let blocks: Vec<RawBlock> = serde_json::from_value(data)
                .map_err(|e| format!("OCR 结果结构异常：{e}"))?;
            let mut lines = Vec::with_capacity(blocks.len());
            for b in blocks {
                let xs = b.box_.iter().map(|p| p[0]);
                let ys = b.box_.iter().map(|p| p[1]);
                let (Some(l), Some(r)) = (xs.clone().min(), xs.max()) else {
                    continue;
                };
                let (Some(t), Some(bt)) = (ys.clone().min(), ys.max()) else {
                    continue;
                };
                lines.push(OcrLine {
                    text: b.text,
                    score: b.score,
                    left: l,
                    top: t,
                    right: r,
                    bottom: bt,
                });
            }
            Ok(lines)
        }
        101 => Ok(Vec::new()),
        other => {
            let data = v
                .get("data")
                .and_then(|d| d.as_str())
                .unwrap_or("未知错误")
                .to_string();
            Err(format!("OCR 失败（code={other}）：{data}"))
        }
    }
}
