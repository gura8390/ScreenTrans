use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Color32, FontId, Layout, RichText, Ui, Vec2};
use serde_json::{Value, json};

use crate::autostart;
use crate::capture;
use crate::config::{self, Config, apply_patch};
use crate::mcp::{self, McpHandle};
use crate::model::{self, ModelMsg, MODEL_NAME, MODEL_VARIANT};
use crate::ocrclient;
use crate::overlay;
use crate::pipeline::PipeMsg;
use crate::selector;
use crate::shared::{AppCommand, HistoryEntry, Region, Shared, Status, UiEvent};
use crate::tray::{self, TrayHandle};
use crate::ui::theme::{self, AccentPreset, DensityMode, FontChoice, Palette, ThemeMode};
use crate::ui::widgets::{self, ButtonKind, StatusKind};
use crate::winutil;
use crate::winutil::now_local_compact;

const PAGES: [&str; 3] = ["实时翻译", "译文记录", "使用说明"];
const PAGES_SHORT: [&str; 3] = ["翻译", "记录", "说明"];
const SETTINGS_TABS: [&str; 5] = ["通用", "模型", "识别", "覆盖层", "本地服务"];
/// 设置表单右侧控件列统一宽度（所有控件行共享同一条左基准线）
/// 设置表单右侧控件列统一预留宽度（含拨动开关 / 输入框 / 滑块 / 下拉框；全部控件列内左对齐）
const SETTING_CONTROL_W: f32 = 240.0;

fn parse_theme(s: &str) -> ThemeMode {
    match s {
        "light" => ThemeMode::Light,
        "dark" => ThemeMode::Dark,
        _ => ThemeMode::System,
    }
}

fn parse_accent(s: &str) -> AccentPreset {
    match s {
        "teal" => AccentPreset::Teal,
        "indigo" => AccentPreset::Indigo,
        "amber" => AccentPreset::Amber,
        _ => AccentPreset::Blue,
    }
}

fn parse_font(s: &str) -> FontChoice {
    match s {
        "yahei" => FontChoice::MicrosoftYaHei,
        _ => FontChoice::FzGwKai,
    }
}

fn parse_density(s: &str) -> DensityMode {
    match s {
        "compact" => DensityMode::Compact,
        _ => DensityMode::Standard,
    }
}

pub struct ScreenTransApp {
    cfg: Config,
    shared: Arc<Shared>,
    ui_rx: Receiver<UiEvent>,
    app_rx: Receiver<AppCommand>,
    page: usize,
    settings_open: bool,
    settings_tab: usize,
    settings_opened_at: Option<Instant>,
    about_open: bool,
    about_opened_at: Option<Instant>,
    confirm_clear_open: bool,
    confirm_clear_at: Option<Instant>,
    exit_requested: bool,
    exit_deferred: Option<Instant>,
    tray: Option<TrayHandle>,
    mcp: Option<McpHandle>,
    mcp_active: Option<(bool, u16)>,
    mcp_restart_pending: bool,
    mcp_error: String,
    mcp_url: String,
    no_mcp: bool,
    cfg_dirty: bool,
    cfg_last_change: Instant,
    applied_theme: String,
    applied_hwnd: isize,
    applied_dark: Option<bool>,
    applied_scale: f32,
    autostart_msg: String,
    save_error: String,
    notice: Option<String>,
    export_msg: String,
    history_view: Vec<HistoryEntry>,
    history_rev_seen: u64,
    model_thread: Option<std::thread::JoinHandle<()>>,
    pipe_thread: Option<std::thread::JoinHandle<()>>,
    overlay_thread: Option<std::thread::JoinHandle<()>>,
    shutdown_done: bool,
    force_hide_first_frame: bool,
    pending_trim: bool,
    idle_unloading: bool,
    /// MCP 端口输入缓冲：允许退格/中间态，仅在合法时写入配置
    mcp_port_text: String,
    /// OCR 地址输入缓冲：允许清空重输，失焦时校验并回退
    ocr_url_text: String,
    /// 切页动画：来源页、开始时间（指示条 140ms；内容方向性微滑 + 淡入 150ms）
    page_anim_from: usize,
    page_anim_at: Option<Instant>,
    nav_ind_from: f32,
    nav_indicator_y: f32,
    nav_centers: [f32; 3],
    /// 窗口位置记忆是否已应用
    placement_applied: bool,
}

