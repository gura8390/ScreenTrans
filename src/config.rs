use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    // 通用
    pub theme: String,
    pub accent: String,
    pub font: String,
    pub density: String,
    pub ui_scale: f32,
    pub sidebar: String,
    pub close_to_tray: bool,
    pub autostart: bool,
    pub start_minimized: bool,
    // 模型
    pub model: String,
    pub ctx_size: u32,
    pub max_tokens: u32,
    pub use_history: bool,
    /// 模型就绪但无翻译活动超过该秒数则自动关闭模型（0 = 关闭该功能）
    pub idle_unload_secs: u32,
    // 识别
    pub ocr_url: String,
    pub ocr_language: String,
    pub ocr_cls: bool,
    pub ocr_side_limit: u32,
    pub poll_ms: u32,
    pub stable_ms: u32,
    pub change_threshold: f32,
    // 覆盖层
    pub overlay_opacity: f32,
    pub overlay_bg: String,
    pub overlay_text: String,
    pub overlay_font: String,
    pub overlay_min_font: f32,
    // 本地服务
    pub mcp_enabled: bool,
    pub mcp_port: u16,
    // 窗口位置记忆（物理像素 + 所在显示器设备名；退出时记录，启动时校验后恢复）
    pub window_x: Option<i32>,
    pub window_y: Option<i32>,
    pub window_w: Option<i32>,
    pub window_h: Option<i32>,
    pub window_monitor: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            theme: "system".into(),
            accent: "blue".into(),
            font: "kai".into(),
            density: "standard".into(),
            ui_scale: 1.0,
            sidebar: "full".into(),
            close_to_tray: true,
            autostart: false,
            start_minimized: false,
            model: "zhiyi-0.5b".into(),
            ctx_size: 1024,
            max_tokens: 128,
            use_history: true,
            idle_unload_secs: 60,
            ocr_url: "http://127.0.0.1:1225".into(),
            ocr_language: "japan".into(),
            ocr_cls: false,
            ocr_side_limit: 960,
            poll_ms: 250,
            stable_ms: 350,
            change_threshold: 1.0,
            overlay_opacity: 100.0,
            overlay_bg: "auto".into(),
            overlay_text: "auto".into(),
            overlay_font: "fit".into(),
            overlay_min_font: 10.0,
            mcp_enabled: true,
            mcp_port: 1227,
            window_x: None,
            window_y: None,
            window_w: None,
            window_h: None,
            window_monitor: None,
        }
    }
}

pub fn config_dir() -> PathBuf {
    // 测试隔离：设置 SCREENTRANS_DATA_DIR 后配置、日志与导出都落到该目录
    if let Some(dir) = std::env::var_os("SCREENTRANS_DATA_DIR") {
        return PathBuf::from(dir);
    }
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir());
    base.join("ScreenTrans")
}

pub fn config_path() -> PathBuf {
    config_dir().join("config.json")
}

pub fn log_dir() -> PathBuf {
    config_dir().join("logs")
}

pub fn export_dir() -> PathBuf {
    config_dir().join("exports")
}

