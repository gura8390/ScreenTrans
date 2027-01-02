//! 翻译流水线：定时截图 → 变化检测 → 稳定等待 → OCR → 段落合并 → 翻译 → 覆盖层重绘。
//!
//! - 启动时在工作线程探测 OCR 服务（不阻塞 UI）；失败则回到 idle 并给出中文原因。
//! - 运行期间每轮读取 `shared.config` 最新配置：轮询间隔/稳定等待/变化阈值即时生效，
//!   覆盖层样式（不透明度/底色/字色/字号/最小字号）变化会立即强制重绘当前画面。
//! - OCR 调用失败时保留覆盖层上一帧与当前译文列表，按稳定等待节奏自动重试。

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use image::RgbaImage;

use crate::capture;
use crate::config::Config;
use crate::model::{ModelMsg, tail_chars};
use crate::ocrclient::{self, OcrLine};
use crate::overlay::{OverlayItem, OverlayMsg, OverlayStyle, send_overlay_msg};
use crate::shared::{HistoryEntry, ParagraphView, Region, Shared};
use crate::winutil::now_local_string;

const CACHE_CAP: usize = 2048;
const HISTORY_CAP: usize = 10000;

pub enum PipeMsg {
    Start { region: Region },
    Stop,
    Shutdown,
}

pub fn spawn_pipeline(shared: Arc<Shared>) -> (Sender<PipeMsg>, std::thread::JoinHandle<()>) {
    let (tx, rx) = std::sync::mpsc::channel::<PipeMsg>();
    let handle = std::thread::Builder::new()
        .name("pipeline".into())
        .spawn(move || worker_loop(shared, rx))
        .expect("spawn pipeline");
    (tx, handle)
}

fn request_translation(shared: &Shared, text: &str, history: &str, max_tokens: u32) -> Result<String, String> {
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
    rrx.recv_timeout(Duration::from_secs(75))
        .map_err(|_| "翻译超时（75 秒）".to_string())?
}

/// 真正的 LRU 翻译缓存：命中时把键移到队尾；超容量从队首淘汰最久未用项。
struct Lru {
    map: HashMap<String, String>,
    order: VecDeque<String>,
}

impl Lru {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }

    fn touch(&mut self, key: &str) {
        self.order.retain(|k| k != key);
        self.order.push_back(key.to_string());
    }

    fn get(&mut self, key: &str) -> Option<String> {
        let v = self.map.get(key).cloned();
        if v.is_some() {
            self.touch(key);
        }
        v
    }

    fn put(&mut self, key: String, val: String) {
        if !self.map.contains_key(&key) {
            while self.map.len() >= CACHE_CAP {
                match self.order.pop_front() {
                    Some(k) => {
                        self.map.remove(&k);
                    }
                    None => break,
                }
            }
        }
        self.map.insert(key.clone(), val);
        self.touch(&key);
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.map.len()
    }
}

fn capture_frame(test_capture: &Option<PathBuf>, region: &Region) -> Result<RgbaImage, String> {
    if let Some(path) = test_capture {
        let bytes = std::fs::read(path).map_err(|e| format!("读取测试截图失败：{e}"))?;
        let img = image::load_from_memory(&bytes).map_err(|e| format!("解码测试截图失败：{e}"))?;
        return Ok(img.to_rgba8());
    }
    capture::capture_region(region.x, region.y, region.w, region.h)
}