impl ScreenTransApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        cfg: Config,
        notice: Option<String>,
        no_mcp: bool,
        startup_minimized: bool,
    ) -> Self {
        let ctx = cc.egui_ctx.clone();
        let hwnd = {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            match cc.window_handle() {
                Ok(h) => match h.as_raw() {
                    RawWindowHandle::Win32(w) => w.hwnd.get() as isize,
                    _ => 0,
                },
                Err(_) => 0,
            }
        };
        if startup_minimized && hwnd != 0 {
            // eframe 会在首帧把窗口显示出来，这里立即隐藏，配合首帧 Visible(false) 保持隐藏启动
            unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::ShowWindow(
                    hwnd as windows_sys::Win32::Foundation::HWND,
                    windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE,
                );
            }
        }
        let shared = Shared::new(cfg.clone());
        let notify: crate::shared::Notify = Arc::new(move || ctx.request_repaint());
        *shared.notify.lock().unwrap() = Some(notify.clone());

        let (ui_tx, ui_rx) = std::sync::mpsc::channel::<UiEvent>();
        *shared.ui_tx.lock().unwrap() = Some(ui_tx.clone());
        let (app_tx, app_rx) = std::sync::mpsc::channel::<AppCommand>();
        *shared.app_tx.lock().unwrap() = Some(app_tx);

        let (model_tx, model_thread) = model::spawn_model_worker(shared.clone());
        *shared.model_tx.lock().unwrap() = Some(model_tx);
        let (pipe_tx, pipe_thread) = crate::pipeline::spawn_pipeline(shared.clone());
        *shared.pipe_tx.lock().unwrap() = Some(pipe_tx);
        let (overlay_tx, overlay_thread) = crate::overlay::spawn_overlay(shared.clone());
        *shared.overlay_tx.lock().unwrap() = Some(overlay_tx);

        let tray = match tray::spawn(ui_tx, notify.clone()) {
            Ok(t) => Some(t),
            Err(e) => {
                eprintln!("托盘不可用：{e}");
                None
            }
        };

        // 初始 OCR 探测（只读 HTTP；不启动 OCR 进程）
        {
            let sh = shared.clone();
            let url = cfg.ocr_url.clone();
            std::thread::spawn(move || {
                let res = ocrclient::probe(&url, Duration::from_millis(1200));
                match res {
                    Ok(_) => sh.set_status(|s| {
                        s.ocr_online = true;
                        s.ocr_checked = true;
                        s.ocr_message.clear();
                    }),
                    Err(e) => sh.set_status(|s| {
                        s.ocr_online = false;
                        s.ocr_checked = true;
                        s.ocr_message = e;
                    }),
                }
            });
        }

        let mut app = Self {
            cfg,
            shared,
            ui_rx,
            app_rx,
            page: 0,
            settings_open: false,
            settings_tab: 0,
            settings_opened_at: None,
            about_open: false,
            about_opened_at: None,
            confirm_clear_open: false,
            confirm_clear_at: None,
            exit_requested: false,
            exit_deferred: None,
            tray,
            mcp: None,
            mcp_active: None,
            mcp_restart_pending: false,
            mcp_error: String::new(),
            mcp_url: String::new(),
            no_mcp,
            cfg_dirty: false,
            cfg_last_change: Instant::now(),
            applied_theme: String::new(),
            applied_hwnd: hwnd,
            applied_dark: None,
            applied_scale: -1.0,
            autostart_msg: String::new(),
            save_error: String::new(),
            notice,
            export_msg: String::new(),
            history_view: Vec::new(),
            history_rev_seen: u64::MAX,
            model_thread: Some(model_thread),
            pipe_thread: Some(pipe_thread),
            overlay_thread: Some(overlay_thread),
            shutdown_done: false,
            force_hide_first_frame: startup_minimized,
            pending_trim: startup_minimized,
            idle_unloading: false,
            mcp_port_text: String::new(),
            ocr_url_text: String::new(),
            page_anim_from: 0,
            page_anim_at: None,
            nav_ind_from: 0.0,
            nav_indicator_y: 0.0,
            nav_centers: [0.0; 3],
            placement_applied: false,
        };
        // 自启动开关以系统真实状态为准
        app.cfg.autostart = autostart::is_enabled();
        *app.shared.config.lock().unwrap() = app.cfg.clone();
        app.mcp_port_text = app.cfg.mcp_port.to_string();
        app.ocr_url_text = app.cfg.ocr_url.clone();
        app.mcp_restart_pending = true;
        app.flush_mcp_restart();
        app.apply_window_placement();
        app
    }

    fn touch_cfg(&mut self) {
        self.cfg_dirty = true;
        self.cfg_last_change = Instant::now();
    }

    fn open_settings(&mut self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        self.settings_open = true;
        self.settings_opened_at = Some(Instant::now());
        self.mcp_port_text = self.cfg.mcp_port.to_string();
        self.ocr_url_text = self.cfg.ocr_url.clone();
    }

    fn switch_page(&mut self, i: usize) {
        if i == self.page {
            return;
        }
        self.page_anim_from = self.page;
        self.nav_ind_from = if self.nav_indicator_y > 0.0 {
            self.nav_indicator_y
        } else {
            self.nav_centers[i]
        };
        self.page = i;
        self.page_anim_at = Some(Instant::now());
    }

    /// 切页动画当前状态：(纵向偏移 px, 内容不透明度, 缓出进度 0..=1)
    fn page_anim_state(&self) -> (f32, f32, f32) {
        let Some(t0) = self.page_anim_at else {
            return (0.0, 1.0, 1.0);
        };
        let dur = theme::motion_duration(150).as_secs_f32();
        let t = if dur <= 0.0 {
            1.0
        } else {
            (t0.elapsed().as_secs_f32() / dur).clamp(0.0, 1.0)
        };
        let ease = 1.0 - (1.0 - t).powi(3);
        let dir = if self.page > self.page_anim_from { 1.0 } else { -1.0 };
        ((1.0 - ease) * dir * 14.0, ease, t)
    }

    /// 应用保存的窗口位置/尺寸：校验原显示器仍在拓扑中且可见交集 ≥ 160×90，否则在主屏工作区居中。
    fn apply_window_placement(&mut self) {
        if self.placement_applied || self.applied_hwnd == 0 {
            return;
        }
        self.placement_applied = true;
        let hwnd = self.applied_hwnd;
        let saved = match (
            self.cfg.window_x,
            self.cfg.window_y,
            self.cfg.window_w,
            self.cfg.window_h,
        ) {
            (Some(x), Some(y), Some(w), Some(h)) => {
                winutil::validated_window_rect(x, y, w, h, self.cfg.window_monitor.as_deref())
            }
            _ => None,
        };
        if let Some((x, y, w, h)) = saved {
            winutil::set_window_rect(hwnd, x, y, w, h);
            return;
        }
        // 无有效旧坐标：保持当前尺寸（或默认 1000×680），在主显示器工作区居中
        let (pl, pt, pr, pb) = winutil::primary_work();
        let (ww, wh) = winutil::window_rect(hwnd)
            .map(|(l, t, r, b)| (r - l, b - t))
            .filter(|&(w, h)| w > 0 && h > 0)
            .unwrap_or((1000, 680));
        let w = ww.min(pr - pl);
        let h = wh.min(pb - pt);
        let x = pl + ((pr - pl) - w) / 2;
        let y = pt + ((pb - pt) - h) / 2;
        winutil::set_window_rect(hwnd, x, y, w, h);
    }

    /// 退出时记录窗口位置/尺寸与所在显示器（最小化状态不记录）。
    fn save_window_placement(&mut self) {
        let hwnd = self.applied_hwnd;
        if hwnd == 0 || winutil::window_is_minimized(hwnd) {
            return;
        }
        let Some((l, t, r, b)) = winutil::window_rect(hwnd) else {
            return;
        };
        let w = r - l;
        let h = b - t;
        if w < 200 || h < 150 {
            return;
        }
        self.cfg.window_x = Some(l);
        self.cfg.window_y = Some(t);
        self.cfg.window_w = Some(w);
        self.cfg.window_h = Some(h);
        if let Some(m) = winutil::monitor_work_for_window(hwnd) {
            self.cfg.window_monitor = Some(m.device);
        }
    }

    fn ensure_theme(
        &mut self,
        ctx: &egui::Context,
        p: &mut Palette,
        m: &mut theme::DensityMetrics,
    ) {
        let key = format!(
            "{}-{}-{}-{}",
            self.cfg.theme, self.cfg.accent, self.cfg.font, self.cfg.density
        );
        if self.applied_theme != key {
            let font = parse_font(&self.cfg.font);
            theme::setup_fonts(ctx, font);
            let pal = theme::resolve_palette(parse_theme(&self.cfg.theme), parse_accent(&self.cfg.accent));
            let met = theme::DensityMetrics::from_mode(parse_density(&self.cfg.density), font);
            theme::apply_theme(ctx, pal, met);
            self.applied_theme = key;
            *p = pal;
            *m = met;
        }
        if (self.applied_scale - self.cfg.ui_scale).abs() > 0.001 {
            ctx.set_zoom_factor(self.cfg.ui_scale);
            self.applied_scale = self.cfg.ui_scale;
        }
        if self.applied_dark != Some(p.dark) {
            if self.applied_hwnd != 0 {
                theme::apply_titlebar_theme(self.applied_hwnd, p.dark);
                unsafe {
                    use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
                    let pref: i32 = 1; // DWMWCP_DONOTROUND
                    // DWMWA_WINDOW_CORNER_PREFERENCE = 33
                    let _ = DwmSetWindowAttribute(
                        self.applied_hwnd as *mut core::ffi::c_void,
                        33,
                        &pref as *const i32 as *const core::ffi::c_void,
                        4,
                    );
                }
            }
            self.applied_dark = Some(p.dark);
        }
    }

    fn show_main(&self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    fn request_exit(&mut self, ctx: &egui::Context) {
        self.exit_requested = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn do_start_model(&mut self) {
        let st = self.shared.status_snapshot();
        if matches!(st.model_phase.as_str(), "starting" | "ready") {
            return;
        }
        let tx = self.shared.model_tx.lock().unwrap().clone();
        if let Some(tx) = tx {
            self.shared.touch_activity();
            self.idle_unloading = false;
            let _ = tx.send(ModelMsg::Start {
                cfg: self.cfg.clone(),
            });
            self.shared.set_status(|s| {
                s.model_phase = "starting".into();
                s.model_error.clear();
                s.model_notice.clear();
                s.pipeline_error.clear();
            });
        }
    }

    fn do_stop_model(&mut self) {
        let tx = self.shared.model_tx.lock().unwrap().clone();
        if let Some(tx) = tx {
            self.idle_unloading = false;
            self.shared.touch_activity();
            let _ = tx.send(ModelMsg::Stop);
        }
        self.shared.set_status(|s| s.model_notice.clear());
    }

    /// 启动翻译：只做本地状态检查并投递指令（真正的 OCR 探测在工作线程完成，不阻塞 UI）。
    fn do_start_translation(&mut self) -> Result<(), String> {
        let st = self.shared.status_snapshot();
        if st.model_phase != "ready" {
            let msg = "模型未就绪：请先点击「启动模型」。".to_string();
            self.shared.set_status(|s| s.pipeline_error = msg.clone());
            return Err(msg);
        }
        if st.pipeline == "running" || st.pipeline == "starting" {
            return Ok(());
        }
        let Some(region) = st.region else {
            let msg = "尚未选择翻译区域：请先点击「选择区域」。".to_string();
            self.shared.set_status(|s| s.pipeline_error = msg.clone());
            return Err(msg);
        };
        if st.selecting {
            return Err("正在选择区域，请先完成或取消选区。".into());
        }
        self.shared.touch_activity();
        self.idle_unloading = false;
        let tx = self.shared.pipe_tx.lock().unwrap().clone();
        let Some(tx) = tx else {
            return Err("翻译线程未就绪".into());
        };
        tx.send(PipeMsg::Start { region })
            .map_err(|_| "翻译线程已退出".to_string())?;
        self.shared.set_status(|s| {
            s.pipeline = "starting".into();
            s.pipeline_error.clear();
        });
        Ok(())
    }

    fn do_stop_translation(&mut self) {
        let tx = self.shared.pipe_tx.lock().unwrap().clone();
        if let Some(tx) = tx {
            let _ = tx.send(PipeMsg::Stop);
        }
        // 停止后收缩程序与 llama-server 的工作集（模型不卸载）
        self.pending_trim = true;
        let mtx = self.shared.model_tx.lock().unwrap().clone();
        if let Some(mtx) = mtx {
            let _ = mtx.send(ModelMsg::Trim);
        }
    }

    fn status_json(&self) -> Value {
        let st = self.shared.status_snapshot();
        json!({
            "version": env!("CARGO_PKG_VERSION"),
            "model": {
                "id": model::MODEL_ID,
                "name": MODEL_NAME,
                "variant": MODEL_VARIANT,
                "phase": st.model_phase,
                "error": st.model_error,
                "notice": st.model_notice,
                "port": st.model_port,
                "sha256": model::GGUF_SHA256,
                "bytes": model::GGUF_BYTES,
            },
            "ocr": {
                "url": self.cfg.ocr_url,
                "language": self.cfg.ocr_language,
                "online": st.ocr_online,
                "checked": st.ocr_checked,
                "message": st.ocr_message,
            },
            "region": st.region,
            "selecting": st.selecting,
            "pipeline": st.pipeline,
            "pipeline_error": st.pipeline_error,
            "overlay_visible": st.overlay_visible,
            "last_cycle_ms": st.last_cycle_ms,
            "ocr_ms": st.ocr_ms,
            "translate_ms": st.translate_ms,
            "mcp": st.mcp_addr,
            "mcp_error": self.mcp_error,
            "history_count": self.shared.history.lock().unwrap().len(),
            "frame_count": self.shared.frame.lock().unwrap().len(),
        })
    }

    fn handle_command(&mut self, ctx: &egui::Context, tool: &str, args: &Value) -> Result<Value, String> {
        match tool {
            "app_get_status" => Ok(self.status_json()),
            "model_start" => {
                self.do_start_model();
                Ok(self.status_json())
            }
            "model_stop" => {
                self.do_stop_model();
                Ok(self.status_json())
            }
            "region_select" => {
                selector::start_selection(self.shared.clone())?;
                Ok(json!({"selecting": true}))
            }
            "region_set" => {
                let x = args.get("x").and_then(|v| v.as_i64()).ok_or_else(|| "缺少整数参数 x".to_string())? as i32;
                let y = args.get("y").and_then(|v| v.as_i64()).ok_or_else(|| "缺少整数参数 y".to_string())? as i32;
                let w = args.get("width").and_then(|v| v.as_i64()).ok_or_else(|| "缺少整数参数 width".to_string())?;
                let h = args.get("height").and_then(|v| v.as_i64()).ok_or_else(|| "缺少整数参数 height".to_string())?;
                if !(8..=20000).contains(&w) || !(8..=20000).contains(&h) {
                    return Err("区域无效：宽度与高度必须在 8–20000 像素之间".into());
                }
                let region = Region {
                    x,
                    y,
                    w: w as u32,
                    h: h as u32,
                };
                self.do_stop_translation();
                self.shared.set_status(|s| {
                    s.region = Some(region);
                    s.selecting = false;
                    s.pipeline_error.clear();
                });
                Ok(json!({"region": region}))
            }
            "region_clear" => {
                self.do_stop_translation();
                self.shared.set_status(|s| {
                    s.region = None;
                    s.pipeline_error.clear();
                });
                Ok(json!({"region": null}))
            }
            "translation_start" => {
                self.do_start_translation()?;
                Ok(self.status_json())
            }
            "translation_stop" => {
                self.do_stop_translation();
                Ok(self.status_json())
            }
            "get_translations" => {
                let limit = args
                    .get("limit")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(100)
                    .clamp(1, 10000) as usize;
                let h = self.shared.history.lock().unwrap();
                let total = h.len();
                let start = total.saturating_sub(limit);
                Ok(json!({"total": total, "items": h[start..].to_vec()}))
            }
            "get_current_frame" => {
                let f = self.shared.frame.lock().unwrap().clone();
                let st = self.shared.status_snapshot();
                Ok(json!({"region": st.region, "pipeline": st.pipeline, "paragraphs": f}))
            }
            "ocr_probe" => match probe_ocr_shared(&self.shared, &self.cfg) {
                Ok(ms) => Ok(json!({"online": true, "latency_ms": ms})),
                Err(e) => Ok(json!({"online": false, "message": e})),
            },
            "ocr_current" => ocr_current_result(&self.shared, &self.cfg),
            "get_config" => Ok(serde_json::to_value(&self.cfg).map_err(|e| e.to_string())?),
            "update_config" => {
                let patch = args.get("patch").cloned().unwrap_or_else(|| args.clone());
                if !patch.as_object().map(|o| !o.is_empty()).unwrap_or(false) {
                    return Err("update_config 需要至少一个配置字段".into());
                }
                let mut newcfg = apply_patch(self.cfg.clone(), &patch)?;
                if newcfg.autostart != self.cfg.autostart {
                    autostart::set_enabled(newcfg.autostart)?;
                    newcfg.autostart = autostart::is_enabled();
                }
                self.cfg = newcfg;
                self.cfg_dirty = false;
                if let Err(e) = self.cfg.save() {
                    self.save_error = format!("保存配置失败：{e}");
                    return Err(self.save_error.clone());
                }
                self.save_error.clear();
                *self.shared.config.lock().unwrap() = self.cfg.clone();
                self.mcp_port_text = self.cfg.mcp_port.to_string();
                self.ocr_url_text = self.cfg.ocr_url.clone();
                if Some((self.cfg.mcp_enabled, self.cfg.mcp_port)) != self.mcp_active {
                    self.mcp_restart_pending = true;
                }
                Ok(serde_json::to_value(&self.cfg).map_err(|e| e.to_string())?)
            }
            "window_show" => {
                self.show_main(ctx);
                Ok(json!({"visible": true}))
            }
            "window_hide" => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                self.pending_trim = true;
                Ok(json!({"visible": false}))
            }
            "app_exit" => {
                self.exit_deferred = Some(Instant::now());
                Ok(json!({"exiting": true}))
            }
            other => Err(format!("未知工具：{other}")),
        }
    }

    fn flush_mcp_restart(&mut self) {
        if !self.mcp_restart_pending {
            return;
        }
        self.mcp_restart_pending = false;
        if let Some(mut h) = self.mcp.take() {
            h.stop();
        }
        self.mcp_active = None;
        self.mcp_url.clear();
        self.mcp_error.clear();
        self.shared.status.lock().unwrap().mcp_addr.clear();
        if self.no_mcp || !self.cfg.mcp_enabled {
            return;
        }
        let notify = match self.shared.notify.lock().unwrap().clone() {
            Some(n) => n,
            None => return,
        };
        match mcp::spawn_mcp(self.shared.clone(), self.cfg.mcp_port, notify) {
            Ok((h, url)) => {
                self.mcp = Some(h);
                self.mcp_url = url.clone();
                self.mcp_active = Some((self.cfg.mcp_enabled, self.cfg.mcp_port));
                self.shared.set_status(|s| s.mcp_addr = url);
            }
            Err(e) => {
                self.mcp_error = e;
            }
        }
    }

    fn commit_config(&mut self) {
        self.cfg_dirty = false;
        self.cfg = self.cfg.clone().normalize();
        if let Err(e) = self.cfg.save() {
            self.save_error = format!("保存配置失败：{e}");
        } else {
            self.save_error.clear();
        }
        *self.shared.config.lock().unwrap() = self.cfg.clone();
        self.mcp_port_text = self.cfg.mcp_port.to_string();
        self.ocr_url_text = self.cfg.ocr_url.clone();
        if Some((self.cfg.mcp_enabled, self.cfg.mcp_port)) != self.mcp_active {
            self.mcp_restart_pending = true;
        }
    }

    fn export_history(&mut self) {
        let entries: Vec<HistoryEntry> = self.shared.history.lock().unwrap().clone();
        let dir = config::export_dir();
        if let Err(e) = std::fs::create_dir_all(&dir) {
            self.export_msg = format!("导出失败：{e}");
            return;
        }
        let path = dir.join(format!("history-{}.txt", now_local_compact()));
        let mut text = String::new();
        for e in &entries {
            text.push_str(&format!(
                "{}\t{}\t{}\t{}\r\n",
                e.time,
                e.src.replace('\n', " / "),
                e.dst.replace('\n', " "),
                e.region
            ));
        }
        match std::fs::write(&path, text) {
            Ok(()) => self.export_msg = format!("已导出 {} 条：{}", entries.len(), path.display()),
            Err(e) => self.export_msg = format!("导出失败：{e}"),
        }
    }

    fn shutdown(&mut self) {
        if self.shutdown_done {
            return;
        }
        self.shutdown_done = true;
        // 退出时记录窗口位置/尺寸/所在显示器（最小化状态不记录）
        self.save_window_placement();
        if let Some(tx) = self.shared.pipe_tx.lock().unwrap().clone() {
            let _ = tx.send(PipeMsg::Shutdown);
        }
        let _ = overlay::send_overlay_msg(&self.shared, overlay::OverlayMsg::Shutdown);
        if let Some(tx) = self.shared.model_tx.lock().unwrap().clone() {
            let _ = tx.send(ModelMsg::Shutdown);
        }
        // 等模型子进程退出；超时则按 PID 强制结束，防止遗留 llama-server
        let deadline = Instant::now() + Duration::from_millis(2500);
        while Instant::now() < deadline {
            if self
                .shared
                .model_pid
                .load(std::sync::atomic::Ordering::SeqCst)
                == 0
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        let pid = self
            .shared
            .model_pid
            .load(std::sync::atomic::Ordering::SeqCst);
        if pid != 0 {
            unsafe {
                use windows_sys::Win32::System::Threading::{
                    OpenProcess, TerminateProcess, PROCESS_TERMINATE,
                };
                let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
                if !h.is_null() {
                    let _ = TerminateProcess(h, 1);
                    windows_sys::Win32::Foundation::CloseHandle(h);
                }
            }
        }
        if let Some(j) = self.pipe_thread.take() {
            let _ = j.join();
        }
        if let Some(j) = self.overlay_thread.take() {
            let _ = j.join();
        }
        if let Some(j) = self.model_thread.take() {
            let _ = j.join();
        }
        if let Some(mut h) = self.mcp.take() {
            h.stop();
        }
        if let Some(t) = self.tray.take() {
            t.close();
        }
        // 退出时确保配置落盘
        if self.cfg_dirty {
            self.commit_config();
        } else if let Err(e) = self.cfg.save() {
            self.save_error = format!("保存配置失败：{e}");
        }
    }

    fn drain_events(&mut self, ctx: &egui::Context) {
        let events: Vec<UiEvent> = self.ui_rx.try_iter().collect();
        for ev in events {
            match ev {
                UiEvent::TrayOpenMain => self.show_main(ctx),
                UiEvent::TrayOpenSettings => {
                    self.show_main(ctx);
                    self.open_settings(ctx);
                }
                UiEvent::TrayExit => {
                    self.request_exit(ctx);
                }
            }
        }
        let cmds: Vec<AppCommand> = self.app_rx.try_iter().collect();
        let had_cmds = !cmds.is_empty();
        for cmd in cmds {
            // 阻塞型网络/OCR 工具交给独立线程执行并向 MCP 线程回包，UI 线程不阻塞
            if cmd.tool == "ocr_current" || cmd.tool == "ocr_probe" {
                let sh = self.shared.clone();
                let cfg = self.cfg.clone();
                let tool = cmd.tool.clone();
                let reply = cmd.reply;
                let _ = std::thread::Builder::new()
                    .name("ocr-tool".into())
                    .spawn(move || {
                        let res = if tool == "ocr_current" {
                            ocr_current_result(&sh, &cfg)
                        } else {
                            match probe_ocr_shared(&sh, &cfg) {
                                Ok(ms) => Ok(json!({"online": true, "latency_ms": ms})),
                                Err(e) => Ok(json!({"online": false, "message": e})),
                            }
                        };
                        let _ = reply.send(res);
                    });
                continue;
            }
            let res = self.handle_command(ctx, &cmd.tool, &cmd.args);
            let _ = cmd.reply.send(res);
            self.flush_mcp_restart();
        }
        if had_cmds {
            ctx.request_repaint();
        }
    }
}

impl eframe::App for ScreenTransApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.force_hide_first_frame {
            self.force_hide_first_frame = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }
        self.drain_events(ctx);
        let mut p: Palette = theme::resolve_palette(parse_theme(&self.cfg.theme), parse_accent(&self.cfg.accent));
        let mut m = theme::DensityMetrics::from_mode(
            parse_density(&self.cfg.density),
            parse_font(&self.cfg.font),
        );
        self.ensure_theme(ctx, &mut p, &mut m);
        if !self.placement_applied {
            self.apply_window_placement();
        }

        if let Some(t) = self.exit_deferred {
            if t.elapsed() >= Duration::from_millis(150) {
                self.exit_deferred = None;
                self.request_exit(ctx);
            } else {
                ctx.request_repaint_after(Duration::from_millis(150) - t.elapsed());
            }
        }
        // 切页动画收尾：150ms 内容微滑/淡入（指示条 140ms 同帧驱动）；动画结束立即停止重绘
        if let Some(t0) = self.page_anim_at {
            let dur = theme::motion_duration(150).as_millis().max(1) as u64;
            if t0.elapsed().as_millis() as u64 >= dur {
                self.page_anim_at = None;
            } else {
                ctx.request_repaint();
            }
        }
        let (anim_off, anim_alpha, _anim_t) = self.page_anim_state();

        if ctx.input(|i| i.viewport().close_requested()) {
            if self.cfg.close_to_tray && !self.exit_requested {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                self.pending_trim = true;
            }
        }
        if ctx.input(|i| i.modifiers.ctrl && !i.modifiers.alt && i.key_pressed(egui::Key::Comma)) {
            self.open_settings(ctx);
        }
        if ctx.input(|i| i.modifiers.ctrl && !i.modifiers.alt && i.key_pressed(egui::Key::Q)) {
            self.exit_requested = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }

        // 同步历史缓存（按版本号刷新：达到 10000 条上限后列表仍会更新）
        {
            let rev = self
                .shared
                .history_rev
                .load(std::sync::atomic::Ordering::SeqCst);
            if rev != self.history_rev_seen {
                self.history_view = self.shared.history.lock().unwrap().clone();
                self.history_rev_seen = rev;
            }
        }

        let st = self.shared.status_snapshot();
        let frame_snapshot = self.shared.frame.lock().unwrap().clone();

        // 空闲自动关闭模型：模型就绪、翻译已停止且无活动超过 idle_unload_secs → 关闭 llama-server（仅留主程序，CPU 归零）
        let unload_secs = self.cfg.idle_unload_secs;
        if st.model_phase == "ready" && st.pipeline != "running" && unload_secs > 0 {
            let idle = self.shared.idle_ms();
            let limit = unload_secs as u64 * 1000;
            if idle >= limit {
                if !self.idle_unloading {
                    self.idle_unloading = true;
                    self.shared.touch_activity();
                    let tx = self.shared.model_tx.lock().unwrap().clone();
                    if let Some(tx) = tx {
                        let _ = tx.send(ModelMsg::Stop);
                    }
                    self.shared.set_status(|s| {
                        s.model_notice = format!(
                            "空闲 {unload_secs} 秒，模型已自动关闭以释放内存与显存"
                        );
                    });
                }
            } else {
                // 只安排一次到期唤醒，不做周期轮询
                ctx.request_repaint_after(Duration::from_millis(limit - idle));
            }
        } else if st.model_phase != "ready" {
            self.idle_unloading = false;
        }

        let logical_w = ctx.content_rect().width();
        // 窄窗（< 980 pt）自动折叠为 84 pt；侧栏用户选择完整时固定 192 pt 默认并可拖动 76..=280 pt
        let auto_compact = logical_w < 980.0;
        let compact_fixed = auto_compact || self.cfg.sidebar == "compact";
        let mut panel = egui::SidePanel::left("sidebar").frame(
            egui::Frame::new()
                .fill(p.bg_canvas)
                .inner_margin(egui::Margin::symmetric(if compact_fixed { 6 } else { 12 }, 16)),
        );
        if compact_fixed {
            panel = panel.exact_width(84.0).resizable(false);
        } else {
            panel = panel
                .default_width(192.0)
                .width_range(76.0..=280.0)
                .resizable(true);
        }
        let nav_anim_on = self.page_anim_at.is_some();
        let mut switch_to: Option<usize> = None;
        panel.show(ctx, |ui| {
            ui.vertical(|ui| {
                let panel_w = ui.available_width() + if compact_fixed { 12.0 } else { 24.0 };
                let abbreviate = compact_fixed || panel_w < 132.0;
                if abbreviate {
                    ui.add(egui::Label::new(RichText::new("实译").size(m.h2_size).color(p.text_primary)).selectable(false));
                } else {
                    ui.add(egui::Label::new(RichText::new("屏幕实译").size(m.h2_size).color(p.text_primary)).selectable(false));
                    ui.add_space(2.0);
                    ui.add(egui::Label::new(RichText::new("日文 → 中文").size(m.caption_size).color(p.text_muted)).selectable(false));
                }
                ui.add_space(14.0);
                let mut centers = [0.0f32; 3];
                for i in 0..PAGES.len() {
                    let label = if abbreviate { PAGES_SHORT[i] } else { PAGES[i] };
                    let r = widgets::nav_item(ui, p, m, label, PAGES[i], self.page == i, abbreviate, false);
                    centers[i] = r.rect.center().y;
                    if r.clicked() {
                        switch_to = Some(i);
                    }
                    ui.add_space(2.0);
                }
                // 左侧 3px 强调色选中指示条：沿导航项纵向平滑跟滑（140ms，ease-out cubic）
                let to = centers.get(self.page).copied().unwrap_or(0.0);
                let y = if let Some(t0) = self.page_anim_at {
                    let dur = theme::motion_duration(140).as_secs_f32();
                    let t = if dur <= 0.0 {
                        1.0
                    } else {
                        (t0.elapsed().as_secs_f32() / dur).clamp(0.0, 1.0)
                    };
                    let ease = 1.0 - (1.0 - t).powi(3);
                    egui::lerp(self.nav_ind_from..=to, ease)
                } else {
                    to
                };
                self.nav_indicator_y = y;
                self.nav_centers = centers;
                let ind_x = ui.max_rect().left() + 4.0;
                let ind_rect = egui::Rect::from_min_size(
                    egui::pos2(ind_x, y - 9.0),
                    Vec2::new(3.0, 18.0),
                );
                ui.painter().rect_filled(
                    ind_rect,
                    egui::CornerRadius::ZERO,
                    p.accent_primary,
                );
            });
        });
        if nav_anim_on {
            ctx.request_repaint();
        }
        if let Some(i) = switch_to {
            self.switch_page(i);
            ctx.request_repaint();
        }

        egui::TopBottomPanel::top("header")
            .frame(
                egui::Frame::new()
                    .fill(p.bg_surface)
                    .inner_margin(egui::Margin::symmetric(m.header_pad_x, m.header_pad_y)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.multiply_opacity(anim_alpha);
                        ui.add(
                            egui::Label::new(
                                RichText::new(PAGES[self.page]).size(m.h1_size).color(p.text_primary),
                            )
                            .selectable(false),
                        );
                        let sub = match self.page {
                            0 => "拖选屏幕区域，自动识别日文并以中文覆盖",
                            1 => "当前会话识别并翻译过的段落记录",
                            _ => "使用流程、依赖前提与故障排查",
                        };
                        ui.add(
                            egui::Label::new(
                                RichText::new(sub).size(m.secondary_size).color(p.text_secondary),
                            )
                            .selectable(false),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let r1 = widgets::styled_button(ui, p, m, "关于", ButtonKind::Secondary, true, false);
                        if r1.clicked() {
                            self.about_open = true;
                            self.about_opened_at = Some(Instant::now());
                        }
                        ui.add_space(8.0);
                        let r2 = widgets::styled_button(ui, p, m, "设置", ButtonKind::Secondary, true, false);
                        if r2.clicked() {
                            self.open_settings(ctx);
                        }
                    });
                });
            });

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(p.bg_canvas)
                    .inner_margin(egui::Margin::same(m.page_pad)),
            )
            .show(ctx, |ui| {
                let content_rect = ui.max_rect();
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(content_rect.translate(Vec2::new(0.0, anim_off)))
                        .layout(Layout::top_down(Align::LEFT)),
                );
                child.multiply_opacity(anim_alpha);
                child.set_width(content_rect.width());
                child.set_clip_rect(content_rect.intersect(ui.clip_rect()));
                egui::ScrollArea::vertical()
                    .id_salt(("page_scroll", self.page))
                    .auto_shrink([false, false])
                    .show(&mut child, |ui| match self.page {
                        0 => self.page_translate(ui, ctx, p, m, &st, &frame_snapshot),
                        1 => self.page_history(ui, ctx, p, m),
                        _ => self.page_help(ui, p, m),
                    });
            });

        // 模态弹窗
        if self.settings_open {
            let opened = self.settings_opened_at;
            let close = widgets::centered_modal(ctx, p, m, "settings", "设置", opened, 720.0, 620.0, |ui| {
                self.settings_body(ui, ctx, p, m);
            });
            if close {
                self.settings_open = false;
                self.commit_config();
            }
        }
        if self.about_open {
            let opened = self.about_opened_at;
            let st2 = self.shared.status_snapshot();
            let close = widgets::centered_modal(ctx, p, m, "about", "关于", opened, 560.0, 460.0, |ui| {
                self.about_body(ui, p, m, &st2);
            });
            if close {
                self.about_open = false;
            }
        }
        if self.confirm_clear_open {
            let n = self.shared.history.lock().unwrap().len();
            let opened = self.confirm_clear_at;
            let mut confirm = false;
            let mut cancel = false;
            let close = widgets::centered_modal(ctx, p, m, "confirm_clear", "清空译文记录", opened, 460.0, 232.0, |ui| {
                ui.add(
                    egui::Label::new(
                        RichText::new(format!(
                            "将清空当前会话的全部译文记录（{n} 条），此操作不可撤销。"
                        ))
                        .size(m.body_size)
                        .color(p.text_primary),
                    )
                    .selectable(true),
                );
                ui.add_space(18.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::styled_button(ui, p, m, "确认清空", ButtonKind::Danger, true, false).clicked() {
                        confirm = true;
                    }
                    ui.add_space(8.0);
                    if widgets::styled_button(ui, p, m, "取消", ButtonKind::Secondary, true, false).clicked() {
                        cancel = true;
                    }
                });
            });
            if confirm || cancel || close {
                self.confirm_clear_open = false;
            }
            if confirm {
                self.shared.history.lock().unwrap().clear();
                self.shared.bump_history_rev();
                self.history_view.clear();
                self.history_rev_seen = self
                    .shared
                    .history_rev
                    .load(std::sync::atomic::Ordering::SeqCst);
            }
        }

        // 配置防抖落盘
        if self.cfg_dirty {
            let elapsed = self.cfg_last_change.elapsed();
            if elapsed >= Duration::from_millis(350) {
                self.commit_config();
                self.flush_mcp_restart();
            } else {
                // 确保防抖到期后有重绘把配置落盘（无后续输入事件也会保存）
                ctx.request_repaint_after(Duration::from_millis(350) - elapsed);
            }
        }
        // 本帧绘制结束后收缩工作集（隐藏到托盘 / 停止翻译后的空闲态）
        if self.pending_trim {
            self.pending_trim = false;
            crate::winutil::trim_current_process();
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.shutdown();
    }
}