impl Config {
    pub fn load() -> (Self, Option<String>) {
        let path = config_path();
        match fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<Config>(&text) {
                Ok(mut cfg) => (cfg.normalize(), None),
                Err(e) => (
                    Config::default(),
                    Some(format!(
                        "配置文件损坏，已使用默认设置（{e}）。原文件保留在 {}",
                        path.display()
                    )),
                ),
            },
            Err(_) => (Config::default(), None),
        }
    }

    pub fn normalize(&mut self) -> Self {
        if !matches!(self.theme.as_str(), "system" | "light" | "dark") {
            self.theme = "system".into();
        }
        if !matches!(self.accent.as_str(), "blue" | "teal" | "indigo" | "amber") {
            self.accent = "blue".into();
        }
        if !matches!(self.font.as_str(), "kai" | "yahei") {
            self.font = "kai".into();
        }
        if !matches!(self.density.as_str(), "standard" | "compact") {
            self.density = "standard".into();
        }
        if !matches!(self.sidebar.as_str(), "full" | "compact") {
            self.sidebar = "full".into();
        }
        self.ui_scale = self.ui_scale.clamp(0.5, 1.75);
        if self.model != "zhiyi-0.5b" {
            self.model = "zhiyi-0.5b".into();
        }
        if !matches!(self.ctx_size, 1024 | 2048 | 4096) {
            self.ctx_size = 1024;
        }
        self.max_tokens = self.max_tokens.clamp(32, 256);
        if self.idle_unload_secs > 600 {
            self.idle_unload_secs = 600;
        }
        if !self.ocr_url.starts_with("http://") {
            self.ocr_url = "http://127.0.0.1:1225".into();
        }
        if self.ocr_url.ends_with('/') {
            self.ocr_url = self.ocr_url.trim_end_matches('/').to_string();
        }
        if !matches!(
            self.ocr_language.as_str(),
            "japan" | "chinese" | "chinese_cht" | "en" | "korean" | "cyrillic" | "v6_tiny"
        ) {
            self.ocr_language = "japan".into();
        }
        if !matches!(self.ocr_side_limit, 960 | 2880 | 4320 | 999999) {
            self.ocr_side_limit = 960;
        }
        self.poll_ms = self.poll_ms.clamp(150, 2000);
        self.stable_ms = self.stable_ms.min(1500);
        self.change_threshold = self.change_threshold.clamp(0.2, 10.0);
        self.overlay_opacity = self.overlay_opacity.clamp(50.0, 100.0);
        if !matches!(self.overlay_bg.as_str(), "auto" | "white" | "dark" | "black") {
            self.overlay_bg = "auto".into();
        }
        if !matches!(self.overlay_text.as_str(), "auto" | "black" | "white") {
            self.overlay_text = "auto".into();
        }
        if !matches!(self.overlay_font.as_str(), "fit" | "14" | "16" | "18") {
            self.overlay_font = "fit".into();
        }
        self.overlay_min_font = self.overlay_min_font.clamp(8.0, 24.0);
        if self.mcp_port < 1024 {
            self.mcp_port = 1227;
        }
        if let Some(w) = self.window_w {
            self.window_w = Some(w.clamp(200, 20000));
        }
        if let Some(h) = self.window_h {
            self.window_h = Some(h.clamp(150, 20000));
        }
        self.clone()
    }

    pub fn save(&self) -> Result<(), String> {
        let dir = config_dir();
        fs::create_dir_all(&dir).map_err(|e| format!("无法创建配置目录 {}：{e}", dir.display()))?;
        let path = config_path();
        let tmp = dir.join("config.json.tmp");
        let text = serde_json::to_string_pretty(self).map_err(|e| format!("配置序列化失败：{e}"))?;
        fs::write(&tmp, text).map_err(|e| format!("写入配置失败：{e}"))?;
        fs::rename(&tmp, &path).map_err(|e| format!("保存配置失败：{e}"))?;
        Ok(())
    }
}