fn worker_loop(shared: Arc<Shared>, rx: Receiver<PipeMsg>) {
    let test_capture: Option<PathBuf> = std::env::var_os("SCREENTRANS_TEST_CAPTURE").map(PathBuf::from);
    let mut running = false;
    let mut need_probe = false;
    let mut region: Option<Region> = None;
    let mut last_cfg: Option<Config> = None;
    let mut prev_small: Vec<u8> = Vec::new();
    let mut dirty = true;
    let mut force_cycle = false;
    let mut last_change = Instant::now();
    let mut next_tick = Instant::now();
    let mut cache = Lru::new();
    let mut last_keys: HashSet<(String, String)> = HashSet::new();
    let mut prev_tail = String::new();

    loop {
        let received: Option<PipeMsg> = if running {
            let now = Instant::now();
            let wait = if next_tick > now {
                next_tick - now
            } else {
                Duration::from_millis(0)
            };
            match rx.recv_timeout(wait) {
                Ok(m) => Some(m),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else {
            // 空闲态：阻塞等待指令，不做任何定时唤醒（空闲 CPU 归零）
            match rx.recv() {
                Ok(m) => Some(m),
                Err(_) => break,
            }
        };
        if let Some(msg) = received {
            match msg {
                PipeMsg::Start { region: r } => {
                    running = true;
                    need_probe = true;
                    region = Some(r);
                    prev_small.clear();
                    dirty = true;
                    force_cycle = false;
                    last_change = Instant::now();
                    next_tick = Instant::now();
                    last_cfg = None;
                    cache.clear();
                    last_keys.clear();
                    prev_tail.clear();
                    shared.set_status(|s| {
                        s.pipeline = "starting".into();
                        s.pipeline_error.clear();
                    });
                }
                PipeMsg::Stop => {
                    if running {
                        stop_running(&shared, &mut running, &mut prev_small, &mut last_keys, &mut prev_tail);
                        cache.clear();
                    }
                    need_probe = false;
                }
                PipeMsg::Shutdown => {
                    let _ = send_overlay_msg(&shared, OverlayMsg::Hide);
                    break;
                }
            }
        }
        if !running {
            continue;
        }
        let now = Instant::now();
        if now < next_tick {
            continue;
        }
        // 运行期热更新配置：每轮从共享状态读取最新值
        let cur_cfg = shared.config_snapshot();
        let mut style_changed = false;
        if last_cfg.as_ref() != Some(&cur_cfg) {
            if let Some(old) = &last_cfg {
                style_changed = old.overlay_opacity != cur_cfg.overlay_opacity
                    || old.overlay_bg != cur_cfg.overlay_bg
                    || old.overlay_text != cur_cfg.overlay_text
                    || old.overlay_font != cur_cfg.overlay_font
                    || old.overlay_min_font != cur_cfg.overlay_min_font;
            }
            last_cfg = Some(cur_cfg.clone());
        }
        let cfg = cur_cfg;
        if style_changed {
            dirty = true;
            force_cycle = true;
        }
        next_tick = now + Duration::from_millis(cfg.poll_ms as u64);
        let Some(reg) = region else { continue };
        shared.touch_activity();

        // 启动探测：在工作线程完成，不阻塞 UI；不在线直接回到 idle 并说明原因
        if need_probe {
            need_probe = false;
            match ocrclient::probe(&cfg.ocr_url, Duration::from_millis(1200)) {
                Ok(_) => {
                    shared.set_status(|s| {
                        s.ocr_online = true;
                        s.ocr_checked = true;
                        s.ocr_message.clear();
                        s.pipeline = "running".into();
                        s.pipeline_error.clear();
                    });
                }
                Err(e) => {
                    running = false;
                    prev_small.clear();
                    dirty = true;
                    shared.set_status(|s| {
                        s.ocr_online = false;
                        s.ocr_checked = true;
                        s.ocr_message = e.clone();
                        s.pipeline = "idle".into();
                        s.pipeline_error = format!(
                            "未检测到本地 OCR 服务（{}）：{e}。请先手动启动本机 OCR 的本地服务（例如在 OCR 目录运行 OCR.exe --serve --port 1225），本程序不会代为启动。",
                            cfg.ocr_url
                        );
                    });
                    continue;
                }
            }
        }

        let frame = match capture_frame(&test_capture, &reg) {
            Ok(f) => f,
            Err(e) => {
                shared.set_status(|s| {
                    s.pipeline_error = format!("截图失败：{e}");
                });
                let _ = send_overlay_msg(&shared, OverlayMsg::Hide);
                shared.frame.lock().unwrap().clear();
                continue;
            }
        };
        let black_frame = test_capture.is_none() && capture::looks_black(&frame);
        if black_frame {
            let need = !shared.status.lock().unwrap().pipeline_error.contains("全黑");
            if need {
                shared.set_status(|s| {
                    s.pipeline_error = "画面接近全黑（常见于独占全屏 DirectX），请将游戏切换为窗口化或无边框窗口模式。".into();
                });
            }
        } else {
            let need = shared.status.lock().unwrap().pipeline_error.contains("全黑");
            if need {
                shared.set_status(|s| s.pipeline_error.clear());
            }
        }
        let small = capture::thumbnail_luma(&frame, 96);
        let changed = if prev_small.is_empty() {
            true
        } else {
            capture::diff_percent(&prev_small, &small) > cfg.change_threshold
        };
        if changed {
            prev_small = small;
            last_change = Instant::now();
            dirty = true;
        }
        if !dirty {
            continue;
        }
        if !force_cycle && last_change.elapsed() < Duration::from_millis(cfg.stable_ms as u64) {
            continue;
        }
        force_cycle = false;
        dirty = false;
        let cycle_start = Instant::now();
        let png = match capture::encode_png(&frame) {
            Ok(p) => p,
            Err(e) => {
                shared.set_status(|s| s.pipeline_error = format!("截图编码失败：{e}"));
                continue;
            }
        };
        let t_ocr = Instant::now();
        let blocks = match ocrclient::recognize(
            &cfg.ocr_url,
            &png,
            &cfg.ocr_language,
            cfg.ocr_cls,
            cfg.ocr_side_limit,
        ) {
            Ok(b) => {
                let ms = t_ocr.elapsed().as_millis() as u64;
                shared.set_status(|s| {
                    s.ocr_online = true;
                    s.ocr_checked = true;
                    s.ocr_message.clear();
                    s.ocr_ms = ms;
                    s.pipeline_error.clear();
                });
                b
            }
            Err(e) => {
                // 保留覆盖层上一帧与当前译文列表；按稳定等待节奏自动重试
                shared.set_status(|s| {
                    s.ocr_online = false;
                    s.ocr_checked = true;
                    s.ocr_message = e.clone();
                    s.pipeline_error = format!(
                        "本地 OCR 服务无响应（{}）：{e}。请确认本机 OCR 服务已启动；覆盖层保留上一帧译文，服务恢复后自动继续。",
                        cfg.ocr_url
                    );
                });
                dirty = true;
                last_change = Instant::now();
                continue;
            }
        };
        let paras = group_paragraphs(blocks);
        if paras.is_empty() {
            let _ = send_overlay_msg(&shared, OverlayMsg::Hide);
            shared.frame.lock().unwrap().clear();
            last_keys.clear();
            prev_tail.clear();
            shared.set_status(|s| s.last_cycle_ms = cycle_start.elapsed().as_millis() as u64);
            continue;
        }
        let mut history = if cfg.use_history {
            prev_tail.clone()
        } else {
            String::new()
        };
        let mut items: Vec<OverlayItem> = Vec::new();
        let mut views: Vec<ParagraphView> = Vec::new();
        let mut cycle_keys: HashSet<(String, String)> = HashSet::new();
        let mut history_add: Vec<HistoryEntry> = Vec::new();
        let mut translate_total = 0u64;
        let mut translate_error: Option<String> = None;
        let mut last_src_tail = String::new();
        for p in &paras {
            let key = format!(
                "{}\u{1f}{}",
                if cfg.use_history { history.as_str() } else { "" },
                p.text
            );
            let (dst, from_cache, ms) = if let Some(c) = cache.get(&key) {
                (c, true, 0u64)
            } else {
                let t0 = Instant::now();
                match request_translation(&shared, &p.text, &history, cfg.max_tokens) {
                    Ok(t) => {
                        let elapsed = t0.elapsed().as_millis() as u64;
                        translate_total += elapsed;
                        cache.put(key.clone(), t.clone());
                        (t, false, elapsed)
                    }
                    Err(e) => {
                        translate_error = Some(e.clone());
                        views.push(ParagraphView {
                            src: p.text.clone(),
                            dst: String::new(),
                            status: "失败".into(),
                            ms: t0.elapsed().as_millis() as u64,
                            x: p.left,
                            y: p.top,
                            w: (p.right - p.left).max(1) as u32,
                            h: (p.bottom - p.top).max(1) as u32,
                        });
                        last_src_tail = tail_chars(&p.text, 80);
                        history = if cfg.use_history {
                            last_src_tail.clone()
                        } else {
                            String::new()
                        };
                        continue;
                    }
                }
            };
            let w = (p.right - p.left).max(1) as u32;
            let h = (p.bottom - p.top).max(1) as u32;
            let bg = match cfg.overlay_bg.as_str() {
                "white" => [245, 245, 245],
                "dark" => [36, 36, 36],
                "black" => [0, 0, 0],
                _ => capture::median_color(&frame, p.left, p.top, w as i32, h as i32),
            };
            items.push(OverlayItem {
                x: p.left,
                y: p.top,
                w,
                h,
                text: dst.clone(),
                bg,
                line_h: p.line_h.max(8) as u32,
            });
            views.push(ParagraphView {
                src: p.text.clone(),
                dst: dst.clone(),
                status: if from_cache { "缓存".into() } else { "已翻译".into() },
                ms,
                x: p.left,
                y: p.top,
                w,
                h,
            });
            cycle_keys.insert((p.text.clone(), dst.clone()));
            if !last_keys.contains(&(p.text.clone(), dst.clone())) {
                history_add.push(HistoryEntry {
                    time: now_local_string(),
                    src: p.text.clone(),
                    dst: dst.clone(),
                    region: format!(
                        "{},{} {}×{}",
                        reg.x + p.left,
                        reg.y + p.top,
                        w,
                        h
                    ),
                });
            }
            last_src_tail = tail_chars(&p.text, 80);
            history = if cfg.use_history {
                last_src_tail.clone()
            } else {
                String::new()
            };
        }
        if !items.is_empty() {
            let style = OverlayStyle {
                text_mode: cfg.overlay_text.clone(),
                font_mode: cfg.overlay_font.clone(),
                min_font: cfg.overlay_min_font,
                opacity: cfg.overlay_opacity / 100.0,
            };
            let _ = send_overlay_msg(
                &shared,
                OverlayMsg::Render {
                    region: reg,
                    items,
                    style,
                },
            );
            if !history_add.is_empty() {
                let mut h = shared.history.lock().unwrap();
                for e in history_add {
                    h.push(e);
                }
                let len = h.len();
                if len > HISTORY_CAP {
                    h.drain(0..len - HISTORY_CAP);
                }
                drop(h);
                shared.bump_history_rev();
            }
        } else {
            let _ = send_overlay_msg(&shared, OverlayMsg::Hide);
        }
        *shared.frame.lock().unwrap() = views;
        last_keys = cycle_keys;
        prev_tail = last_src_tail;
        shared.set_status(|s| {
            s.last_cycle_ms = cycle_start.elapsed().as_millis() as u64;
            s.translate_ms = translate_total;
            s.pipeline_error = match &translate_error {
                Some(e) => format!("翻译失败：{e}"),
                None => String::new(),
            };
        });
    }
}

fn stop_running(
    shared: &Shared,
    running: &mut bool,
    prev_small: &mut Vec<u8>,
    last_keys: &mut HashSet<(String, String)>,
    prev_tail: &mut String,
) {
    *running = false;
    prev_small.clear();
    last_keys.clear();
    prev_tail.clear();
    let _ = send_overlay_msg(shared, OverlayMsg::Hide);
    shared.frame.lock().unwrap().clear();
    shared.set_status(|s| {
        s.pipeline = "idle".into();
        s.pipeline_error.clear();
    });
    // 空闲态：释放已清空缓存占用的工作集页面
    crate::winutil::trim_current_process();
}

// ---------------------------------------------------------------------------
// 段落合并
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct Para {
    pub text: String,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub line_h: i32,
    pub line_count: u32,
}

pub fn is_japanese_text(s: &str) -> bool {
    s.chars().any(|c| {
        ('\u{3040}'..='\u{30FF}').contains(&c)
            || ('\u{4E00}'..='\u{9FFF}').contains(&c)
            || ('\u{FF66}'..='\u{FF9D}').contains(&c)
            || c == '々'
            || c == 'ー'
    })
}

fn is_cjk_or_kana(c: char) -> bool {
    ('\u{3040}'..='\u{30FF}').contains(&c)
        || ('\u{4E00}'..='\u{9FFF}').contains(&c)
        || ('\u{FF66}'..='\u{FF9D}').contains(&c)
        || c == '々'
        || c == 'ー'
        || c == '、'
        || c == '。'
        || c == '「'
        || c == '」'
        || c == '『'
        || c == '』'
        || c == '（'
        || c == '）'
        || c == '！'
        || c == '？'
        || c == '…'
        || c == '・'
}

/// 清理 OCR 行文本：去首尾空白，去掉 CJK/假名之间的 OCR 空格。
pub fn clean_line(s: &str) -> String {
    let chars: Vec<char> = s.trim().chars().collect();
    let mut out = String::with_capacity(s.len());
    for (i, &c) in chars.iter().enumerate() {
        if c == ' ' || c == '\u{3000}' {
            let prev = i.checked_sub(1).and_then(|j| chars.get(j)).copied();
            let next = chars.get(i + 1).copied();
            if let (Some(p), Some(n)) = (prev, next) {
                if is_cjk_or_kana(p) && is_cjk_or_kana(n) {
                    continue;
                }
            }
            if out.ends_with(' ') {
                continue;
            }
            out.push(' ');
        } else {
            out.push(c);
        }
    }
    out.trim().to_string()
}

pub fn group_paragraphs(lines: Vec<OcrLine>) -> Vec<Para> {
    let mut items: Vec<OcrLine> = lines
        .into_iter()
        .filter_map(|mut l| {
            l.text = clean_line(&l.text);
            if l.text.is_empty() || !is_japanese_text(&l.text) {
                return None;
            }
            if l.score > 0.0 && l.score < 0.4 {
                return None;
            }
            Some(l)
        })
        .collect();
    items.sort_by_key(|l| (l.top, l.left));
    let mut paras: Vec<Para> = Vec::new();
    for l in items {
        let h = (l.bottom - l.top).max(1);
        let mut merged = false;
        if let Some(p) = paras.last_mut() {
            let prev_h = ((p.bottom - p.top) as f32) / (p.line_count as f32);
            let gap = l.top - p.bottom;
            let overlap = (p.right.min(l.right) - p.left.max(l.left)).max(0) as f32;
            let min_w = ((p.right - p.left).min(l.right - l.left)).max(1) as f32;
            let p_max_w = (p.right - p.left).max(1) as f32;
            let lw = (l.right - l.left).max(1) as f32;
            let left_aligned = (l.left - p.left).abs() <= ((h as f32) * 0.8).max(8.0) as i32;
            let width_ok = lw >= 0.3 * p_max_w && lw <= 1.6 * p_max_w;
            if gap >= -((prev_h * 0.5) as i32)
                && (gap as f32) <= 1.2 * prev_h.max(h as f32)
                && overlap >= 0.4 * min_w
                && left_aligned
                && width_ok
            {
                p.text.push('\n');
                p.text.push_str(&l.text);
                p.right = p.right.max(l.right);
                p.bottom = p.bottom.max(l.bottom);
                p.line_h = ((p.line_h * p.line_count as i32) + h) / (p.line_count as i32 + 1);
                p.line_count += 1;
                merged = true;
            }
        }
        if !merged {
            paras.push(Para {
                text: l.text,
                left: l.left,
                top: l.top,
                right: l.right,
                bottom: l.bottom,
                line_h: h,
                line_count: 1,
            });
        }
    }
    paras
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str, l: i32, t: i32, r: i32, b: i32) -> OcrLine {
        OcrLine {
            text: text.into(),
            score: 0.95,
            left: l,
            top: t,
            right: r,
            bottom: b,
        }
    }

    #[test]
    fn groups_two_wrapped_lines_into_one_paragraph() {
        let lines = vec![
            line("今日はいい", 40, 100, 300, 132),
            line("天気だね。", 40, 140, 260, 172),
        ];
        let ps = group_paragraphs(lines);
        assert_eq!(ps.len(), 1);
        assert_eq!(ps[0].text, "今日はいい\n天気だね。");
        assert_eq!((ps[0].left, ps[0].top, ps[0].right, ps[0].bottom), (40, 100, 300, 172));
    }

    #[test]
    fn separates_name_plate_and_body() {
        let lines = vec![
            line("一誠", 40, 60, 100, 88),
            line("今日はいい天気だね。", 40, 100, 400, 132),
            line("そうだな。", 40, 140, 220, 172),
        ];
        let ps = group_paragraphs(lines);
        assert_eq!(ps.len(), 2);
        assert_eq!(ps[0].text, "一誠");
        assert_eq!(ps[1].text, "今日はいい天気だね。\nそうだな。");
    }

    #[test]
    fn drops_non_japanese_and_low_score_lines() {
        let mut low = line("こんにちは", 10, 10, 120, 40);
        low.score = 0.2;
        let lines = vec![
            line("Hello World", 10, 0, 120, 20),
            low,
            line("ありがとう", 10, 50, 120, 80),
        ];
        let ps = group_paragraphs(lines);
        assert_eq!(ps.len(), 1);
        assert_eq!(ps[0].text, "ありがとう");
    }

    #[test]
    fn removes_spaces_between_kana() {
        assert_eq!(clean_line(" 今日は いい 天気 "), "今日はいい天気");
        assert_eq!(clean_line("Hello World"), "Hello World");
    }

    #[test]
    fn lru_evicts_least_recently_used_and_refreshes_on_hit() {
        let mut lru = Lru::new();
        for i in 0..CACHE_CAP {
            lru.put(format!("k{i}"), format!("v{i}"));
        }
        assert_eq!(lru.len(), CACHE_CAP);
        // 命中 k0 → k0 变为最新；再插入一个新键应淘汰 k1（不再是 k0）
        assert_eq!(lru.get("k0").as_deref(), Some("v0"));
        lru.put("new".into(), "vnew".into());
        assert_eq!(lru.len(), CACHE_CAP);
        assert!(lru.get("k0").is_some(), "hit must refresh k0");
        assert!(lru.get("k1").is_none(), "k1 is now the least recently used");
        assert!(lru.get("new").is_some());
        // 命中不会改变大小；重复 put 既有键不增长
        lru.put("new".into(), "vnew2".into());
        assert_eq!(lru.len(), CACHE_CAP);
        assert_eq!(lru.get("new").as_deref(), Some("vnew2"));
        lru.clear();
        assert_eq!(lru.len(), 0);
        assert!(lru.get("new").is_none());
    }
}