impl ScreenTransApp {
    fn page_translate(
        &mut self,
        ui: &mut Ui,
        _ctx: &egui::Context,
        p: Palette,
        m: theme::DensityMetrics,
        st: &Status,
        frame: &[crate::shared::ParagraphView],
    ) {
        let (kind, title, desc) = compute_banner(st, &self.cfg);
        widgets::status_banner(ui, p, m, kind, &title, &desc);
        if let Some(n) = &self.notice {
            ui.add_space(6.0);
            widgets::status_banner(ui, p, m, StatusKind::Warning, "[警告] 配置提示", n);
        }
        if !self.save_error.is_empty() {
            ui.add_space(6.0);
            widgets::status_banner(ui, p, m, StatusKind::Danger, "[错误] 配置保存失败", &self.save_error);
        }
        ui.add_space(m.section_gap);

        // 操作卡片
        let ready = st.model_phase == "ready";
        let running = st.pipeline == "running";
        let b_start_model = st.model_phase == "stopped" || st.model_phase == "failed";
        let b_stop_model = ready && !running;
        let b_select = ready && !running && !st.selecting;
        let b_start_tr = ready && !running && st.region.is_some() && !st.selecting;
        let b_stop_tr = running;
        let mut action = None;
        widgets::surface_card(ui, p, m, |ui| {
            ui.add(egui::Label::new(RichText::new("操作").size(m.h3_size).color(p.text_primary)).selectable(false));
            ui.add_space(8.0);
            let row1 = action_buttons(
                ui,
                p,
                m,
                &[
                    ("启动模型", ButtonKind::Primary, b_start_model),
                    ("关闭模型", ButtonKind::Secondary, b_stop_model),
                ],
            );
            ui.add_space(m.row_gap);
            let row2 = action_buttons(
                ui,
                p,
                m,
                &[
                    ("选择区域", ButtonKind::Secondary, b_select),
                    ("开始翻译", ButtonKind::Primary, b_start_tr),
                    ("停止翻译", ButtonKind::Secondary, b_stop_tr),
                ],
            );
            if let Some(i) = row1 {
                action = Some(i);
            }
            if let Some(i) = row2 {
                action = Some(10 + i);
            }
            ui.add_space(10.0);
            let region_text = match st.region {
                Some(r) => format!("区域：x={}  y={}  宽={}  高={}（物理像素）", r.x, r.y, r.w, r.h),
                None => "区域：未选择".to_string(),
            };
            let ocr_text = if !st.ocr_checked {
                format!("OCR 服务：未检测（{}）", self.cfg.ocr_url)
            } else if st.ocr_online {
                format!("OCR 服务：在线（{}）", self.cfg.ocr_url)
            } else {
                format!("OCR 服务：离线（{}）", self.cfg.ocr_url)
            };
            ui.horizontal_wrapped(|ui| {
                ui.add(egui::Label::new(RichText::new(region_text).size(m.secondary_size).color(p.text_secondary)).selectable(true));
                ui.add_space(18.0);
                let c = if !st.ocr_checked {
                    p.text_muted
                } else if st.ocr_online {
                    p.status_success
                } else {
                    p.status_danger
                };
                ui.add(egui::Label::new(RichText::new(ocr_text).size(m.secondary_size).color(c)).selectable(true));
            });
        });
        match action {
            Some(0) => self.do_start_model(),
            Some(1) => self.do_stop_model(),
            Some(10) => {
                let _ = selector::start_selection(self.shared.clone());
            }
            Some(11) => {
                let _ = self.do_start_translation();
            }
            Some(12) => self.do_stop_translation(),
            _ => {}
        }
        ui.add_space(m.section_gap);

        // 服务状态三卡
        let avail = ui.available_width();
        let gap = 12.0;
        let cw = ((avail - gap * 2.0) / 3.0).max(160.0);
        let (model_value, model_color) = match st.model_phase.as_str() {
            "starting" => ("加载中…", p.status_info),
            "ready" => ("已就绪", p.status_success),
            "failed" => ("启动失败", p.status_danger),
            _ => ("未启动", p.text_muted),
        };
        let model_sub = if st.model_phase == "failed" && !st.model_error.is_empty() {
            st.model_error.clone()
        } else if st.model_phase == "ready" && st.model_port != 0 {
            format!("127.0.0.1:{} · {MODEL_NAME}", st.model_port)
        } else {
            format!("{MODEL_NAME} · Q4_K_M")
        };
        let (ocr_value, ocr_color) = if !st.ocr_checked {
            ("未检测", p.text_muted)
        } else if st.ocr_online {
            ("在线", p.status_success)
        } else {
            ("离线", p.status_danger)
        };
        let ocr_sub = if st.ocr_checked && st.ocr_online {
            format!("{} · 模型 {}", self.cfg.ocr_url.trim_start_matches("http://"), self.cfg.ocr_language)
        } else if !st.ocr_checked {
            self.cfg.ocr_url.clone()
        } else {
            "请手动启动本机 OCR 本地服务".to_string()
        };
        let (ov_value, ov_color) = if st.overlay_visible {
            ("显示中", p.status_success)
        } else {
            ("未显示", p.text_muted)
        };
        // 同排三张状态卡严格等高：按最长内容（多行说明换行后的高度）统一测算并应用到三张卡
        let inner_w = (cw - m.card_pad as f32 * 2.0).max(80.0);
        let measure_h = |text: &str, size: f32, color: Color32| -> f32 {
            ui.painter()
                .layout(
                    text.to_owned(),
                    FontId::proportional(size),
                    color,
                    inner_w.max(1.0),
                )
                .size()
                .y
        };
        let mut card_h: f32 = 0.0;
        for (title, value, sub) in [
            ("翻译模型", model_value, model_sub.as_str()),
            ("本地 OCR", ocr_value, ocr_sub.as_str()),
            ("覆盖层", ov_value, "点击穿透 · 不修改原程序"),
        ] {
            let th = measure_h(title, m.caption_size, p.text_muted);
            let vh = measure_h(value, m.h3_size, p.text_primary);
            let sh = measure_h(sub, m.caption_size, p.text_secondary);
            let hh = th + vh + sh + 8.0 + (m.card_pad as f32) * 2.0 + 2.0;
            card_h = card_h.max(hh);
        }
        ui.horizontal_top(|ui| {
            status_card(ui, p, m, cw, card_h, "翻译模型", model_value, model_color, &model_sub);
            ui.add_space(gap);
            status_card(ui, p, m, cw, card_h, "本地 OCR", ocr_value, ocr_color, &ocr_sub);
            ui.add_space(gap);
            status_card(ui, p, m, cw, card_h, "覆盖层", ov_value, ov_color, "点击穿透 · 不修改原程序");
        });
        ui.add_space(m.section_gap);

        // 当前译文表
        widgets::surface_card(ui, p, m, |ui| {
            ui.horizontal(|ui| {
                ui.add(egui::Label::new(RichText::new("当前译文（当前画面）").size(m.h3_size).color(p.text_primary)).selectable(false));
            });
            ui.add_space(8.0);
            let avail = ui.available_width();
            let w_seq = 44.0;
            let w_status = 76.0;
            let flex = ((avail - w_seq - w_status - 30.0) / 2.0).max(110.0);
            let widths = [w_seq, flex, flex, w_status];
            table_header(ui, p, m, &["序号", "原文（日文）", "译文（中文）", "状态"], &widths);
            if frame.is_empty() {
                ui.add_space(10.0);
                ui.add(egui::Label::new(RichText::new("暂无译文。点击「开始翻译」后，识别到的段落会显示在这里。").size(m.secondary_size).color(p.text_muted)).selectable(true));
                ui.add_space(6.0);
            } else {
                let max_rows = 200usize.min(frame.len());
                for (i, para) in frame.iter().take(max_rows).enumerate() {
                    let (sc, st_col) = match para.status.as_str() {
                        "失败" => ("失败", p.status_danger),
                        "缓存" => ("缓存", p.text_muted),
                        _ => ("已翻译", p.status_success),
                    };
                    let cells: [(String, Color32); 4] = [
                        ((i + 1).to_string(), p.text_secondary),
                        (one_line(&para.src), p.text_primary),
                        (one_line(&para.dst), p.text_primary),
                        (sc.to_string(), st_col),
                    ];
                    table_row(ui, p, m, &cells, &widths);
                }
                if frame.len() > max_rows {
                    ui.add(egui::Label::new(RichText::new(format!("找到 {} 段 · 显示 {} 段", frame.len(), max_rows)).size(m.caption_size).color(p.text_muted)).selectable(false));
                }
            }
        });
    }

