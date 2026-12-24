use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ChannelConfig {
    pub enabled: bool,
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    pub src_lang: String,
    pub dst_lang: String,
    pub voice: String,
    pub muted: bool,
}

impl Default for ChannelConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            input_device: None,
            output_device: None,
            src_lang: "ru".into(),
            dst_lang: "en".into(),
            voice: String::new(),
            muted: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub api_keys: Vec<String>,
    pub engine: String,
    pub ui_lang: String,
    pub onboarded: bool,
    pub always_on_top: bool,
    pub opacity: f64,
    pub copilot_enabled: bool,
    pub copilot_auto: bool,
    pub auto_hint_lang: String,
    pub copilot_lang: String,
    pub exclude_from_capture: bool,
    pub capture_mode: String,
    pub screenshot_prompt: String,
    pub legend_name: String,
    pub legend_context: String,
    pub mic: ChannelConfig,
    pub sys: ChannelConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            api_keys: vec![String::new(), String::new()],
            engine: "gemini-4-live-translate".into(),
            ui_lang: "en".into(),
            onboarded: false,
            always_on_top: false,
            opacity: 0.88,
            copilot_enabled: true,
            copilot_auto: false,
            auto_hint_lang: "en".into(),
            copilot_lang: "en".into(),
            exclude_from_capture: false,
            capture_mode: "normal".into(),
            screenshot_prompt: "Analyze this screenshot and tell me the concrete actions or answer I should give right now. If there is code or a technical task, point out the exact bug/issue first, then provide the complete corrected code formatted with proper line breaks inside a fenced markdown code block (```lang ... ```).".into(),
            legend_name: String::new(),
            legend_context: String::new(),
            mic: ChannelConfig {
                src_lang: "ru".into(),
                dst_lang: "en".into(),
                voice: "Puck".into(),
                ..Default::default()
            },
            sys: ChannelConfig {
                src_lang: "en".into(),
                dst_lang: "ru".into(),
                voice: "Aoede".into(),
                ..Default::default()
            },
        }
    }
}

pub fn config_path() -> PathBuf {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));
    let candidate = exe_dir.join("voiceglass_config.json");
    if candidate.exists() {
        return candidate;
    }
    // Check if exe_dir is writable (true for portable USB/folder on Win/Linux/macOS)
    let probe = exe_dir.join(".vg_write_test");
    if fs::write(&probe, b"").is_ok() {
        let _ = fs::remove_file(&probe);
        return candidate;
    }
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        let dir = PathBuf::from(home).join(".config").join("VoiceGlass");
        let _ = fs::create_dir_all(&dir);
        return dir.join("voiceglass_config.json");
    }
    candidate
}

pub fn load_config() -> AppConfig {
    let path = config_path();
    if let Ok(raw) = fs::read_to_string(&path) {
        if let Ok(mut cfg) = serde_json::from_str::<AppConfig>(&raw) {
            if !cfg.onboarded && cfg.api_keys.iter().any(|k| !k.trim().is_empty()) {
                cfg.onboarded = true;
            }
            if cfg.capture_mode.trim().is_empty() || cfg.capture_mode == "normal" {
                if cfg.exclude_from_capture {
                    cfg.capture_mode = "hidden".into();
                } else {
                    cfg.capture_mode = "normal".into();
                }
            }
            cfg.exclude_from_capture = cfg.capture_mode != "normal";
            return cfg;
        }
    }
    #[cfg(all(target_os = "windows", debug_assertions))]
    {
        let fallback = PathBuf::from(r"c:\Users\Rickn\Downloads\tg-channel-admin-agent\VoiceGlass\voiceglass_config.json");
        if let Ok(raw) = fs::read_to_string(fallback) {
            if let Ok(mut cfg) = serde_json::from_str::<AppConfig>(&raw) {
                cfg.onboarded = true;
                return cfg;
            }
        }
    }
    AppConfig::default()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallMessage {
    pub sender: String, // "mic" | "sys"
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallRecord {
    pub id: String,
    pub started_at: String,
    pub title: String,
    pub messages: Vec<CallMessage>,
}

pub fn history_path() -> PathBuf {
    let cfg = config_path();
    cfg.parent()
        .map(|d| d.join("voiceglass_history.json"))
        .unwrap_or_else(|| PathBuf::from("voiceglass_history.json"))
}

pub fn load_history() -> Vec<CallRecord> {
    let path = history_path();
    if let Ok(raw) = fs::read_to_string(&path) {
        if let Ok(list) = serde_json::from_str::<Vec<CallRecord>>(&raw) {
            return list;
        }
    }
    Vec::new()
}

pub fn save_history(list: &[CallRecord]) {
    let path = history_path();
    if let Ok(json) = serde_json::to_string_pretty(list) {
        let _ = fs::write(path, json);
    }
}

pub fn save_config(cfg: &AppConfig) {
    let path = config_path();
    if let Ok(json) = serde_json::to_string_pretty(cfg) {
        let _ = fs::write(path, json);
    }
}
