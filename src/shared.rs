use std::sync::Mutex;
use std::sync::mpsc::Sender;

use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::model::ModelMsg;
use crate::overlay::OverlayMsg;
use crate::pipeline::PipeMsg;

pub type Notify = std::sync::Arc<dyn Fn() + Send + Sync>;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Region {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

impl Region {
    pub fn valid(&self) -> bool {
        self.w >= 8 && self.h >= 8 && self.w <= 20000 && self.h <= 20000
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ParagraphView {
    pub src: String,
    pub dst: String,
    pub status: String,
    pub ms: u64,
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

#[derive(Clone, Debug, Serialize)]
pub struct HistoryEntry {
    pub time: String,
    pub src: String,
    pub dst: String,
    pub region: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Status {
    pub model_phase: String,
    pub model_error: String,
    /// 模型被空闲自动关闭后的提示（非错误）；手动关闭/重新启动时清空。
    pub model_notice: String,
    pub model_port: u16,
    pub pipeline: String,
    pub pipeline_error: String,
    pub region: Option<Region>,
    pub selecting: bool,
    pub ocr_online: bool,
    pub ocr_checked: bool,
    pub ocr_message: String,
    pub overlay_visible: bool,
    pub last_cycle_ms: u64,
    pub ocr_ms: u64,
    pub translate_ms: u64,
    pub mcp_addr: String,
}

impl Default for Status {
    fn default() -> Self {
        Self {
            model_phase: "stopped".into(),
            model_error: String::new(),
            model_notice: String::new(),
            model_port: 0,
            pipeline: "idle".into(),
            pipeline_error: String::new(),
            region: None,
            selecting: false,
            ocr_online: false,
            ocr_checked: false,
            ocr_message: String::new(),
            overlay_visible: false,
            last_cycle_ms: 0,
            ocr_ms: 0,
            translate_ms: 0,
            mcp_addr: String::new(),
        }
    }
}

pub struct Shared {
    pub status: Mutex<Status>,
    pub config: Mutex<Config>,
    pub frame: Mutex<Vec<ParagraphView>>,
    pub history: Mutex<Vec<HistoryEntry>>,
    pub notify: Mutex<Option<Notify>>,
    pub model_tx: Mutex<Option<Sender<ModelMsg>>>,
    pub pipe_tx: Mutex<Option<Sender<PipeMsg>>>,
    pub overlay_tx: Mutex<Option<Sender<OverlayMsg>>>,
    pub app_tx: Mutex<Option<Sender<AppCommand>>>,
    pub ui_tx: Mutex<Option<Sender<UiEvent>>>,
    pub model_pid: std::sync::atomic::AtomicU32,
    /// 最近一次“活动”时间（UNIX 毫秒）：模型就绪、翻译轮询、翻译请求都会刷新。
    pub activity_ms: std::sync::atomic::AtomicU64,
    /// 译文记录版本号：每次增删/截断/清空都递增，UI 用它判断是否需要刷新（长度封顶后仍能刷新）。
    pub history_rev: std::sync::atomic::AtomicU64,
    /// 覆盖层窗口句柄（0 表示未创建/转储模式）；发送覆盖层消息后向它投递唤醒消息泵的 WM_APP 消息。
    pub overlay_hwnd: std::sync::atomic::AtomicIsize,
}

impl Shared {
    pub fn new(config: Config) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            status: Mutex::new(Status::default()),
            config: Mutex::new(config),
            frame: Mutex::new(Vec::new()),
            history: Mutex::new(Vec::new()),
            notify: Mutex::new(None),
            model_tx: Mutex::new(None),
            pipe_tx: Mutex::new(None),
            overlay_tx: Mutex::new(None),
            app_tx: Mutex::new(None),
            ui_tx: Mutex::new(None),
            model_pid: std::sync::atomic::AtomicU32::new(0),
            activity_ms: std::sync::atomic::AtomicU64::new(crate::winutil::now_ms()),
            history_rev: std::sync::atomic::AtomicU64::new(0),
            overlay_hwnd: std::sync::atomic::AtomicIsize::new(0),
        })
    }

    pub fn bump_history_rev(&self) {
        self.history_rev
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn touch_activity(&self) {
        self.activity_ms
            .store(crate::winutil::now_ms(), std::sync::atomic::Ordering::SeqCst);
    }

    pub fn idle_ms(&self) -> u64 {
        crate::winutil::now_ms().saturating_sub(
            self.activity_ms.load(std::sync::atomic::Ordering::SeqCst),
        )
    }

    pub fn notify(&self) {
        let n = self.notify.lock().unwrap().clone();
        if let Some(n) = n {
            n();
        }
    }

    pub fn set_status<F: FnOnce(&mut Status)>(&self, f: F) {
        {
            let mut s = self.status.lock().unwrap();
            f(&mut s);
        }
        self.notify();
    }

    pub fn status_snapshot(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    pub fn config_snapshot(&self) -> Config {
        self.config.lock().unwrap().clone()
    }
}

/// 由 MCP 线程发往 UI 线程的指令；UI 处理完毕后通过 reply 回传结果。
pub struct AppCommand {
    pub tool: String,
    pub args: serde_json::Value,
    pub reply: Sender<Result<serde_json::Value, String>>,
}

#[derive(Debug, Clone)]
pub enum UiEvent {
    TrayOpenMain,
    TrayOpenSettings,
    TrayExit,
}