    fn page_history(&mut self, ui: &mut Ui, ctx: &egui::Context, p: Palette, m: theme::DensityMetrics) {
        let total = self.history_view.len();
        let mut export = false;
        let mut clear = false;
        widgets::surface_card(ui, p, m, |ui| {
            ui.horizontal(|ui| {
                ui.add(egui::Label::new(RichText::new("译文记录").size(m.h3_size).color(p.text_primary)).selectable(false));
                ui.add_space(10.0);
                ui.add(egui::Label::new(RichText::new(format!("当前会话 {total} 条")).size(m.secondary_size).color(p.text_secondary)).selectable(false));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::styled_button(ui, p, m, "清空记录", ButtonKind::Danger, total > 0, false).clicked() {
                        clear = true;
                    }
                    ui.add_space(8.0);
                    if widgets::styled_button(ui, p, m, "导出记录", ButtonKind::Secondary, total > 0, false).clicked() {
                        export = true;
                    }
                });
            });
            if !self.export_msg.is_empty() {
                ui.add_space(6.0);
                ui.add(egui::Label::new(RichText::new(&self.export_msg).size(m.caption_size).color(p.text_secondary)).selectable(true));
            }
            ui.add_space(8.0);
            if total == 0 {
                ui.add_space(8.0);
                ui.add(egui::Label::new(RichText::new("暂无译文记录。选择翻译区域并开始翻译后，识别到的每一段会记录在这里。").size(m.secondary_size).color(p.text_muted)).selectable(true));
                ui.add_space(8.0);
                return;
            }
            let avail = ui.available_width();
            let w_time = 150.0;
            let w_region = 140.0;
            let flex = ((avail - w_time - w_region - 40.0) / 2.0).max(120.0);
            let widths = [w_time, flex, flex, w_region];
            table_header(ui, p, m, &["时间", "原文（日文）", "译文（中文）", "区域"], &widths);
            let row_h = 30.0;
            let snap = &self.history_view;
            egui::ScrollArea::vertical()
                .id_salt("history_scroll")
                .auto_shrink([false, false])
                .max_height(ui.available_height().max(200.0))
                .show_rows(ui, row_h, total, |ui, range| {
                    for i in range {
                        let e = &snap[i];
                        let cells: [(String, Color32); 4] = [
                            (e.time.clone(), p.text_secondary),
                            (one_line(&e.src), p.text_primary),
                            (one_line(&e.dst), p.text_primary),
                            (e.region.clone(), p.text_secondary),
                        ];
                        table_row(ui, p, m, &cells, &widths);
                    }
                });
        });
        let _ = ctx;
        if export {
            self.export_history();
        }
        if clear {
            self.confirm_clear_open = true;
            self.confirm_clear_at = Some(Instant::now());
        }
    }

    fn page_help(&self, ui: &mut Ui, p: Palette, m: theme::DensityMetrics) {
        let sections: [(&str, &[&str]); 5] = [
            (
                "使用流程",
                &[
                    "1. 点击「启动模型」：启动本机 llama-server 并加载 zhiyi-ime-translator-0.5B（首次约需数秒）。",
                    "2. 点击「选择区域」：在屏幕遮罩上按住鼠标左键拖动，框住要翻译的文字区域（Esc 或右键取消）。",
                    "3. 点击「开始翻译」：程序先探测本地 OCR 服务，随后持续监测区域画面并实时覆盖中文译文。",
                    "4. 点击「停止翻译」：隐藏覆盖层，保留区域与已加载模型；可再次开始翻译或重新选择区域。",
                    "5. 点击「关闭模型」：结束本机推理进程并释放显存。",
                    "6. 模型就绪且停止翻译后空闲达到设定秒数（默认 60 秒）会自动关闭模型进程，只保留主程序（空闲 CPU 为 0）；可在「设置 → 模型 → 空闲自动关闭模型」调整，0 表示不自动关闭。",
                ],
            ),
            (
                "依赖前提",
                &[
                    "本地 OCR：本程序只通过 HTTP 调用 127.0.0.1:1225 上已经运行的本机 OCR 服务，绝不启动或结束 OCR 进程。",
                    "请先自行启动本机 OCR 的本地服务，例如在 OCR 目录执行：OCR.exe --serve --port 1225。",
                    "翻译模型：本程序自带 llama.cpp 运行时（runtime/llama-vulkan 或 runtime/llama-cpu）与 runtime/models/zhiyi-mt-v5-1226-Q4_K_M.gguf。",
                ],
            ),
            (
                "Galgame 使用建议",
                &[
                    "建议游戏使用窗口化或无边框窗口模式；独占全屏（DirectX exclusive）下区域截图可能失败或全黑。",
                    "选区只框对话框文本区域即可；角色名若在角色名框内，会被识别为独立段落并单独翻译覆盖。",
                    "对话逐字显示时程序不会提前识别：文字停止变化并保持约 350 ms 后才触发 OCR，避免半句话被翻译。",
                    "目前仅支持横排文字；竖排文本不作适配。",
                ],
            ),
            (
                "故障排查",
                &[
                    "「模型启动失败」：确认 runtime/models 与 runtime/llama-vulkan（或 llama-cpu）文件完整，并查看日志目录中的 llama-server.log。",
                    "「本地 OCR 服务离线」：请手动启动本机 OCR 的本地 HTTP 服务并确认端口与设置中的 OCR 服务地址一致。",
                    "「截图失败」或覆盖层显示异常：将游戏切换为窗口化/无边框窗口模式，或重新选择区域。",
                    "本程序不注册任何全局快捷键，全部操作通过界面按钮（或 MCP 工具）完成。",
                ],
            ),
            (
                "配置与数据",
                &[
                    "配置文件：%LOCALAPPDATA%\\ScreenTrans\\config.json；日志：%LOCALAPPDATA%\\ScreenTrans\\logs\\。",
                    "译文记录默认只保存在内存中，仅在「译文记录」页点击「导出记录」时写入 %LOCALAPPDATA%\\ScreenTrans\\exports\\。",
                    "覆盖层只做屏幕像素覆盖，不修改、不保存、不注入任何原游戏或原程序的内容。",
                ],
            ),
        ];
        for (title, lines) in sections {
            widgets::surface_card(ui, p, m, |ui| {
                ui.add(egui::Label::new(RichText::new(title).size(m.h3_size).color(p.text_primary)).selectable(false));
                ui.add_space(6.0);
                for line in lines {
                    ui.add(egui::Label::new(RichText::new(*line).size(m.secondary_size).color(p.text_primary)).selectable(true));
                    ui.add_space(4.0);
                }
            });
            ui.add_space(m.section_gap);
        }
    }

    fn settings_body(&mut self, ui: &mut Ui, ctx: &egui::Context, p: Palette, m: theme::DensityMetrics) {
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(Vec2::new(120.0, 0.0), Layout::top_down(Align::LEFT), |ui| {
                ui.set_width(120.0);
                for (i, label) in SETTINGS_TABS.iter().enumerate() {
                    let r = widgets::nav_item(ui, p, m, label, label, self.settings_tab == i, false, true);
                    if r.clicked() {
                        self.settings_tab = i;
                    }
                    ui.add_space(2.0);
                }
            });
            ui.add_space(10.0);
            ui.allocate_ui_with_layout(Vec2::new((ui.available_width() - 4.0).max(200.0), 0.0), Layout::top_down(Align::LEFT), |ui| {
                ui.set_width(ui.available_width());
                match self.settings_tab {
                    0 => self.settings_general(ui, p, m),
                    1 => self.settings_model(ui, p, m),
                    2 => self.settings_ocr(ui, p, m),
                    3 => self.settings_overlay(ui, p, m),
                    _ => self.settings_service(ui, ctx, p, m),
                }
            });
        });
    }

    fn settings_general(&mut self, ui: &mut Ui, p: Palette, m: theme::DensityMetrics) {
        let cw = SETTING_CONTROL_W;
        setting_row(ui, p, m, "界面主题", "浅色 / 深色 / 跟随 Windows 系统", cw, |ui| {
            let mut cur = parse_theme(&self.cfg.theme);
            let opts = vec![
                (ThemeMode::System, "跟随系统".to_string()),
                (ThemeMode::Light, "浅色".to_string()),
                (ThemeMode::Dark, "深色".to_string()),
            ];
            if widgets::styled_dropdown(ui, p, m, "set_theme", "界面主题", &mut cur, &opts, cw) {
                self.cfg.theme = cur.id().into();
                self.touch_cfg();
            }
        });
        setting_row(ui, p, m, "强调色", "主按钮、选中指示条与焦点环的品牌色", cw, |ui| {
            let mut cur = parse_accent(&self.cfg.accent);
            let opts = vec![
                (AccentPreset::Blue, "澄明蓝".to_string()),
                (AccentPreset::Teal, "青瓷绿".to_string()),
                (AccentPreset::Indigo, "暮山紫".to_string()),
                (AccentPreset::Amber, "琥珀金".to_string()),
            ];
            if widgets::styled_dropdown(ui, p, m, "set_accent", "强调色", &mut cur, &opts, cw) {
                self.cfg.accent = cur.id().into();
                self.touch_cfg();
            }
        });
        setting_row(ui, p, m, "界面字体", "默认内嵌方正公文楷体，可切换微软雅黑 UI", cw, |ui| {
            let mut cur = parse_font(&self.cfg.font);
            let opts = vec![
                (FontChoice::FzGwKai, "方正公文楷体".to_string()),
                (FontChoice::MicrosoftYaHei, "微软雅黑 UI".to_string()),
            ];
            if widgets::styled_dropdown(ui, p, m, "set_font", "界面字体", &mut cur, &opts, cw) {
                self.cfg.font = cur.id().into();
                self.touch_cfg();
            }
        });
        setting_row(ui, p, m, "界面密度", "标准舒展 / 紧凑信息密集", cw, |ui| {
            let mut cur = parse_density(&self.cfg.density);
            let opts = vec![
                (DensityMode::Standard, "标准".to_string()),
                (DensityMode::Compact, "紧凑".to_string()),
            ];
            if widgets::styled_dropdown(ui, p, m, "set_density", "界面密度", &mut cur, &opts, cw) {
                self.cfg.density = cur.id().into();
                self.touch_cfg();
            }
        });
        setting_row(ui, p, m, "界面缩放", "50%–175%，立即生效", cw, |ui| {
            let mut v = self.cfg.ui_scale * 100.0;
            if slider_control(ui, p, m, &mut v, 50.0, 175.0, 5.0, "界面缩放百分比", |x| format!("{x:.0}%"), cw) {
                self.cfg.ui_scale = (v.round() / 100.0).clamp(0.5, 1.75);
                self.touch_cfg();
            }
        });
        setting_row(ui, p, m, "启动时侧栏", "完整展示页面标题或缩略为简称", cw, |ui| {
            if str_dropdown(ui, p, m, "set_sidebar", "启动时侧栏", &mut self.cfg.sidebar, &[("full", "完整展示"), ("compact", "缩略显示")], cw) {
                self.touch_cfg();
            }
        });
        let mut close_to_tray = self.cfg.close_to_tray;
        if toggle_row(ui, p, m, "关闭主窗口时隐藏到托盘", "关闭后程序留在系统托盘继续运行", &mut close_to_tray, "关闭主窗口时隐藏到托盘") {
            self.cfg.close_to_tray = close_to_tray;
            self.touch_cfg();
        }
        let mut autostart_now = self.cfg.autostart;
        if toggle_row(ui, p, m, "登录时启动", "在 Windows 启动文件夹创建「屏幕实译」快捷方式（不写注册表）", &mut autostart_now, "登录时启动") {
            match autostart::set_enabled(autostart_now) {
                Ok(()) => {
                    self.cfg.autostart = autostart::is_enabled();
                    self.autostart_msg.clear();
                    self.touch_cfg();
                }
                Err(e) => {
                    self.autostart_msg = format!("[错误] {e}");
                }
            }
        }
        if !self.autostart_msg.is_empty() {
            ui.add(egui::Label::new(RichText::new(&self.autostart_msg).size(m.caption_size).color(p.status_danger)).selectable(true));
        }
        let mut start_min = self.cfg.start_minimized;
        if toggle_row(ui, p, m, "启动时最小化到托盘", "下次启动直接隐藏主窗口", &mut start_min, "启动时最小化到托盘") {
            self.cfg.start_minimized = start_min;
            self.touch_cfg();
        }
    }

    fn settings_model(&mut self, ui: &mut Ui, p: Palette, m: theme::DensityMetrics) {
        let cw = SETTING_CONTROL_W;
        ui.add(egui::Label::new(RichText::new(MODEL_NAME).size(m.body_size).color(p.text_primary)).selectable(true));
        ui.add(egui::Label::new(RichText::new(format!("{} · 权重文件 runtime/models/zhiyi-mt-v5-1226-Q4_K_M.gguf（322 MB）", MODEL_VARIANT)).size(m.caption_size).color(p.text_muted)).selectable(true));
        ui.add_space(12.0);
        setting_row(ui, p, m, "模型", "当前仅内置 zhiyi-ime-translator-0.5B（0.5B 级日→中通用翻译）", cw, |ui| {
            let mut cur = self.cfg.model.clone();
            let opts = vec![("zhiyi-0.5b".to_string(), "zhiyi-ime-translator-0.5B · Q4_K_M".to_string())];
            if widgets::styled_dropdown(ui, p, m, "set_model", "翻译模型", &mut cur, &opts, cw) {
                self.cfg.model = cur;
                self.touch_cfg();
            }
        });
        setting_row(ui, p, m, "上下文长度", "llama-server 的 -c 参数（加载模型时生效）", cw, |ui| {
            if u32_dropdown(ui, p, m, "set_ctx", "上下文长度", &mut self.cfg.ctx_size, &[(1024, "1024"), (2048, "2048"), (4096, "4096")], cw) {
                self.touch_cfg();
            }
        });
        setting_row(ui, p, m, "最大生成长度", "单段译文的最大 token 数", cw, |ui| {
            let mut v = self.cfg.max_tokens as f32;
            if slider_control(ui, p, m, &mut v, 32.0, 256.0, 8.0, "最大生成长度", |x| format!("{x:.0}"), cw) {
                self.cfg.max_tokens = v.round() as u32;
                self.touch_cfg();
            }
        });
        let mut hist = self.cfg.use_history;
        if toggle_row(ui, p, m, "使用上一段日文作为上下文", "把上一段原文作为 Context 传给模型，改善人称与语气", &mut hist, "使用上一段日文作为上下文") {
            self.cfg.use_history = hist;
            self.touch_cfg();
        }
        setting_row(ui, p, m, "空闲自动关闭模型", "模型就绪且无翻译活动超过该秒数后自动关闭模型进程，回到零 CPU 占用（0 = 关闭）", cw, |ui| {
            let mut v = self.cfg.idle_unload_secs as f32;
            let fmt = |x: f32| {
                if x < 1.0 {
                    "关闭".to_string()
                } else {
                    format!("{x:.0} 秒")
                }
            };
            if slider_control(ui, p, m, &mut v, 0.0, 600.0, 10.0, "空闲自动关闭模型（秒）", fmt, cw) {
                self.cfg.idle_unload_secs = v.round() as u32;
                self.touch_cfg();
            }
        });
    }

    fn settings_ocr(&mut self, ui: &mut Ui, p: Palette, m: theme::DensityMetrics) {
        let cw = SETTING_CONTROL_W;
        setting_row(ui, p, m, "OCR 服务地址", "本机 OCR 的本地 HTTP 服务；本程序只探测与调用，不会启动它", cw, |ui| {
            let resp = text_input_resp(ui, p, m, &mut self.ocr_url_text, cw, "http://127.0.0.1:1225");
            if resp.changed() {
                let t = self.ocr_url_text.trim().trim_end_matches('/').to_string();
                if t.starts_with("http://") && t.len() > 7 && t != self.cfg.ocr_url {
                    self.cfg.ocr_url = t;
                    self.touch_cfg();
                }
            }
            if resp.lost_focus() {
                let t = self.ocr_url_text.trim().trim_end_matches('/').to_string();
                if t.starts_with("http://") && t.len() > 7 {
                    self.ocr_url_text = t.clone();
                    if t != self.cfg.ocr_url {
                        self.cfg.ocr_url = t;
                        self.touch_cfg();
                    }
                } else {
                    // 清空或非法输入：失焦回退到当前生效地址
                    self.ocr_url_text = self.cfg.ocr_url.clone();
                }
            }
        });
        setting_row(ui, p, m, "OCR 语言模型", "日文 Galgame 使用 japan", cw, |ui| {
            if str_dropdown(ui, p, m, "set_ocr_lang", "OCR 语言模型", &mut self.cfg.ocr_language, &[("japan", "日语（japan）"), ("chinese", "简体中文（chinese）"), ("chinese_cht", "繁体中文（chinese_cht）"), ("en", "英语（en）"), ("korean", "韩语（korean）"), ("cyrillic", "西里尔文（cyrillic）"), ("v6_tiny", "中英通用（v6_tiny）")], cw) {
                self.touch_cfg();
            }
        });
        let mut cls = self.cfg.ocr_cls;
        if toggle_row(ui, p, m, "纠正文字方向", "对倒置或旋转 180° 的文本启用方向纠正", &mut cls, "纠正文字方向") {
            self.cfg.ocr_cls = cls;
            self.touch_cfg();
        }
        setting_row(ui, p, m, "图像边长限制", "OCR 前把长边限制在指定像素内", cw, |ui| {
            if u32_dropdown(ui, p, m, "set_side_limit", "图像边长限制", &mut self.cfg.ocr_side_limit, &[(960, "960"), (2880, "2880"), (4320, "4320"), (999999, "无限制")], cw) {
                self.touch_cfg();
            }
        });
        setting_row(ui, p, m, "轮询间隔", "两次画面检测的最小间隔", cw, |ui| {
            let mut v = self.cfg.poll_ms as f32;
            if slider_control(ui, p, m, &mut v, 150.0, 2000.0, 50.0, "轮询间隔（毫秒）", |x| format!("{x:.0} ms"), cw) {
                self.cfg.poll_ms = v.round() as u32;
                self.touch_cfg();
            }
        });
        setting_row(ui, p, m, "稳定等待", "画面停止变化后等待多久再识别（等逐字显示结束）", cw, |ui| {
            let mut v = self.cfg.stable_ms as f32;
            if slider_control(ui, p, m, &mut v, 0.0, 1500.0, 50.0, "稳定等待（毫秒）", |x| format!("{x:.0} ms"), cw) {
                self.cfg.stable_ms = v.round() as u32;
                self.touch_cfg();
            }
        });
        setting_row(ui, p, m, "变化阈值", "缩略图中灰度差超过 12 的格子占比达到该百分比才认为画面变化", cw, |ui| {
            let mut v = self.cfg.change_threshold;
            if slider_control(ui, p, m, &mut v, 0.2, 10.0, 0.1, "变化阈值（面积百分比）", |x| format!("{x:.1}%"), cw) {
                self.cfg.change_threshold = (v * 10.0).round() / 10.0;
                self.touch_cfg();
            }
        });
    }

    fn settings_overlay(&mut self, ui: &mut Ui, p: Palette, m: theme::DensityMetrics) {
        let cw = SETTING_CONTROL_W;
        setting_row(ui, p, m, "背景不透明度", "覆盖原文的底色透明度", cw, |ui| {
            let mut v = self.cfg.overlay_opacity;
            if slider_control(ui, p, m, &mut v, 50.0, 100.0, 5.0, "背景不透明度", |x| format!("{x:.0}%"), cw) {
                self.cfg.overlay_opacity = v;
                self.touch_cfg();
            }
        });
        setting_row(ui, p, m, "背景色", "自动：取原文框内的中位色铺底", cw, |ui| {
            if str_dropdown(ui, p, m, "set_ov_bg", "背景色", &mut self.cfg.overlay_bg, &[("auto", "自动取原底色"), ("white", "白色"), ("dark", "深灰"), ("black", "黑色")], cw) {
                self.touch_cfg();
            }
        });
        setting_row(ui, p, m, "文字颜色", "自动：按底色亮度选黑或白", cw, |ui| {
            if str_dropdown(ui, p, m, "set_ov_text", "文字颜色", &mut self.cfg.overlay_text, &[("auto", "自动"), ("black", "黑色"), ("white", "白色")], cw) {
                self.touch_cfg();
            }
        });
        setting_row(ui, p, m, "字号", "匹配行高：按原文行高自适应缩小", cw, |ui| {
            if str_dropdown(ui, p, m, "set_ov_font", "字号", &mut self.cfg.overlay_font, &[("fit", "匹配行高"), ("14", "固定 14 px"), ("16", "固定 16 px"), ("18", "固定 18 px")], cw) {
                self.touch_cfg();
            }
        });
        setting_row(ui, p, m, "最小字号", "匹配行高时允许缩到的最小像素", cw, |ui| {
            let mut v = self.cfg.overlay_min_font;
            if slider_control(ui, p, m, &mut v, 8.0, 24.0, 1.0, "最小字号", |x| format!("{x:.0} px"), cw) {
                self.cfg.overlay_min_font = v;
                self.touch_cfg();
            }
        });
    }

    fn settings_service(&mut self, ui: &mut Ui, ctx: &egui::Context, p: Palette, m: theme::DensityMetrics) {
        let cw = SETTING_CONTROL_W;
        let mut enabled = self.cfg.mcp_enabled;
        if toggle_row(ui, p, m, "启用 MCP 服务", "在本机 127.0.0.1 上提供 Streamable HTTP MCP 接口", &mut enabled, "启用 MCP 服务") {
            self.cfg.mcp_enabled = enabled;
            self.touch_cfg();
        }
        setting_row(ui, p, m, "MCP 端口", "1024–65535；修改后立即重启 MCP 服务", cw, |ui| {
            let resp = text_input_resp(ui, p, m, &mut self.mcp_port_text, 140.0, "1227");
            if resp.changed() {
                // 仅允许数字：非数字字符（含粘贴内容）即时剔除，最多 5 位
                if !self.mcp_port_text.chars().all(|c| c.is_ascii_digit()) {
                    self.mcp_port_text.retain(|c| c.is_ascii_digit());
                }
                if self.mcp_port_text.len() > 5 {
                    self.mcp_port_text.truncate(5);
                }
                if let Ok(port) = self.mcp_port_text.trim().parse::<u16>() {
                    if (1024..=65535).contains(&port) && port != self.cfg.mcp_port {
                        self.cfg.mcp_port = port;
                        self.touch_cfg();
                    }
                }
            }
            if resp.lost_focus() {
                match self
                    .mcp_port_text
                    .trim()
                    .parse::<u16>()
                    .ok()
                    .filter(|p| (1024..=65535).contains(p))
                {
                    Some(port) => {
                        self.mcp_port_text = port.to_string();
                        if port != self.cfg.mcp_port {
                            self.cfg.mcp_port = port;
                            self.touch_cfg();
                        }
                    }
                    None => self.mcp_port_text = self.cfg.mcp_port.to_string(),
                }
            }
            ui.add_space(6.0);
            if widgets::styled_button(ui, p, m, "复制接入信息", ButtonKind::Secondary, true, false).clicked() {
                let addr = if self.mcp_url.is_empty() {
                    format!("http://127.0.0.1:{}/mcp", self.cfg.mcp_port)
                } else {
                    self.mcp_url.clone()
                };
                let text = format!(
                    "{{\"mcpServers\":{{\"screentrans\":{{\"url\":\"{addr}\"}}}}}}"
                );
                ctx.copy_text(text);
            }
        });
        let addr = if self.mcp_url.is_empty() {
            if !self.mcp_error.is_empty() {
                format!("MCP 未启动：{}", self.mcp_error)
            } else if !self.cfg.mcp_enabled {
                "MCP 已关闭".to_string()
            } else {
                "MCP 未启动".to_string()
            }
        } else {
            self.mcp_url.clone()
        };
        ui.add_space(2.0);
        ui.add(egui::Label::new(RichText::new(format!("当前接入地址：{addr}")).size(m.secondary_size).color(p.text_secondary)).selectable(true));
        ui.add_space(6.0);
        ui.add(egui::Label::new(RichText::new("客户端配置示例（复制接入信息可得到完整 JSON）：").size(m.caption_size).color(p.text_muted)).selectable(true));
        let example_addr = if self.mcp_url.is_empty() {
            format!("http://127.0.0.1:{}/mcp", self.cfg.mcp_port)
        } else {
            self.mcp_url.clone()
        };
        ui.add(
            egui::Label::new(
                RichText::new(format!(
                    "{{\"mcpServers\":{{\"screentrans\":{{\"url\":\"{example_addr}\"}}}}}}"
                ))
                .size(m.caption_size)
                .color(p.text_secondary),
            )
            .selectable(true),
        );
    }

    fn about_body(&self, ui: &mut Ui, p: Palette, m: theme::DensityMetrics, st: &Status) {
        let dpi_pct = winutil::window_dpi_percent(self.applied_hwnd);
        let lines: Vec<(String, String)> = vec![
            ("应用".into(), format!("屏幕实译 {}", env!("CARGO_PKG_VERSION"))),
            ("构建".into(), "Rust + egui 0.33.3（Glow）· x64 · AccessKit".into()),
            ("翻译模型".into(), format!("{MODEL_NAME} · {MODEL_VARIANT}")),
            (
                "模型文件".into(),
                "runtime\\models\\zhiyi-mt-v5-1226-Q4_K_M.gguf".into(),
            ),
            (
                "本地 OCR".into(),
                format!(
                    "{} · {}",
                    self.cfg.ocr_url,
                    if st.ocr_online { "在线" } else { "离线" }
                ),
            ),
            (
                "MCP".into(),
                if self.mcp_url.is_empty() {
                    "未启动".to_string()
                } else {
                    self.mcp_url.clone()
                },
            ),
            (
                "渲染".into(),
                format!(
                    "OpenGL（Glow）· 系统 DPI {dpi_pct}% · 界面缩放 {:.0}%",
                    self.cfg.ui_scale * 100.0
                ),
            ),
            ("配置".into(), config::config_path().display().to_string()),
            ("日志".into(), config::log_dir().display().to_string()),
            ("导出".into(), config::export_dir().display().to_string()),
        ];
        for (k, v) in lines {
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(Vec2::new(84.0, 0.0), Layout::top_down(Align::LEFT), |ui| {
                    ui.set_width(84.0);
                    ui.add(egui::Label::new(RichText::new(k).size(m.secondary_size).color(p.text_muted)).selectable(false));
                });
                ui.allocate_ui_with_layout(Vec2::new((ui.available_width() - 4.0).max(120.0), 0.0), Layout::top_down(Align::LEFT), |ui| {
                    ui.set_width(ui.available_width());
                    ui.add(egui::Label::new(RichText::new(v).size(m.secondary_size).color(p.text_primary)).selectable(true));
                });
            });
            ui.add_space(7.0);
        }
        ui.add_space(4.0);
        ui.add(
            egui::Label::new(
                RichText::new(format!(
                    "诊断：最近一轮 {} ms · OCR {} ms · 翻译 {} ms",
                    st.last_cycle_ms, st.ocr_ms, st.translate_ms
                ))
                .size(m.caption_size)
                .color(p.text_muted),
            )
            .selectable(true),
        );
        ui.add_space(4.0);
        ui.add(egui::Label::new(RichText::new("翻译模型：zhiyi-ime-translator-0.5B（Apache-2.0）；llama.cpp（MIT）；本地 OCR 为外部独立程序。").size(m.caption_size).color(p.text_muted)).selectable(true));
    }
}