impl Config {
    /// 严格校验（用于 update_config；不合法直接返回中文错误，不静默回退）。
    pub fn validate_strict(&self) -> Result<(), String> {
        let enums: [(&str, &str, &[&str]); 8] = [
            ("theme", &self.theme, &["system", "light", "dark"]),
            ("accent", &self.accent, &["blue", "teal", "indigo", "amber"]),
            ("font", &self.font, &["kai", "yahei"]),
            ("density", &self.density, &["standard", "compact"]),
            ("sidebar", &self.sidebar, &["full", "compact"]),
            ("overlay_bg", &self.overlay_bg, &["auto", "white", "dark", "black"]),
            ("overlay_text", &self.overlay_text, &["auto", "black", "white"]),
            ("overlay_font", &self.overlay_font, &["fit", "14", "16", "18"]),
        ];
        for (name, val, allowed) in enums {
            if !allowed.contains(&val) {
                return Err(format!("配置项 {name} 取值无效：{val}（允许：{}）", allowed.join(" / ")));
            }
        }
        if self.model != "zhiyi-0.5b" {
            return Err(format!("配置项 model 当前仅支持 zhiyi-0.5b，收到：{}", self.model));
        }
        if !(0.5..=1.75).contains(&self.ui_scale) {
            return Err("ui_scale 必须在 0.5–1.75 之间".into());
        }
        if !matches!(self.ctx_size, 1024 | 2048 | 4096) {
            return Err("ctx_size 必须为 1024 / 2048 / 4096".into());
        }
        if !(32..=256).contains(&self.max_tokens) {
            return Err("max_tokens 必须在 32–256 之间".into());
        }
        if self.idle_unload_secs > 600 {
            return Err("idle_unload_secs 必须在 0–600 之间".into());
        }
        if let (Some(w), Some(h)) = (self.window_w, self.window_h) {
            if !(200..=20000).contains(&w) || !(150..=20000).contains(&h) {
                return Err("window_w / window_h 超出允许范围（200–20000 / 150–20000）".into());
            }
        }
        if !self.ocr_url.starts_with("http://") {
            return Err("ocr_url 必须以 http:// 开头（本机 OCR 的本地 HTTP 服务）".into());
        }
        if !matches!(
            self.ocr_language.as_str(),
            "japan" | "chinese" | "chinese_cht" | "en" | "korean" | "cyrillic" | "v6_tiny"
        ) {
            return Err(format!("ocr_language 取值无效：{}", self.ocr_language));
        }
        if !matches!(self.ocr_side_limit, 960 | 2880 | 4320 | 999999) {
            return Err("ocr_side_limit 必须为 960 / 2880 / 4320 / 999999".into());
        }
        if !(150..=2000).contains(&self.poll_ms) {
            return Err("poll_ms 必须在 150–2000 之间".into());
        }
        if self.stable_ms > 1500 {
            return Err("stable_ms 必须在 0–1500 之间".into());
        }
        if !(0.2..=10.0).contains(&self.change_threshold) {
            return Err("change_threshold 必须在 0.2–10.0 之间".into());
        }
        if !(50.0..=100.0).contains(&self.overlay_opacity) {
            return Err("overlay_opacity 必须在 50–100 之间".into());
        }
        if !(8.0..=24.0).contains(&self.overlay_min_font) {
            return Err("overlay_min_font 必须在 8–24 之间".into());
        }
        if self.mcp_port < 1024 {
            return Err("mcp_port 必须在 1024–65535 之间".into());
        }
        Ok(())
    }
}