fn probe_ocr_shared(shared: &Shared, cfg: &Config) -> Result<u128, String> {
    let res = ocrclient::probe(&cfg.ocr_url, Duration::from_millis(1200));
    match &res {
        Ok(_) => shared.set_status(|s| {
            s.ocr_online = true;
            s.ocr_checked = true;
            s.ocr_message.clear();
        }),
        Err(e) => shared.set_status(|s| {
            s.ocr_online = false;
            s.ocr_checked = true;
            s.ocr_message = e.clone();
        }),
    }
    res
}

/// 对当前选区做一次区域截图 + OCR（供 MCP `ocr_current` 使用；调用方负责放在后台线程，避免阻塞 UI）。
fn ocr_current_result(shared: &Shared, cfg: &Config) -> Result<Value, String> {
    let st = shared.status_snapshot();
    let region = st.region.ok_or_else(|| "尚未设置翻译区域".to_string())?;
    let img = capture::capture_region(region.x, region.y, region.w, region.h)
        .map_err(|e| format!("截图失败：{e}"))?;
    let png = capture::encode_png(&img)?;
    let lines = ocrclient::recognize(
        &cfg.ocr_url,
        &png,
        &cfg.ocr_language,
        cfg.ocr_cls,
        cfg.ocr_side_limit,
    )?;
    let arr: Vec<Value> = lines
        .iter()
        .map(|l| {
            json!({
                "text": l.text,
                "score": l.score,
                "x": l.left,
                "y": l.top,
                "w": l.right - l.left,
                "h": l.bottom - l.top,
            })
        })
        .collect();
    Ok(json!({ "region": region, "lines": arr }))
}

fn compute_banner(st: &Status, cfg: &Config) -> (StatusKind, String, String) {
    if st.model_phase == "failed" {
        return (
            StatusKind::Danger,
            "[错误] 模型启动失败".into(),
            st.model_error.clone(),
        );
    }
    if st.model_phase == "starting" {
        return (
            StatusKind::Info,
            "[信息] 模型加载中…".into(),
            "正在启动本地推理服务并载入权重，请稍候。".into(),
        );
    }
    if st.model_phase == "stopped" && !st.model_notice.is_empty() {
        return (
            StatusKind::Info,
            format!("[信息] {}", st.model_notice),
            "再次翻译前请点击「启动模型」；空闲自动关闭时间可在「设置 → 模型」调整（0 = 关闭）。"
                .into(),
        );
    }
    if st.model_phase == "stopped" {
        return (
            StatusKind::Info,
            "[信息] 模型未启动".into(),
            "请先点击「启动模型」加载本地翻译模型。".into(),
        );
    }
    if st.pipeline == "starting" {
        return (
            StatusKind::Info,
            "[信息] 正在启动翻译…".into(),
            format!("正在探测本机 OCR 服务（{}），随后开始实时翻译。", cfg.ocr_url),
        );
    }
    if st.selecting {
        return (
            StatusKind::Info,
            "[信息] 正在选择翻译区域".into(),
            "在屏幕上按住鼠标左键拖动框选；Esc 或右键取消。".into(),
        );
    }
    if st.pipeline == "running" {
        if !st.pipeline_error.is_empty() {
            return (
                StatusKind::Warning,
                "[警告] 翻译中出现异常".into(),
                st.pipeline_error.clone(),
            );
        }
        return (
            StatusKind::Info,
            "[信息] 正在翻译".into(),
            format!("每 {} ms 检测一次画面变化，识别到日文后即以中文覆盖。", cfg.poll_ms),
        );
    }
    if !st.pipeline_error.is_empty() {
        return (
            StatusKind::Warning,
            "[警告] 无法开始翻译".into(),
            st.pipeline_error.clone(),
        );
    }
    if st.ocr_checked && !st.ocr_online {
        return (
            StatusKind::Warning,
            "[警告] 本地 OCR 服务离线".into(),
            format!(
                "未检测到 {}。请先手动启动本机 OCR 的本地服务，例如在 OCR 目录运行 OCR.exe --serve --port 1225（本程序不会代为启动）。",
                cfg.ocr_url
            ),
        );
    }
    match st.region {
        Some(r) => (
            StatusKind::Info,
            format!("[信息] 已选定区域 {}×{}", r.w, r.h),
            "点击「开始翻译」开始实时翻译；可随时重新选择区域。".into(),
        ),
        None => (
            StatusKind::Info,
            "[信息] 模型已就绪".into(),
            "点击「选择区域」在屏幕上拖选要翻译的文本区域。".into(),
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn action_buttons(
    ui: &mut Ui,
    p: Palette,
    m: theme::DensityMetrics,
    items: &[(&str, ButtonKind, bool)],
) -> Option<usize> {
    let font = FontId::proportional(m.body_size);
    let mut w = 68.0f32;
    for (label, kind, _) in items {
        let g = ui
            .painter()
            .layout_no_wrap((*label).to_owned(), font.clone(), Color32::WHITE);
        let pad = if matches!(kind, ButtonKind::Primary) { 18.0 } else { 14.0 };
        w = w.max(g.size().x + pad * 2.0);
    }
    let mut clicked = None;
    ui.horizontal(|ui| {
        for (i, (label, kind, enabled)) in items.iter().enumerate() {
            let resp = ui
                .allocate_ui_with_layout(
                    Vec2::new(w, m.control_height),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.set_width(w);
                        widgets::styled_button(ui, p, m, label, *kind, *enabled, true)
                    },
                )
                .inner;
            if *enabled && resp.clicked() {
                clicked = Some(i);
            }
        }
    });
    clicked
}

fn status_card(
    ui: &mut Ui,
    p: Palette,
    m: theme::DensityMetrics,
    width: f32,
    height: f32,
    title: &str,
    value: &str,
    value_color: Color32,
    sub: &str,
) {
    ui.allocate_ui_with_layout(Vec2::new(width, height), Layout::top_down(Align::LEFT), |ui| {
        ui.set_width(width);
        egui::Frame::new()
            .fill(p.bg_surface)
            .stroke(egui::Stroke::new(1.0, p.border_subtle))
            .corner_radius(egui::CornerRadius::ZERO)
            .inner_margin(egui::Margin::same(m.card_pad))
            .show(ui, |ui| {
                ui.set_width((width - m.card_pad as f32 * 2.0).max(80.0));
                ui.set_min_height((height - m.card_pad as f32 * 2.0 - 2.0).max(0.0));
                ui.add(egui::Label::new(RichText::new(title).size(m.caption_size).color(p.text_muted)).selectable(false));
                ui.add_space(4.0);
                ui.add(egui::Label::new(RichText::new(value).size(m.h3_size).color(value_color)).selectable(true));
                ui.add_space(4.0);
                ui.add(egui::Label::new(RichText::new(sub).size(m.caption_size).color(p.text_secondary)).selectable(true));
            });
    });
}

fn one_line(s: &str) -> String {
    s.replace('\n', " ")
}

fn table_header(ui: &mut Ui, p: Palette, m: theme::DensityMetrics, cols: &[&str], widths: &[f32]) {
    let h = 32.0;
    let inner_pad = 6.0;
    let total: f32 = widths.iter().sum::<f32>() + 10.0 * (widths.len() as f32 - 1.0) + inner_pad * 2.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width().max(total), h), egui::Sense::hover());
    ui.painter().rect_filled(rect, egui::CornerRadius::ZERO, p.bg_canvas);
    ui.painter().line_segment(
        [egui::pos2(rect.left(), rect.bottom()), egui::pos2(rect.right(), rect.bottom())],
        egui::Stroke::new(1.0, p.border_control),
    );
    let mut x = rect.left() + inner_pad;
    for (i, c) in cols.iter().enumerate() {
        let w = widths[i];
        let cr = egui::Rect::from_min_size(egui::pos2(x, rect.top()), Vec2::new(w, h));
        ui.painter().text(
            egui::pos2(cr.left(), cr.center().y),
            egui::Align2::LEFT_CENTER,
            *c,
            FontId::proportional(m.h3_size),
            p.text_primary,
        );
        x += w + 10.0;
    }
}