/// 校验并合并 update_config 的局部更新；返回新配置。
pub fn apply_patch(mut cfg: Config, patch: &serde_json::Value) -> Result<Config, String> {
    let obj = patch
        .as_object()
        .ok_or_else(|| "update_config 的 patch 必须是对象".to_string())?;
    let mut cur = serde_json::to_value(&cfg).map_err(|e| e.to_string())?;
    let cur_obj = cur
        .as_object_mut()
        .ok_or_else(|| "配置序列化失败".to_string())?;
    for (k, v) in obj {
        if !cur_obj.contains_key(k) {
            return Err(format!("未知配置项：{k}"));
        }
        if k == "mcp_port" {
            let port = v.as_u64().ok_or_else(|| "mcp_port 必须是整数".to_string())?;
            if !(1024..=65535).contains(&port) {
                return Err("mcp_port 必须在 1024–65535 之间".to_string());
            }
        }
        cur_obj.insert(k.clone(), v.clone());
    }
    cfg = serde_json::from_value(cur).map_err(|e| format!("配置值类型或取值无效：{e}"))?;
    cfg.validate_strict()?;
    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn defaults_are_valid_and_expected() {
        let c = Config::default();
        c.validate_strict().expect("default config must validate");
        assert_eq!(c.ui_scale, 1.0);
        assert_eq!(c.ctx_size, 1024);
        assert_eq!(c.idle_unload_secs, 60);
        assert_eq!(c.poll_ms, 250);
        assert_eq!(c.mcp_port, 1227);
        assert_eq!(c.ocr_url, "http://127.0.0.1:1225");
        assert!(c.window_x.is_none());
    }

    #[test]
    fn normalize_clamps_and_repairs() {
        let mut c = Config::default();
        c.ui_scale = 9.0;
        c.poll_ms = 10;
        c.stable_ms = 99999;
        c.change_threshold = -1.0;
        c.idle_unload_secs = 99999;
        c.ctx_size = 777;
        c.ocr_url = "ftp://bad".into();
        c.overlay_min_font = 99.0;
        c.mcp_port = 80;
        c.window_w = Some(99999);
        c.window_h = Some(99999);
        let n = c.normalize();
        assert_eq!(n.ui_scale, 1.75);
        assert_eq!(n.poll_ms, 150);
        assert_eq!(n.stable_ms, 1500);
        assert_eq!(n.change_threshold, 0.2);
        assert_eq!(n.idle_unload_secs, 600);
        assert_eq!(n.ctx_size, 1024);
        assert_eq!(n.ocr_url, "http://127.0.0.1:1225");
        assert_eq!(n.overlay_min_font, 24.0);
        assert_eq!(n.mcp_port, 1227);
        n.validate_strict().expect("normalized config still valid");
    }

    #[test]
    fn strict_validation_rejects_bad_values() {
        let mut c = Config::default();
        c.ui_scale = 2.0;
        assert!(c.validate_strict().unwrap_err().contains("ui_scale"));
        let mut c = Config::default();
        c.poll_ms = 5000;
        assert!(c.validate_strict().unwrap_err().contains("poll_ms"));
        let mut c = Config::default();
        c.idle_unload_secs = 601;
        assert!(c.validate_strict().unwrap_err().contains("idle_unload_secs"));
        let mut c = Config::default();
        c.ocr_url = "ftp://x".into();
        assert!(c.validate_strict().unwrap_err().contains("ocr_url"));
        let mut c = Config::default();
        c.mcp_port = 80;
        assert!(c.validate_strict().unwrap_err().contains("mcp_port"));
    }

    #[test]
    fn apply_patch_merges_known_fields_and_rejects_unknown() {
        let c = Config::default();
        let c2 = apply_patch(c.clone(), &json!({"poll_ms": 300, "overlay_opacity": 80.0})).unwrap();
        assert_eq!(c2.poll_ms, 300);
        assert_eq!(c2.overlay_opacity, 80.0);
        assert_eq!(c2.stable_ms, c.stable_ms);
        let err = apply_patch(c.clone(), &json!({"nope": 1})).unwrap_err();
        assert!(err.contains("未知配置项"));
        assert!(apply_patch(c.clone(), &json!({"mcp_port": "x"})).is_err());
        assert!(apply_patch(c.clone(), &json!({"poll_ms": 10})).is_err());
        assert!(apply_patch(c, &json!({"ui_scale": 3.0})).is_err());
    }

    #[test]
    fn round_trips_through_json_with_window_fields() {
        let mut c = Config::default();
        c.window_x = Some(120);
        c.window_y = Some(-60);
        c.window_w = Some(1000);
        c.window_h = Some(680);
        c.window_monitor = Some(r"\\.\DISPLAY1".into());
        let s = serde_json::to_string(&c).unwrap();
        let back: Config = serde_json::from_str(&s).unwrap();
        assert_eq!(c, back);
        assert_eq!(back.window_monitor.as_deref(), Some(r"\\.\DISPLAY1"));
    }
}