fn table_row(ui: &mut Ui, _p: Palette, m: theme::DensityMetrics, cells: &[(String, Color32)], widths: &[f32]) {
    let row_h = 30.0;
    ui.horizontal(|ui| {
        for (i, (text, color)) in cells.iter().enumerate() {
            let w = widths[i];
            ui.allocate_ui_with_layout(
                Vec2::new(w, row_h),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.set_width(w);
                    ui.add(
                        egui::Label::new(RichText::new(text).size(m.body_size - 1.0).color(*color))
                            .truncate()
                            .selectable(true),
                    );
                },
            );
        }
    });
}

fn setting_row(
    ui: &mut Ui,
    p: Palette,
    m: theme::DensityMetrics,
    label: &str,
    desc: &str,
    control_w: f32,
    add: impl FnOnce(&mut Ui),
) {
    let total = ui.available_width();
    if total < control_w + 260.0 {
        // 窄窗断点：标题说明在上、控件列在下（标签 → 数值/单位顺序不反转）
        ui.vertical(|ui| {
            ui.add(egui::Label::new(RichText::new(label).size(m.body_size).color(p.text_primary)).selectable(false));
            if !desc.is_empty() {
                ui.add(egui::Label::new(RichText::new(desc).size(m.caption_size).color(p.text_muted)).selectable(false));
            }
            ui.add_space(4.0);
            let w = control_w.min(ui.available_width().max(120.0));
            ui.allocate_ui_with_layout(
                Vec2::new(w, m.control_height),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.set_width(w);
                    add(ui);
                },
            );
        });
    } else {
        ui.horizontal_top(|ui| {
            let left_w = (total - control_w - 14.0).max(120.0);
            ui.allocate_ui_with_layout(Vec2::new(left_w, 0.0), Layout::top_down(Align::LEFT), |ui| {
                ui.set_width(left_w);
                ui.add(egui::Label::new(RichText::new(label).size(m.body_size).color(p.text_primary)).selectable(false));
                if !desc.is_empty() {
                    ui.add(egui::Label::new(RichText::new(desc).size(m.caption_size).color(p.text_muted)).selectable(false));
                }
            });
            ui.allocate_ui_with_layout(
                Vec2::new(control_w, m.control_height),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.set_width(control_w);
                    add(ui);
                },
            );
        });
    }
    // 行间 1px border_subtle 分隔线（横跨整行，左右与控件列/说明列对齐）
    ui.add_space(8.0);
    let (sep_rect, _) = ui.allocate_exact_size(Vec2::new(total, 1.0), egui::Sense::hover());
    ui.painter().rect_filled(sep_rect, egui::CornerRadius::ZERO, p.border_subtle);
    ui.add_space(10.0);
}

fn toggle_row(
    ui: &mut Ui,
    p: Palette,
    m: theme::DensityMetrics,
    label: &str,
    desc: &str,
    value: &mut bool,
    a11y: &str,
) -> bool {
    let mut changed = false;
    setting_row(ui, p, m, label, desc, SETTING_CONTROL_W, |ui| {
        let r = widgets::toggle_switch_only(ui, p, m, value, a11y);
        if r.changed() {
            changed = true;
        }
    });
    changed
}

fn str_dropdown(
    ui: &mut Ui,
    p: Palette,
    m: theme::DensityMetrics,
    id: &str,
    label: &str,
    value: &mut String,
    opts: &[(&str, &str)],
    width: f32,
) -> bool {
    let mut cur = value.clone();
    let options: Vec<(String, String)> = opts
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    let changed = widgets::styled_dropdown(ui, p, m, id, label, &mut cur, &options, width);
    if changed {
        *value = cur;
    }
    changed
}

fn u32_dropdown(
    ui: &mut Ui,
    p: Palette,
    m: theme::DensityMetrics,
    id: &str,
    label: &str,
    value: &mut u32,
    opts: &[(u32, &str)],
    width: f32,
) -> bool {
    let mut cur = *value;
    let options: Vec<(u32, String)> = opts
        .iter()
        .map(|(k, v)| (*k, (*v).to_string()))
        .collect();
    let changed = widgets::styled_dropdown(ui, p, m, id, label, &mut cur, &options, width);
    if changed {
        *value = cur;
    }
    changed
}

#[allow(clippy::too_many_arguments)]
fn slider_control(
    ui: &mut Ui,
    p: Palette,
    m: theme::DensityMetrics,
    value: &mut f32,
    min: f32,
    max: f32,
    step: f32,
    label: &str,
    fmt: impl Fn(f32) -> String,
    width: f32,
) -> bool {
    let sw = (width - 66.0).max(120.0);
    let r = widgets::styled_slider(ui, p, value, min, max, step, sw, label);
    let txt = fmt(*value);
    ui.allocate_ui_with_layout(
        Vec2::new(60.0, 28.0),
        Layout::right_to_left(Align::Center),
        |ui| {
            ui.set_width(60.0);
            ui.add(
                egui::Label::new(RichText::new(txt).size(m.caption_size).color(p.text_secondary))
                    .selectable(false),
            );
        },
    );
    r.changed()
}

fn text_input_resp(
    ui: &mut Ui,
    p: Palette,
    m: theme::DensityMetrics,
    value: &mut String,
    width: f32,
    hint: &str,
) -> egui::Response {
    // 自绘输入框外框：静息 1px border_control；聚焦 2px 品牌强调色 focus_ring（不使用黑色描边）
    let id = ui.make_persistent_id(("screentrans_input", hint, width as i32));
    let focused = ui.memory(|mem| mem.has_focus(id));
    let stroke_color = if focused { p.accent_primary } else { p.border_control };
    let stroke_w = if focused { 2.0 } else { 1.0 };
    let resp = egui::Frame::new()
        .fill(p.bg_control)
        .stroke(egui::Stroke::new(stroke_w, stroke_color))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::same(1))
        .show(ui, |ui| {
            ui.add(
                egui::TextEdit::singleline(value)
                    .id(id)
                    .frame(false)
                    .desired_width((width - 6.0).max(40.0))
                    .font(FontId::proportional(m.body_size))
                    .text_color(p.text_primary)
                    .hint_text(RichText::new(hint).color(p.text_muted))
                    .margin(egui::Margin::symmetric(8, 6)),
            )
        })
        .inner;
    if resp.has_focus() != focused {
        ui.ctx().request_repaint();
    }
    resp
}
