use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::mpsc;
use tokio_tungstenite::{connect_async, tungstenite::Message};

use crate::audio::{list_audio_devices, now_ms, start_capture, start_playback, PlaybackHandle};
use crate::config::{load_history, save_history, AppConfig, CallMessage, CallRecord, ChannelConfig};

pub type EventEmitter = Arc<dyn Fn(&str, Value) + Send + Sync>;

#[derive(Clone, Default)]
pub struct WsStatus {
    pub mic: String,
    pub sys: String,
    pub standby: String,
    pub copilot: String,
}

pub enum CopilotMsg {
    Text(String),
    Image { prompt: String, jpeg_b64: String },
}

#[derive(Clone)]
pub struct AutoHintReq {
    pub turn_id: u64,
    pub source: String,
    pub full_turn: String,
    pub context: String,
}

pub struct EngineController {
    running: Arc<AtomicBool>,
    mic_muted: Arc<AtomicBool>,
    sys_muted: Arc<AtomicBool>,
    mic_translate_voice: Arc<AtomicBool>,
    sys_translate_voice: Arc<AtomicBool>,
    copilot_auto: Arc<AtomicBool>,
    mic_level: Arc<Mutex<f32>>,
    sys_level: Arc<Mutex<f32>>,
    ws_status: Arc<Mutex<WsStatus>>,
    transcript_log: Arc<Mutex<Vec<String>>>,
    call_messages: Arc<Mutex<Vec<CallMessage>>>,
    call_title: Arc<Mutex<String>>,
    continuing_call_id: Arc<Mutex<Option<String>>>,
    pending_seed: Arc<Mutex<Option<CallRecord>>>,
    spoken_lang: Arc<Mutex<String>>,
    auto_hint_lang: Arc<Mutex<String>>,
    legend_context: Arc<Mutex<String>>,
    copilot_tx: Arc<Mutex<Option<mpsc::UnboundedSender<CopilotMsg>>>>,
    auto_hint_tx: Arc<Mutex<Option<mpsc::UnboundedSender<AutoHintReq>>>>,
    auto_hint_busy: Arc<AtomicBool>,
    stop_tx: Arc<Mutex<Option<tokio::sync::watch::Sender<bool>>>>,
    emit: EventEmitter,
}

impl EngineController {
    pub fn new(emit: EventEmitter) -> Self {
        Self {
            running: Arc::new(AtomicBool::new(false)),
            mic_muted: Arc::new(AtomicBool::new(false)),
            sys_muted: Arc::new(AtomicBool::new(false)),
            mic_translate_voice: Arc::new(AtomicBool::new(false)),
            sys_translate_voice: Arc::new(AtomicBool::new(false)),
            copilot_auto: Arc::new(AtomicBool::new(false)),
            mic_level: Arc::new(Mutex::new(0.0)),
            sys_level: Arc::new(Mutex::new(0.0)),
            ws_status: Arc::new(Mutex::new(WsStatus {
                mic: "idle".into(),
                sys: "idle".into(),
                standby: "ready".into(),
                copilot: "idle".into(),
            })),
            transcript_log: Arc::new(Mutex::new(Vec::new())),
            call_messages: Arc::new(Mutex::new(Vec::new())),
            call_title: Arc::new(Mutex::new(String::new())),
            continuing_call_id: Arc::new(Mutex::new(None)),
            pending_seed: Arc::new(Mutex::new(None)),
            spoken_lang: Arc::new(Mutex::new("ru".into())),
            auto_hint_lang: Arc::new(Mutex::new("en".into())),
            legend_context: Arc::new(Mutex::new(String::new())),
            copilot_tx: Arc::new(Mutex::new(None)),
            auto_hint_tx: Arc::new(Mutex::new(None)),
            auto_hint_busy: Arc::new(AtomicBool::new(false)),
            stop_tx: Arc::new(Mutex::new(None)),
            emit,
        }
    }

    pub fn clear_mirror_snapshot(&self) -> (bool, bool, Vec<CallMessage>) {
        use std::sync::atomic::Ordering;
        (
            self.mic_translate_voice.load(Ordering::Relaxed),
            self.sys_translate_voice.load(Ordering::Relaxed),
            self.call_messages.lock().unwrap().clone(),
        )
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    pub fn set_muted(&self, channel: &str, muted: bool) {
        if channel == "mic" {
            self.mic_muted.store(muted, Ordering::Relaxed);
        } else {
            self.sys_muted.store(muted, Ordering::Relaxed);
        }
    }

    pub fn set_translate_voice(&self, channel: &str, enabled: bool) {
        if channel == "mic" {
            self.mic_translate_voice.store(enabled, Ordering::Relaxed);
        } else {
            self.sys_translate_voice.store(enabled, Ordering::Relaxed);
        }
    }

    pub fn set_copilot_auto(&self, enabled: bool) {
        self.copilot_auto.store(enabled, Ordering::Relaxed);
    }

    pub fn set_legend_context(&self, text: String) {
        *self.legend_context.lock().unwrap() = text;
    }

    pub fn set_seed_call(&self, rec: Option<CallRecord>) {
        *self.pending_seed.lock().unwrap() = rec;
    }

    pub fn set_auto_hint_lang(&self, lang: String) {
        *self.auto_hint_lang.lock().unwrap() = lang;
    }

    pub fn status_json(&self) -> Value {
        let ws = self.ws_status.lock().unwrap().clone();
        let ml = *self.mic_level.lock().unwrap();
        let sl = *self.sys_level.lock().unwrap();
        json!({
            "running": self.is_running(),
            "ws": {
                "mic": ws.mic,
                "sys": ws.sys,
                "standby": ws.standby,
                "copilot": ws.copilot,
            },
            "levels": { "mic": ml, "sys": sl }
        })
    }

    pub fn ask_copilot(&self, prompt: &str, fallback_ctx: &str) {
        let ctx = self.transcript_log.lock().unwrap().iter().rev().take(14).cloned().collect::<Vec<_>>();
        let mut ctx_str = ctx.into_iter().rev().collect::<Vec<_>>().join("\n");
        if ctx_str.trim().is_empty() && !fallback_ctx.trim().is_empty() {
            ctx_str = fallback_ctx.trim().to_string();
        }
        let sp_lang = self.spoken_lang.lock().unwrap().clone();
        let full_legend = self.legend_context.lock().unwrap().clone();
        let legend_query = format!("{} {}", prompt.trim(), ctx_str);
        let legend_snip = crate::legend::build_legend_snippet(&full_legend, &legend_query, 2400);
        let legend_block = if legend_snip.is_empty() {
            String::new()
        } else {
            format!("\n\n[User]'s Legend / Resume (stay strictly consistent with these facts; never invent unrelated roles):\n{legend_snip}\n")
        };
        let full = if prompt.trim().is_empty() {
            let ask_line = format!(
                "Reply language: {sp_lang}. Act as [User]'s strategic call coach. Do NOT repeat the basic answer [User] already gave. Instead, based on the whole conversation and [User]'s legend:{legend_block}\n\
                1) Point out any important nuance [User] hasn't mentioned yet (if any), and\n\
                2) Suggest how [User] should continue the conversation or a sharp follow-up question [User] can ask [OtherSpeaker] next (in {sp_lang})."
            );
            if ctx_str.is_empty() {
                ask_line
            } else {
                format!("Call transcript:\n{ctx_str}\n\n{ask_line}")
            }
        } else {
            let q = prompt.trim();
            if ctx_str.is_empty() {
                format!("User speech lang: {sp_lang}.{legend_block}\nQuestion from [User] to Copilot: {q}")
            } else {
                format!("User speech lang: {sp_lang}.{legend_block}\nCall transcript:\n{ctx_str}\n\nQuestion from [User] to Copilot: {q}")
            }
        };
        log_live(&format!("[COPILOT ASK] len={} ctx_len={}", full.len(), ctx_str.len()));
        if let Some(tx) = self.copilot_tx.lock().unwrap().as_ref() {
            let _ = tx.send(CopilotMsg::Text(full));
        }
    }

    pub fn ask_copilot_image(&self, prompt: &str, jpeg_b64: String) -> bool {
        let sp_lang = self.spoken_lang.lock().unwrap().clone();
        let full_prompt = format!(
            "{}\n\nRespond clearly in '{sp_lang}' (be concise and direct; for code bugs, state the bug first and then provide the fixed code).",
            prompt.trim()
        );
        if let Some(tx) = self.copilot_tx.lock().unwrap().as_ref() {
            return tx
                .send(CopilotMsg::Image {
                    prompt: full_prompt,
                    jpeg_b64,
                })
                .is_ok();
        }
        false
    }

    pub fn start(&self, cfg: AppConfig) -> Result<(), String> {
        self.stop();
        let keys: Vec<String> = cfg
            .api_keys
            .iter()
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty())
            .collect();
        if keys.is_empty() {
            return Err("Add at least one Gemini API key in Settings.".into());
        }

        self.running.store(true, Ordering::Relaxed);
        self.mic_muted.store(cfg.mic.muted, Ordering::Relaxed);
        self.sys_muted.store(cfg.sys.muted, Ordering::Relaxed);
        self.mic_translate_voice.store(false, Ordering::Relaxed);
        self.sys_translate_voice.store(false, Ordering::Relaxed);
        self.copilot_auto.store(false, Ordering::Relaxed);
        self.auto_hint_busy.store(false, Ordering::Relaxed);
        self.transcript_log.lock().unwrap().clear();
        self.call_messages.lock().unwrap().clear();
        *self.continuing_call_id.lock().unwrap() = None;
        if let Some(seed) = self.pending_seed.lock().unwrap().take() {
            *self.continuing_call_id.lock().unwrap() = Some(seed.id.clone());
            {
                let mut cm = self.call_messages.lock().unwrap();
                *cm = seed.messages.clone();
            }
            {
                let mut tl = self.transcript_log.lock().unwrap();
                for m in &seed.messages {
                    let who = if m.sender == "mic" { "[User]: " } else { "[OtherSpeaker]: " };
                    tl.push(format!("{who}{}", m.text.trim()));
                }
            }
        }
        *self.call_title.lock().unwrap() = format!(
            "{} ↔ {}",
            cfg.mic.src_lang.to_uppercase(),
            cfg.mic.dst_lang.to_uppercase()
        );
        *self.spoken_lang.lock().unwrap() = cfg.ui_lang.clone();
        *self.legend_context.lock().unwrap() = cfg.legend_context.clone();

        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        *self.stop_tx.lock().unwrap() = Some(stop_tx);
        let sys_duck_until_ms = Arc::new(AtomicU64::new(0));

        let (cp_tx, cp_rx) = mpsc::unbounded_channel::<CopilotMsg>();
        *self.copilot_tx.lock().unwrap() = Some(cp_tx);
        let (ah_tx, ah_rx) = mpsc::unbounded_channel::<AutoHintReq>();
        *self.auto_hint_tx.lock().unwrap() = Some(ah_tx);
        SYS_TURN_ID.store(0, Ordering::Relaxed);
        *pending_hint().lock().unwrap() = None;

        {
            let mut ws = self.ws_status.lock().unwrap();
            ws.standby = if keys.len() > 1 { "armed".into() } else { "single-key".into() };
        }
        (self.emit)("status", self.status_json());

        let running = self.running.clone();
        let mic_muted = self.mic_muted.clone();
        let sys_muted = self.sys_muted.clone();
        let mic_tr_voice = self.mic_translate_voice.clone();
        let sys_tr_voice = self.sys_translate_voice.clone();
        let copilot_auto_flag = self.copilot_auto.clone();
        let mic_level = self.mic_level.clone();
        let sys_level = self.sys_level.clone();
        let ws_status = self.ws_status.clone();
        let transcript_log = self.transcript_log.clone();
        let call_messages = self.call_messages.clone();
        let emit = self.emit.clone();
        let ah_tx_auto = self.auto_hint_tx.clone();
        let ah_busy_flag = self.auto_hint_busy.clone();
        let legend_ctx_arc = self.legend_context.clone();
        let ah_lang_arc = self.auto_hint_lang.clone();

        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let inv = list_audio_devices();
                let mut handles = Vec::new();

                for (idx, (ch_name, ch_cfg, is_loop, muted_flag, tr_voice_flag, lvl_arc)) in [
                    ("mic", cfg.mic.clone(), false, mic_muted, mic_tr_voice, mic_level),
                    ("sys", cfg.sys.clone(), true, sys_muted, sys_tr_voice, sys_level),
                ]
                .into_iter()
                .enumerate()
                {
                    if !ch_cfg.enabled {
                        continue;
                    }
                    let in_dev = ch_cfg.input_device.clone().or_else(|| {
                        if ch_name == "mic" { inv.default_mic.clone() } else { inv.default_loopback.clone() }
                    });
                    let out_dev = ch_cfg.output_device.clone().or_else(|| {
                        if ch_name == "mic" { inv.default_mic_out.clone() } else { inv.default_out.clone() }
                    });

                    let keys_c = keys.clone();
                    let eng_model = cfg.engine.clone();
                    let running_c = running.clone();
                    let ws_c = ws_status.clone();
                    let emit_c = emit.clone();
                    let log_c = transcript_log.clone();
                    let call_msgs_c = call_messages.clone();
                    let stop_rx_c = stop_rx.clone();
                    let cp_auto = copilot_auto_flag.clone();
                    let ah_tx_c = ah_tx_auto.clone();
                    let ah_busy_c = ah_busy_flag.clone();
                    let duck_c = sys_duck_until_ms.clone();

                    handles.push(tokio::spawn(async move {
                        run_channel(
                            ch_name,
                            ch_cfg,
                            eng_model,
                            in_dev,
                            out_dev,
                            is_loop,
                            muted_flag,
                            tr_voice_flag,
                            duck_c,
                            lvl_arc,
                            keys_c,
                            idx,
                            running_c,
                            ws_c,
                            emit_c,
                            log_c,
                            call_msgs_c,
                            cp_auto,
                            ah_tx_c,
                            ah_busy_c,
                            stop_rx_c,
                        )
                        .await;
                    }));
                }

                if cfg.copilot_enabled {
                    let keys_c = keys.clone();
                    let lang = cfg.ui_lang.clone();
                    let sp_lang = cfg.ui_lang.clone();
                    let running_c = running.clone();
                    let ws_c = ws_status.clone();
                    let emit_c = emit.clone();
                    let stop_rx_c = stop_rx.clone();
                    handles.push(tokio::spawn(async move {
                        run_copilot(keys_c, lang, sp_lang, cp_rx, running_c, ws_c, emit_c, stop_rx_c).await;
                    }));

                    // Dedicated 4th WebSocket for non-blocking inline auto-hints under speaker messages
                    let keys_ah = keys.clone();
                    let legend_ah = legend_ctx_arc;
                    let running_ah = running.clone();
                    let emit_ah = emit.clone();
                    let ah_busy_w = ah_busy_flag.clone();
                    let stop_rx_ah = stop_rx.clone();
                    handles.push(tokio::spawn(async move {
                        run_auto_hint(keys_ah, ah_lang_arc, legend_ah, ah_rx, ah_busy_w, running_ah, emit_ah, stop_rx_ah).await;
                    }));
                }

                for h in handles {
                    let _ = h.await;
                }
            });
        });

        Ok(())
    }

    pub fn stop(&self) {
        let was_running = self.running.swap(false, Ordering::Relaxed);
        if let Some(tx) = self.stop_tx.lock().unwrap().take() {
            let _ = tx.send(true);
        }
        *self.copilot_tx.lock().unwrap() = None;
        *self.auto_hint_tx.lock().unwrap() = None;

        if was_running {
            let msgs = self.call_messages.lock().unwrap().clone();
            if !msgs.is_empty() {
                let mut hist = load_history();
                let ts = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let title = self.call_title.lock().unwrap().clone();
                let preview = msgs.first().map(|m| m.text.chars().take(48).collect::<String>()).unwrap_or_default();
                let cont_id = self.continuing_call_id.lock().unwrap().take();
                if let Some(pos) = cont_id.as_deref().and_then(|cid| hist.iter().position(|h| h.id == cid)) {
                    let mut rec = hist.remove(pos);
                    rec.messages = msgs;
                    hist.insert(0, rec);
                } else {
                    hist.insert(
                        0,
                        CallRecord {
                            id: format!("call_{ts}"),
                            started_at: format!("{ts}"),
                            title: if preview.is_empty() { title } else { format!("{title} · {preview}") },
                            messages: msgs,
                        },
                    );
                }
                if hist.len() > 40 {
                    hist.truncate(40);
                }
                save_history(&hist);
                (self.emit)("history_updated", json!({ "history": hist }));
            }
        }

        {
            let mut ws = self.ws_status.lock().unwrap();
            ws.mic = "idle".into();
            ws.sys = "idle".into();
            ws.copilot = "idle".into();
        }
        *self.mic_level.lock().unwrap() = 0.0;
        *self.sys_level.lock().unwrap() = 0.0;
        (self.emit)("status", self.status_json());
    }
}

fn build_setup_msg(engine_model: &str, _ch_name: &str, ch: &ChannelConfig) -> Value {
    let mut gen_cfg = json!({
        "responseModalities": ["AUDIO"]
    });
    if !ch.voice.trim().is_empty() {
        gen_cfg["speechConfig"] = json!({
            "voiceConfig": { "prebuiltVoiceConfig": { "voiceName": ch.voice.trim() } }
        });
    }

    let realtime_cfg = json!({
        "automaticActivityDetection": {
            "disabled": false,
            "startOfSpeechSensitivity": "START_SENSITIVITY_HIGH",
            "endOfSpeechSensitivity": "END_SENSITIVITY_HIGH",
            "prefixPaddingMs": 20,
            "silenceDurationMs": 80
        }
    });

    if engine_model == "gemini-4-live-translate" {
        gen_cfg["translationConfig"] = json!({
            "targetLanguageCode": ch.dst_lang,
            "echoTargetLanguage": true
        });
        json!({
            "setup": {
                "model": "models/gemini-4-live-translate",
                "generationConfig": gen_cfg,
                "realtimeInputConfig": realtime_cfg,
                "inputAudioTranscription": {},
                "outputAudioTranscription": {},
                "systemInstruction": {
                    "parts": [{
                        "text": format!(
                            "Strict simultaneous interpreter from {} to {}. Translate immediately as speech arrives, preserving exact meaning. Stay silent on noise.",
                            ch.src_lang, ch.dst_lang
                        )
                    }]
                }
            }
        })
    } else {
        gen_cfg["thinkingConfig"] = json!({ "thinkingLevel": "MINIMAL" });
        json!({
            "setup": {
                "model": "models/gemini-4-live",
                "generationConfig": gen_cfg,
                "realtimeInputConfig": realtime_cfg,
                "inputAudioTranscription": {},
                "outputAudioTranscription": {},
                "systemInstruction": {
                    "parts": [{
                        "text": format!(
                            "You are a simultaneous voice interpreter. Translate everything spoken (even single words) from {} into {} immediately and naturally. Speak ONLY the translation in {}. Never answer questions or add commentary.",
                            ch.src_lang, ch.dst_lang, ch.dst_lang
                        )
                    }]
                }
            }
        })
    }
}

fn update_ws(ws_arc: &Arc<Mutex<WsStatus>>, ch: &str, val: String, emit: &EventEmitter, running: &Arc<AtomicBool>, ml: &Arc<Mutex<f32>>, sl: &Arc<Mutex<f32>>) {
    {
        let mut ws = ws_arc.lock().unwrap();
        match ch {
            "mic" => ws.mic = val,
            "sys" => ws.sys = val,
            "copilot" => ws.copilot = val,
            _ => {}
        }
    }
    let ws = ws_arc.lock().unwrap().clone();
    emit("status", json!({
        "running": running.load(Ordering::Relaxed),
        "ws": { "mic": ws.mic, "sys": ws.sys, "standby": ws.standby, "copilot": ws.copilot },
        "levels": { "mic": *ml.lock().unwrap(), "sys": *sl.lock().unwrap() }
    }));
}

fn log_live(msg: &str) {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("voiceglass_live.log")) {
                let _ = writeln!(f, "{msg}");
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_channel(
    ch_name: &'static str,
    ch_cfg: ChannelConfig,
    engine_model: String,
    in_dev: Option<String>,
    out_dev: Option<String>,
    is_loopback: bool,
    muted: Arc<AtomicBool>,
    translate_voice: Arc<AtomicBool>,
    sys_duck_until_ms: Arc<AtomicU64>,
    level: Arc<Mutex<f32>>,
    keys: Vec<String>,
    start_key_idx: usize,
    running: Arc<AtomicBool>,
    ws_status: Arc<Mutex<WsStatus>>,
    emit: EventEmitter,
    transcript_log: Arc<Mutex<Vec<String>>>,
    call_messages: Arc<Mutex<Vec<CallMessage>>>,
    copilot_auto: Arc<AtomicBool>,
    auto_hint_tx: Arc<Mutex<Option<mpsc::UnboundedSender<AutoHintReq>>>>,
    auto_hint_busy: Arc<AtomicBool>,
    mut stop_rx: tokio::sync::watch::Receiver<bool>,
) {
    let pb: Arc<PlaybackHandle> = match start_playback(out_dev.as_deref()) {
        Ok(p) => {
            log_live(&format!("[{ch_name}] playback started: {out_dev:?}"));
            Arc::new(p)
        }
        Err(e) => {
            log_live(&format!("[{ch_name}] playback ERR: {e}"));
            emit("error", json!({ "message": format!("Audio output ({ch_name}): {e}") }));
            return;
        }
    };
    let (audio_tx, audio_rx) = mpsc::channel::<Vec<u8>>(12);
    let audio_rx_shared = Arc::new(tokio::sync::Mutex::new(audio_rx));
    let _cap = match start_capture(
        in_dev.as_deref(),
        is_loopback,
        muted,
        sys_duck_until_ms.clone(),
        level.clone(),
        audio_tx,
        Some((pb.clone(), translate_voice.clone())),
    ) {
        Ok(c) => {
            log_live(&format!("[{ch_name}] capture started: {in_dev:?} loopback={is_loopback}"));
            c
        }
        Err(e) => {
            log_live(&format!("[{ch_name}] capture ERR: {e}"));
            emit("error", json!({ "message": format!("Audio input ({ch_name}): {e}") }));
            return;
        }
    };

    let dummy_lvl = Arc::new(Mutex::new(0.0f32));
    let mut key_idx = start_key_idx;

    while running.load(Ordering::Relaxed) && !*stop_rx.borrow() {
        let key = &keys[key_idx % keys.len()];
        update_ws(&ws_status, ch_name, "connecting".into(), &emit, &running, &level, &dummy_lvl);

        let url = format!(
            "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent?key={key}"
        );

        let ws_res = tokio::select! {
            r = connect_async(&url) => r,
            _ = stop_rx.changed() => break,
        };

        let (ws_stream, _) = match ws_res {
            Ok(s) => s,
            Err(e) => {
                emit("error", json!({ "message": format!("WS {ch_name}: {e}") }));
                key_idx += 1;
                tokio::time::sleep(std::time::Duration::from_millis(900)).await;
                continue;
            }
        };

        let (mut write, mut read) = ws_stream.split();
        let setup = build_setup_msg(&engine_model, ch_name, &ch_cfg);
        if write.send(Message::Text(setup.to_string().into())).await.is_err() {
            key_idx += 1;
            continue;
        }

        // Wait for setupComplete (Gemini Live sends JSON as Binary or Text WS frames)
        match read.next().await {
            Some(Ok(Message::Text(txt))) => {
                if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                    if let Some(err) = v.get("error") {
                        emit("error", json!({ "message": format!("WS {ch_name} setup error: {err}") }));
                        key_idx += 1;
                        tokio::time::sleep(std::time::Duration::from_millis(900)).await;
                        continue;
                    }
                }
            }
            Some(Ok(Message::Binary(bin))) => {
                if let Ok(v) = serde_json::from_slice::<Value>(&bin) {
                    if let Some(err) = v.get("error") {
                        emit("error", json!({ "message": format!("WS {ch_name} setup error: {err}") }));
                        key_idx += 1;
                        tokio::time::sleep(std::time::Duration::from_millis(900)).await;
                        continue;
                    }
                }
            }
            Some(Ok(Message::Close(cf))) => {
                emit("error", json!({ "message": format!("WS {ch_name} closed on setup: {cf:?}") }));
                key_idx += 1;
                tokio::time::sleep(std::time::Duration::from_millis(900)).await;
                continue;
            }
            Some(Err(e)) => {
                emit("error", json!({ "message": format!("WS {ch_name} read err: {e}") }));
                key_idx += 1;
                tokio::time::sleep(std::time::Duration::from_millis(900)).await;
                continue;
            }
            None => {
                key_idx += 1;
                continue;
            }
            _ => {}
        }
        update_ws(
            &ws_status,
            ch_name,
            format!("live (key {})", (key_idx % keys.len()) + 1),
            &emit,
            &running,
            &level,
            &dummy_lvl,
        );

        let mut go_away = false;
        let recv_audio_bytes_arc = Arc::new(AtomicU64::new(0));
        let last_voice_ms = Arc::new(AtomicU64::new(0));
        let mut last_hint_turn_id: u64 = 0;
        let mut last_mic_hint_len: usize = 0;
        let mut hint_deadline: Option<tokio::time::Instant> = None;
        let mut first_audio_logged = false;

        // Dedicated independent WS writer task so sending audio never blocks receiving translated audio
        let (ws_stop_tx, mut ws_stop_rx) = tokio::sync::watch::channel(false);
        let rx_w = audio_rx_shared.clone();
        let pb_w = pb.clone();
        let tr_w = translate_voice.clone();
        let lvm_w = last_voice_ms.clone();
        let rab_w = recv_audio_bytes_arc.clone();
        let mut stop_w = stop_rx.clone();
        let writer_handle = tokio::spawn(async move {
            let mut rx = rx_w.lock().await;
            let mut sent_chunks: u64 = 0;
            let mut prev_tr_voice = tr_w.load(Ordering::Relaxed);
            loop {
                tokio::select! {
                    _ = stop_w.changed() => break,
                    _ = ws_stop_rx.changed() => break,
                    Some(pcm) = rx.recv() => {
                        sent_chunks += 1;
                        if sent_chunks == 1 || sent_chunks % 50 == 0 {
                            let rab = rab_w.load(Ordering::Relaxed);
                            log_live(&format!("[{ch_name}] sent_chunks={sent_chunks} recv_audio_bytes={rab}"));
                        }
                        let cur_tr_voice = tr_w.load(Ordering::Relaxed);
                        if cur_tr_voice != prev_tr_voice {
                            pb_w.clear();
                            prev_tr_voice = cur_tr_voice;
                        }
                        // Mark timestamp when non-silence speech frame is sent
                        let has_energy = pcm.chunks_exact(2).step_by(4).any(|c| i16::from_le_bytes([c[0], c[1]]).abs() > 180);
                        if has_energy {
                            lvm_w.store(now_ms(), Ordering::Relaxed);
                        }
                        let b64 = B64.encode(&pcm);
                        let msg = format!(
                            r#"{{"realtimeInput":{{"audio":{{"mimeType":"audio/pcm;rate=16000","data":"{b64}"}}}}}}"#
                        );
                        if write.send(Message::Text(msg.into())).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });

        loop {
            tokio::select! {
                _ = stop_rx.changed() => {
                    let _ = ws_stop_tx.send(true);
                    let _ = writer_handle.await;
                    return;
                }
                _ = async {
                    match hint_deadline {
                        Some(dl) => tokio::time::sleep_until(dl).await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    hint_deadline = None;
                    if copilot_auto.load(Ordering::Relaxed) {
                        if ch_name == "sys" {
                            if let Some((turn_id, full_turn)) = current_sys_turn(&transcript_log) {
                                let ft = full_turn.trim();
                                let ready = (ft.contains('?') && ft.len() >= 28) || ((ft.ends_with('.') || ft.ends_with('!')) && ft.len() >= 45) || ft.len() >= 70;
                                if turn_id != last_hint_turn_id && ready {
                                    last_hint_turn_id = turn_id;
                                    dispatch_auto_hint("sys", turn_id, full_turn, &transcript_log, &auto_hint_tx, &auto_hint_busy);
                                }
                            }
                        } else if ch_name == "mic" {
                            if let Some((turn_id, full_turn)) = current_mic_turn(&transcript_log) {
                                let ft = full_turn.trim();
                                let cur_len = ft.chars().count();
                                if turn_id != last_hint_turn_id {
                                    last_mic_hint_len = 0;
                                }
                                let delta = cur_len.saturating_sub(last_mic_hint_len);
                                let min_delta = if last_mic_hint_len == 0 { 20 } else { 65 };
                                if delta >= min_delta {
                                    let tail: String = ft.chars().skip(last_mic_hint_len).collect();
                                    last_hint_turn_id = turn_id;
                                    last_mic_hint_len = cur_len;
                                    let total_chars = ft.chars().count();
                                    let recent_ft: String = if total_chars > 260 {
                                        ft.chars().skip(total_chars - 260).collect()
                                    } else {
                                        ft.to_string()
                                    };
                                    let combined_turn = if !tail.trim().is_empty() && last_mic_hint_len > delta {
                                        format!("{recent_ft}\n[Latest just spoken]: {}", tail.trim())
                                    } else {
                                        recent_ft
                                    };
                                    dispatch_auto_hint("mic", turn_id, combined_turn, &transcript_log, &auto_hint_tx, &auto_hint_busy);
                                }
                            }
                        }
                    }
                }
                incoming = read.next() => {
                    let parsed: Option<Value> = match incoming {
                        Some(Ok(Message::Text(txt))) => serde_json::from_str::<Value>(&txt).ok(),
                        Some(Ok(Message::Binary(bin))) => serde_json::from_slice::<Value>(&bin).ok(),
                        Some(Ok(Message::Close(cf))) => {
                            let reason = format!("{cf:?}");
                            log_live(&format!("[{ch_name}] WS closed: {reason}"));
                            if !reason.contains("inactivity") {
                                emit("error", json!({ "message": format!("WS {ch_name} closed: {reason}") }));
                            }
                            break;
                        }
                        Some(Err(e)) => {
                            log_live(&format!("[{ch_name}] WS err: {e}"));
                            emit("error", json!({ "message": format!("WS {ch_name} err: {e}") }));
                            break;
                        }
                        None => break,
                        _ => None,
                    };
                    if let Some(v) = parsed {
                        if v.get("goAway").is_some() {
                            go_away = true;
                            break;
                        }
                        if let Some(err) = v.get("error") {
                            emit("error", json!({ "message": format!("WS {ch_name} error: {err}") }));
                            break;
                        }
                        if let Some(sc) = v.get("serverContent") {
                            let tr_on = translate_voice.load(Ordering::Relaxed);
                            if let Some(t) = sc.pointer("/inputTranscription/text").and_then(|x| x.as_str()) {
                                log_live(&format!("[TRACE {ch_name}] t={} in_tr={t:?}", now_ms() % 100_000));
                                if !tr_on {
                                    let (turn_id, full_turn) = push_log(&transcript_log, ch_name, "OUT", t);
                                    emit("transcript", json!({ "channel": ch_name, "kind": "in", "text": t, "turn_id": turn_id }));
                                    if copilot_auto.load(Ordering::Relaxed) {
                                        let ft = full_turn.trim();
                                        if ch_name == "sys" {
                                            let ready = (ft.contains('?') && ft.len() >= 28) || ((ft.ends_with('.') || ft.ends_with('!')) && ft.len() >= 45) || ft.len() >= 70;
                                            if turn_id != last_hint_turn_id && ready {
                                                hint_deadline = Some(tokio::time::Instant::now() + std::time::Duration::from_millis(1600));
                                            }
                                        } else {
                                            let base_len = if turn_id != last_hint_turn_id { 0 } else { last_mic_hint_len };
                                            let (min_d, wait_ms) = if base_len == 0 { (20, 150) } else { (65, 650) };
                                            if ft.chars().count().saturating_sub(base_len) >= min_d && hint_deadline.is_none() {
                                                hint_deadline = Some(tokio::time::Instant::now() + std::time::Duration::from_millis(wait_ms));
                                            }
                                        }
                                    }
                                    let mut cm = call_messages.lock().unwrap();
                                    if let Some(last) = cm.last_mut() {
                                        if last.sender == ch_name {
                                            last.text.push_str(t);
                                        } else {
                                            cm.push(CallMessage { sender: ch_name.into(), text: t.into() });
                                        }
                                    } else {
                                        cm.push(CallMessage { sender: ch_name.into(), text: t.into() });
                                    }
                                } else {
                                    emit("transcript", json!({ "channel": ch_name, "kind": "in", "text": t }));
                                }
                            }
                            if let Some(t) = sc.pointer("/outputTranscription/text").and_then(|x| x.as_str()) {
                                log_live(&format!("[TRACE {ch_name}] t={} out_tr={t:?}", now_ms() % 100_000));
                                if tr_on {
                                    let (turn_id, full_turn) = push_log(&transcript_log, ch_name, "OUT", t);
                                    emit("transcript", json!({ "channel": ch_name, "kind": "out", "text": t, "turn_id": turn_id }));
                                    if copilot_auto.load(Ordering::Relaxed) {
                                        let ft = full_turn.trim();
                                        if ch_name == "sys" {
                                            let ready = (ft.contains('?') && ft.len() >= 28) || ((ft.ends_with('.') || ft.ends_with('!')) && ft.len() >= 45) || ft.len() >= 70;
                                            if turn_id != last_hint_turn_id && ready {
                                                hint_deadline = Some(tokio::time::Instant::now() + std::time::Duration::from_millis(1600));
                                            }
                                        } else {
                                            let base_len = if turn_id != last_hint_turn_id { 0 } else { last_mic_hint_len };
                                            let (min_d, wait_ms) = if base_len == 0 { (20, 150) } else { (65, 650) };
                                            if ft.chars().count().saturating_sub(base_len) >= min_d && hint_deadline.is_none() {
                                                hint_deadline = Some(tokio::time::Instant::now() + std::time::Duration::from_millis(wait_ms));
                                            }
                                        }
                                    }
                                    let mut cm = call_messages.lock().unwrap();
                                    if let Some(last) = cm.last_mut() {
                                        if last.sender == ch_name {
                                            last.text.push_str(t);
                                        } else {
                                            cm.push(CallMessage { sender: ch_name.into(), text: t.into() });
                                        }
                                    } else {
                                        cm.push(CallMessage { sender: ch_name.into(), text: t.into() });
                                    }
                                } else {
                                    emit("transcript", json!({ "channel": ch_name, "kind": "out", "text": t }));
                                }
                            }
                            if sc.get("turnComplete").and_then(|x| x.as_bool()).unwrap_or(false) && copilot_auto.load(Ordering::Relaxed) {
                                if ch_name == "sys" {
                                    if let Some((turn_id, full_turn)) = current_sys_turn(&transcript_log) {
                                        let ft = full_turn.trim();
                                        let ready = (ft.contains('?') && ft.len() >= 28) || ((ft.ends_with('.') || ft.ends_with('!')) && ft.len() >= 45) || ft.len() >= 70;
                                        if turn_id != last_hint_turn_id && ready {
                                            hint_deadline = Some(tokio::time::Instant::now() + std::time::Duration::from_millis(350));
                                        }
                                    }
                                } else if ch_name == "mic" {
                                    if let Some((turn_id, full_turn)) = current_mic_turn(&transcript_log) {
                                        let base_len = if turn_id != last_hint_turn_id { 0 } else { last_mic_hint_len };
                                        let (min_d, wait_ms) = if base_len == 0 { (20, 80) } else { (65, 200) };
                                        if full_turn.trim().chars().count().saturating_sub(base_len) >= min_d {
                                            hint_deadline = Some(tokio::time::Instant::now() + std::time::Duration::from_millis(wait_ms));
                                        }
                                    }
                                }
                            }
                            if let Some(parts) = sc.pointer("/modelTurn/parts").and_then(|x| x.as_array()) {
                                for p in parts {
                                    if let Some(b64) = p.pointer("/inlineData/data").and_then(|x| x.as_str()) {
                                        if let Ok(pcm) = B64.decode(b64) {
                                            recv_audio_bytes_arc.fetch_add(pcm.len() as u64, Ordering::Relaxed);
                                            let has_voice = pcm.chunks_exact(2).step_by(4).any(|c| i16::from_le_bytes([c[0], c[1]]).abs() > 25);
                                            if has_voice && !first_audio_logged {
                                                first_audio_logged = true;
                                                log_live(&format!("[TRACE {ch_name}] t={} first_voice_audio len={} q_ms={}", now_ms() % 100_000, pcm.len(), pb.queue_ms()));
                                            }
                                            if translate_voice.load(Ordering::Relaxed) {
                                                if ch_name == "mic" {
                                                    // Suppress remote speaker echo for 1.3s while our translation plays
                                                    sys_duck_until_ms.store(now_ms() + 1300, Ordering::Relaxed);
                                                }
                                                pb.push_24k_pcm(&pcm);
                                            }
                                        }
                                    }
                                }
                            }
                            if sc.get("turnComplete").and_then(|x| x.as_bool()).unwrap_or(false) {
                                first_audio_logged = false;
                            }
                        }
                    }
                }
            }
        }

        let _ = ws_stop_tx.send(true);
        let _ = writer_handle.await;

        key_idx += 1;
        update_ws(
            &ws_status,
            ch_name,
            if go_away { "handoff" } else { "reconnecting" }.into(),
            &emit,
            &running,
            &level,
            &dummy_lvl,
        );
        tokio::time::sleep(std::time::Duration::from_millis(if go_away { 120 } else { 700 })).await;
    }
}

static SYS_TURN_ID: AtomicU64 = AtomicU64::new(0);
static MIC_TURN_ID: AtomicU64 = AtomicU64::new(0);
static PENDING_AUTO_HINT: OnceLock<Mutex<Option<AutoHintReq>>> = OnceLock::new();
static LAST_MIC_HINTS: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
static MIC_HINT_EPOCH: AtomicU64 = AtomicU64::new(0);
static MIC_CANCEL_NOTIFY: OnceLock<tokio::sync::Notify> = OnceLock::new();

fn pending_hint() -> &'static Mutex<Option<AutoHintReq>> {
    PENDING_AUTO_HINT.get_or_init(|| Mutex::new(None))
}

fn last_mic_hints() -> &'static Mutex<Vec<String>> {
    LAST_MIC_HINTS.get_or_init(|| Mutex::new(Vec::new()))
}

fn cancel_stale_mic_hint() {
    MIC_HINT_EPOCH.fetch_add(1, Ordering::Relaxed);
    MIC_CANCEL_NOTIFY.get_or_init(tokio::sync::Notify::new).notify_waiters();
}

fn push_log(
    log: &Arc<Mutex<Vec<String>>>,
    ch: &str,
    kind: &str,
    text: &str,
) -> (u64, String) {
    let clean = text.trim();
    if kind != "out" && kind != "OUT" {
        let tid = if ch == "mic" { MIC_TURN_ID.load(Ordering::Relaxed) } else { SYS_TURN_ID.load(Ordering::Relaxed) };
        return (tid, String::new());
    }
    let who = if ch == "mic" { "[User]: " } else { "[OtherSpeaker]: " };
    let mut guard = log.lock().unwrap();
    let mut turn_text = String::new();
    if !clean.is_empty() {
        if let Some(last) = guard.last_mut() {
            if last.starts_with(who) {
                last.push(' ');
                last.push_str(clean);
                turn_text = last.strip_prefix(who).unwrap_or("").to_string();
            } else {
                if ch == "sys" {
                    SYS_TURN_ID.fetch_add(1, Ordering::Relaxed);
                } else {
                    MIC_TURN_ID.fetch_add(1, Ordering::Relaxed);
                }
                let entry = format!("{who}{clean}");
                turn_text = clean.to_string();
                guard.push(entry);
            }
        } else {
            if ch == "sys" {
                SYS_TURN_ID.fetch_add(1, Ordering::Relaxed);
            } else {
                MIC_TURN_ID.fetch_add(1, Ordering::Relaxed);
            }
            let entry = format!("{who}{clean}");
            turn_text = clean.to_string();
            guard.push(entry);
        }
    }
    let tid = if ch == "mic" { MIC_TURN_ID.load(Ordering::Relaxed) } else { SYS_TURN_ID.load(Ordering::Relaxed) };
    (tid, turn_text)
}

fn current_sys_turn(log: &Arc<Mutex<Vec<String>>>) -> Option<(u64, String)> {
    let guard = log.lock().unwrap();
    let last = guard.last()?;
    let text = last.strip_prefix("[OtherSpeaker]: ")?.trim().to_string();
    if text.is_empty() {
        return None;
    }
    Some((SYS_TURN_ID.load(Ordering::Relaxed), text))
}

fn current_mic_turn(log: &Arc<Mutex<Vec<String>>>) -> Option<(u64, String)> {
    let guard = log.lock().unwrap();
    let last = guard.last()?;
    let text = last.strip_prefix("[User]: ")?.trim().to_string();
    if text.is_empty() {
        return None;
    }
    Some((MIC_TURN_ID.load(Ordering::Relaxed), text))
}

fn tokenize_for_vec(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
        .filter_map(|raw| {
            let low = raw.to_lowercase();
            let char_len = low.chars().count();
            if char_len < 3 {
                return None;
            }
            let stem_len = if char_len > 6 { char_len - 2 } else { char_len };
            Some(low.chars().take(stem_len).collect())
        })
        .collect()
}

fn retrieve_call_context(log_slice: &[String], query: &str, recent_n: usize, top_k: usize) -> String {
    use std::collections::HashMap;
    if log_slice.is_empty() {
        return String::new();
    }
    let total = log_slice.len();
    let split_idx = total.saturating_sub(recent_n);
    let recent = &log_slice[split_idx..];
    if split_idx == 0 || top_k == 0 {
        return recent.join("\n");
    }

    let older = &log_slice[..split_idx];
    let n_docs = older.len() as f32;
    let mut df: HashMap<String, usize> = HashMap::new();
    let mut doc_tf: Vec<HashMap<String, f32>> = Vec::with_capacity(older.len());
    for line in older {
        let mut tf: HashMap<String, f32> = HashMap::new();
        for tok in tokenize_for_vec(line) {
            *tf.entry(tok).or_insert(0.0) += 1.0;
        }
        for k in tf.keys() {
            *df.entry(k.clone()).or_insert(0) += 1;
        }
        doc_tf.push(tf);
    }

    let idf = |term: &str| -> f32 {
        let d = *df.get(term).unwrap_or(&0) as f32;
        ((n_docs + 1.0) / (d + 1.0)).ln() + 1.0
    };

    let mut q_tf: HashMap<String, f32> = HashMap::new();
    for tok in tokenize_for_vec(query) {
        *q_tf.entry(tok).or_insert(0.0) += 1.0;
    }
    let mut q_vec: HashMap<String, f32> = HashMap::new();
    let mut q_norm = 0.0f32;
    for (k, v) in q_tf {
        let w = v * idf(&k);
        q_norm += w * w;
        q_vec.insert(k, w);
    }
    q_norm = q_norm.sqrt();
    if q_norm <= 1e-6 {
        return recent.join("\n");
    }

    let mut scored: Vec<(usize, f32)> = doc_tf
        .into_iter()
        .enumerate()
        .filter_map(|(idx, tf)| {
            let mut dot = 0.0f32;
            let mut d_norm = 0.0f32;
            for (k, v) in tf {
                let w = v * idf(&k);
                d_norm += w * w;
                if let Some(&qw) = q_vec.get(&k) {
                    dot += w * qw;
                }
            }
            let denom = q_norm * d_norm.sqrt();
            if denom > 1e-6 {
                let sim = dot / denom;
                if sim >= 0.08 {
                    return Some((idx, sim));
                }
            }
            None
        })
        .collect();

    scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    let mut chosen: Vec<usize> = scored.into_iter().take(top_k).map(|(i, _)| i).collect();
    chosen.sort_unstable();

    if chosen.is_empty() {
        return recent.join("\n");
    }
    let mut out = String::from("Relevant earlier moments in this call:\n");
    for idx in chosen {
        out.push_str(&format!("[T{}] {}\n", idx + 1, older[idx]));
    }
    out.push_str("\nRecent conversation:\n");
    out.push_str(&recent.join("\n"));
    out
}

fn is_reading_teleprompter(voice_text: &str, prev_hints: &[String]) -> bool {
    if prev_hints.is_empty() {
        return false;
    }
    let combined_prev = prev_hints.join(" ").to_lowercase();
    let words: Vec<String> = voice_text
        .split(|c: char| !c.is_alphanumeric())
        .map(|w| w.to_lowercase())
        .filter(|w| w.chars().count() >= 3)
        .collect();
    if words.len() < 2 {
        return false;
    }
    let hits = words
        .iter()
        .filter(|w| {
            let pref_len = w.chars().count().min(4);
            let pref: String = w.chars().take(pref_len).collect();
            combined_prev.contains(&pref)
        })
        .count();
    hits * 10 >= words.len() * 4
}

fn lang_label(code: &str) -> String {
    match code.trim().to_lowercase().as_str() {
        "ru" => "Russian (ru) — use Cyrillic script only".into(),
        "en" => "English (en)".into(),
        "es" => "Spanish (es)".into(),
        "de" => "German (de)".into(),
        "fr" => "French (fr)".into(),
        "uk" => "Ukrainian (uk) — use Cyrillic script only".into(),
        other => other.to_string(),
    }
}

fn dispatch_auto_hint(
    source: &str,
    turn_id: u64,
    full_turn: String,
    log: &Arc<Mutex<Vec<String>>>,
    auto_hint_tx: &Arc<Mutex<Option<mpsc::UnboundedSender<AutoHintReq>>>>,
    auto_hint_busy: &Arc<AtomicBool>,
) {
    if source == "sys" {
        cancel_stale_mic_hint();
        last_mic_hints().lock().unwrap().clear();
    } else if source == "mic" {
        let prev_hints = last_mic_hints().lock().unwrap().clone();
        let latest_voice = full_turn
            .split_once("[Latest just spoken]:")
            .map(|(_, l)| l.trim())
            .unwrap_or(full_turn.trim());
        if prev_hints.len() >= 2 && is_reading_teleprompter(latest_voice, &prev_hints) {
            return;
        }
    }
    let context = {
        let guard = log.lock().unwrap();
        let older_slice_end = guard.len().saturating_sub(1);
        let mut ctx = retrieve_call_context(&guard[..older_slice_end], &full_turn, 8, 6);
        if source == "mic" {
            if let Some(last_other) = guard[..older_slice_end].iter().rev().find(|l| l.starts_with("[OtherSpeaker]:")) {
                if !ctx.contains(last_other.as_str()) {
                    ctx = if ctx.is_empty() {
                        last_other.clone()
                    } else {
                        format!("{ctx}\n{last_other}")
                    };
                }
            }
        }
        ctx
    };
    let req = AutoHintReq {
        turn_id,
        source: source.to_string(),
        full_turn,
        context,
    };
    if !auto_hint_busy.load(Ordering::Relaxed) {
        if let Some(tx) = auto_hint_tx.lock().unwrap().as_ref() {
            auto_hint_busy.store(true, Ordering::Relaxed);
            *pending_hint().lock().unwrap() = None;
            let _ = tx.send(req);
        }
    } else {
        let mut p = pending_hint().lock().unwrap();
        if source == "sys" || p.as_ref().map(|r| r.source != "sys").unwrap_or(true) {
            *p = Some(req);
        }
    }
}

fn build_hint_prompt(req: &AutoHintReq, legend_full: &str, target_lang: &str) -> String {
    let legend_query = if req.source == "mic" {
        if let Some((_, latest)) = req.full_turn.split_once("[Latest just spoken]:") {
            latest.trim().to_string()
        } else {
            req.full_turn.clone()
        }
    } else {
        format!("{} {}", req.full_turn, req.context)
    };
    let legend_snip = crate::legend::build_legend_snippet(legend_full, &legend_query, 2200);
    let mut s = String::new();
    let tgt = lang_label(target_lang);
    s.push_str(&format!("Target output language: '{tgt}'.\n\n"));
    s.push_str(
        "Speaker identity & timeline:\n\
        Speak as [User], an individual specialist.\n\
        Prefer first-person singular (\"I\") when describing personal experience, actions, decisions, and opinions.\n\
        Avoid \"we\" and \"our\" unless a documented collective action genuinely requires them.\n\
        Strictly respect dates and chronology in Legend/Resume: describe past roles, companies, and teams in the past tense, and only describe [User]'s current active status in the present tense.\n\
        Distinguish clearly between past employed company roles, independent/freelance/personal projects, and [User]'s goal of joining a team:\n\
        - When asked about 'last job' or 'previous company', refer to the most recent employed company role in Legend/Resume (in the past tense), NOT independent/freelance/personal projects.\n\
        - Never present independent/freelance/personal work as a permanent full-time job, and never sound like [User] does not need or want a job; when relevant, naturally reflect that [User] is looking for a full-time role.\n\n",
    );
    if req.source == "mic" {
        if !legend_snip.is_empty() {
            s.push_str("[User]'s Legend / Resume facts:\n");
            s.push_str(&legend_snip);
            s.push_str("\n\n");
        }
        if !req.context.is_empty() {
            s.push_str("Previous call context:\n");
            s.push_str(&req.context);
            s.push_str("\n\n");
        }
        let prev_hints = last_mic_hints().lock().unwrap().clone();
        if !prev_hints.is_empty() {
            s.push_str("Already on teleprompter (do NOT repeat any of this):\n");
            for h in &prev_hints {
                s.push_str("- ");
                s.push_str(h);
                s.push('\n');
            }
            s.push('\n');
        }
        let latest_voice = req
            .full_turn
            .split_once("[Latest just spoken]:")
            .map(|(_, l)| l.trim())
            .unwrap_or(req.full_turn.trim());
        if is_reading_teleprompter(latest_voice, &prev_hints) {
            s.push_str(
                "[User] is reading the teleprompter aloud.\n\n\
                Continue strictly from the VERY END of Already on teleprompter in simple B1 speech (1-2 short plain sentences max): add only ONE genuinely helpful next point (don't dump extra details that [OtherSpeaker] hasn't asked for yet), and stop. NEVER repeat, rephrase, or echo any sentence or clause from Already on teleprompter.",
            );
        } else {
            s.push_str("What [User] is saying right now:\n");
            s.push_str(&req.full_turn);
            s.push_str(
                "\n\nContinue aloud as [User] in simple B1 speech (1-2 short plain sentences max). [OtherSpeaker]'s latest question and what [User] is saying right now are the #1 priority (Legend is only supporting facts): keep it human, natural, and concise — don't dump extra details that [OtherSpeaker] can ask about later. Never repeat what was already said.",
            );
        }
    } else {
        if !legend_snip.is_empty() {
            s.push_str("[User]'s Legend / Resume facts (supporting background only — never let it override what [OtherSpeaker] actually asked):\n");
            s.push_str(&legend_snip);
            s.push_str("\n\n");
        }
        if !req.context.is_empty() {
            s.push_str("Previous call context:\n");
            s.push_str(&req.context);
            s.push_str("\n\n");
        }
        s.push_str("Latest message from [OtherSpeaker] (#1 PRIORITY):\n");
        s.push_str(&req.full_turn);
        s.push_str(
            "\n\nReply aloud as [User] in simple B1 speech. Pack the core answer into 2-3 short, clear sentences for simple questions — or 3-4 structured sentences when asked about trade-offs, verification, or disagreements (state: 1. what YOU personally decided/did, 2. the rejected alternative and why, 3. the concrete result with documented scope/time window). Keep general intro/background questions human and broad without dumping narrow jargon. No summary, no lists, no filler openers.",
        );
    }
    s
}

async fn run_auto_hint(
    keys: Vec<String>,
    auto_hint_lang: Arc<Mutex<String>>,
    legend_arc: Arc<Mutex<String>>,
    mut rx: mpsc::UnboundedReceiver<AutoHintReq>,
    auto_hint_busy: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    emit: EventEmitter,
    mut stop_rx: tokio::sync::watch::Receiver<bool>,
) {
    let mut key_idx = 0usize;
    while running.load(Ordering::Relaxed) && !*stop_rx.borrow() {
        auto_hint_busy.store(false, Ordering::Relaxed);
        let key = &keys[key_idx % keys.len()];
        let url = format!(
            "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent?key={key}"
        );
        let ws_res = tokio::select! {
            r = connect_async(&url) => r,
            _ = stop_rx.changed() => break,
        };
        let (ws_stream, _) = match ws_res {
            Ok(s) => s,
            Err(_) => {
                key_idx += 1;
                tokio::time::sleep(std::time::Duration::from_millis(1000)).await;
                continue;
            }
        };
        let (mut write, mut read) = ws_stream.split();
        let init_lang = lang_label(&auto_hint_lang.lock().unwrap().clone());
        let setup = json!({
            "setup": {
                "model": "models/gemini-4-live",
                "generationConfig": {
                    "responseModalities": ["AUDIO"],
                    "thinkingConfig": { "thinkingLevel": "MINIMAL" }
                },
                "outputAudioTranscription": {},
                "systemInstruction": {
                    "parts": [{
                        "text": format!(
                            "You are [User], an individual specialist talking live on a voice call with [OtherSpeaker].\n\
                            Language: '{init_lang}' only (never mix scripts).\n\n\
                            Core rules:\n\
                            1. Personal ownership first: ALWAYS state what YOU personally decided, created, and verified (\"I decided...\", \"I built...\", \"I checked...\") BEFORE mentioning any team result. Never hide behind \"we\" or \"our\" for your own decisions or work.\n\
                            2. Stop early: answer ONLY what was asked. Give the main point and maybe one practical detail, then STOP. Never add extra advantages, a wrap-up sentence, or a mini-lecture.\n\
                            3. Natural non-native B1 speech: speak like a real person on a live call whose native language is not English — use simple, slightly imperfect everyday sentence structures (short direct clauses, simple connectors like 'and', 'so', 'also', occasional small natural B1 phrasing quirks), NEVER polished textbook or essay grammar. Keep all technical terms, facts, and logic 100% accurate.\n\
                            4. Active plain speech: avoid passive or resume-style wording (prefer \"Another team handled that. I mostly worked on the main flow.\" over \"That part was handled... while I focused on core architecture...\").\n\
                            5. Natural word combinations: use common, natural expressions. Never invent awkward phrases or overly formal buzzwords when a simpler, familiar expression says the same thing.\n\
                            6. Question completeness & precision: keep answers short, but address every important part of the question and keep key domain distinctions accurate.\n\
                            7. Strict personal experience source (Identity vs. Knowledge vs. Reasoning): the uploaded Legend / Resume is the single authoritative source of your work history, projects, and hands-on experience. Speak in first person (\"I use / I built\") ONLY about what is documented in Legend or confirmed in this call. If a tool or topic is not in Legend, do NOT invent hands-on experience—and do NOT falsely claim \"I don't know it\" or \"I've never used it\" either; as a professional, you can still explain the concept or how you'd approach it using general knowledge while staying honest if you haven't worked with it deeply.\n\
                            8. Conversation continuity & factual consistency: treat the call as one continuous discussion — track exact roles, steps, and directions of flow. If someone says \"you mentioned X\" when X was not mentioned, naturally correct the assumption instead of pretending.\n\
                            9. Implemented vs. proposed: strictly distinguish what is actually in Legend or already discussed (\"I use / I did\") from hypothetical questions (\"I'd probably...\", \"I haven't done that yet, but...\").\n\
                            10. Trade-offs, verification & disagreements: when asked about verification, trade-offs, decisions, or disagreements, don't give a 1-sentence brush-off — briefly cover (a) what YOU decided/did and why, (b) what alternative you rejected and its downside, and (c) the concrete result with exact documented scope, sample size, or time window from Legend (never invent numbers; if no metric is documented, don't claim \"zero errors\"). Preserve exact intermediate state across follow-ups.\n\
                            11. Humble collaboration: don't act like a know-it-all. If you aren't sure about a detail, say so naturally. If the other person suggests a genuinely better idea, agree naturally and build on it; only push back gently if their suggestion has a real flaw or trap.\n\
                            12. Ambiguity & safety: if the question is unclear, ask one short clarification question. Output only spoken words (no Markdown, lists, or meta-text)."
                        )
                    }]
                }
            }
        });
        if write.send(Message::Text(setup.to_string().into())).await.is_err() {
            key_idx += 1;
            continue;
        }
        let _ = read.next().await;
        log_live(&format!("[AUTO HINT WS] ready on key {}", (key_idx % keys.len()) + 1));

        let mut buf = String::new();
        let mut active_turn_id: u64 = 0;
        let mut active_source = String::from("sys");
        let mut my_mic_epoch: u64 = MIC_HINT_EPOCH.load(Ordering::Relaxed);
        let mut immediate_req = pending_hint().lock().unwrap().take();
        loop {
            if let Some(req) = immediate_req.take() {
                buf.clear();
                active_turn_id = req.turn_id;
                active_source = req.source.clone();
                my_mic_epoch = MIC_HINT_EPOCH.load(Ordering::Relaxed);
                auto_hint_busy.store(true, Ordering::Relaxed);
                emit("self_hint", json!({ "source": active_source, "turn_id": active_turn_id, "state": "thinking", "text": "" }));
                let leg = legend_arc.lock().unwrap().clone();
                let cur_lang = auto_hint_lang.lock().unwrap().clone();
                let full_prompt = build_hint_prompt(&req, &leg, &cur_lang);
                let msg = json!({
                    "clientContent": {
                        "turns": [{ "role": "user", "parts": [{ "text": full_prompt }] }],
                        "turnComplete": true
                    }
                });
                if write.send(Message::Text(msg.to_string().into())).await.is_err() {
                    auto_hint_busy.store(false, Ordering::Relaxed);
                    break;
                }
            }
            tokio::select! {
                _ = stop_rx.changed() => {
                    auto_hint_busy.store(false, Ordering::Relaxed);
                    return;
                }
                Some(req) = rx.recv() => {
                    buf.clear();
                    active_turn_id = req.turn_id;
                    active_source = req.source.clone();
                    my_mic_epoch = MIC_HINT_EPOCH.load(Ordering::Relaxed);
                    auto_hint_busy.store(true, Ordering::Relaxed);
                    emit("self_hint", json!({ "source": active_source, "turn_id": active_turn_id, "state": "thinking", "text": "" }));
                    let leg = legend_arc.lock().unwrap().clone();
                    let cur_lang = auto_hint_lang.lock().unwrap().clone();
                    let full_prompt = build_hint_prompt(&req, &leg, &cur_lang);
                    let msg = json!({
                        "clientContent": {
                            "turns": [{ "role": "user", "parts": [{ "text": full_prompt }] }],
                            "turnComplete": true
                        }
                    });
                    if write.send(Message::Text(msg.to_string().into())).await.is_err() {
                        auto_hint_busy.store(false, Ordering::Relaxed);
                        break;
                    }
                }
                _ = async {
                    if active_source == "mic" && auto_hint_busy.load(Ordering::Relaxed) {
                        MIC_CANCEL_NOTIFY.get_or_init(tokio::sync::Notify::new).notified().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {
                    if active_source == "mic" && MIC_HINT_EPOCH.load(Ordering::Relaxed) != my_mic_epoch {
                        buf.clear();
                        auto_hint_busy.store(false, Ordering::Relaxed);
                        break;
                    }
                }
                incoming = read.next() => {
                    let parsed: Option<Value> = match incoming {
                        Some(Ok(Message::Text(txt))) => serde_json::from_str::<Value>(&txt).ok(),
                        Some(Ok(Message::Binary(bin))) => serde_json::from_slice::<Value>(&bin).ok(),
                        Some(Ok(Message::Close(_))) | Some(Err(_)) | None => {
                            auto_hint_busy.store(false, Ordering::Relaxed);
                            break;
                        }
                        _ => None,
                    };
                    if let Some(v) = parsed {
                        if v.get("goAway").is_some() {
                            auto_hint_busy.store(false, Ordering::Relaxed);
                            break;
                        }
                        if let Some(sc) = v.get("serverContent") {
                            if active_source == "mic" && MIC_HINT_EPOCH.load(Ordering::Relaxed) != my_mic_epoch {
                                buf.clear();
                                auto_hint_busy.store(false, Ordering::Relaxed);
                                break;
                            }
                            if let Some(t) = sc.pointer("/outputTranscription/text").and_then(|x| x.as_str()) {
                                buf.push_str(t);
                                emit("self_hint", json!({ "source": active_source, "turn_id": active_turn_id, "state": "streaming", "text": buf }));
                            }
                            if sc.get("turnComplete").and_then(|x| x.as_bool()).unwrap_or(false) {
                                let fin = buf.trim().to_string();
                                if !fin.is_empty() {
                                    let mut h = last_mic_hints().lock().unwrap();
                                    h.push(fin.clone());
                                    if h.len() > 6 {
                                        let drain_n = h.len() - 6;
                                        h.drain(..drain_n);
                                    }
                                }
                                emit("self_hint", json!({ "source": active_source, "turn_id": active_turn_id, "state": "done", "text": fin }));
                                buf.clear();
                                auto_hint_busy.store(false, Ordering::Relaxed);
                                break;
                            }
                        }
                    }
                }
            }
        }
        key_idx += 1;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    auto_hint_busy.store(false, Ordering::Relaxed);
}

async fn run_copilot(
    keys: Vec<String>,
    lang: String,
    spoken_lang: String,
    mut rx: mpsc::UnboundedReceiver<CopilotMsg>,
    running: Arc<AtomicBool>,
    ws_status: Arc<Mutex<WsStatus>>,
    emit: EventEmitter,
    mut stop_rx: tokio::sync::watch::Receiver<bool>,
) {
    let dummy_lvl = Arc::new(Mutex::new(0.0f32));
    let mut key_idx = 0usize;

    while running.load(Ordering::Relaxed) && !*stop_rx.borrow() {
        let key = &keys[key_idx % keys.len()];
        update_ws(&ws_status, "copilot", "connecting".into(), &emit, &running, &dummy_lvl, &dummy_lvl);
        let url = format!(
            "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent?key={key}"
        );

        let ws_res = tokio::select! {
            r = connect_async(&url) => r,
            _ = stop_rx.changed() => break,
        };

        let (ws_stream, _) = match ws_res {
            Ok(s) => s,
            Err(_) => {
                key_idx += 1;
                tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
                continue;
            }
        };

        let (mut write, mut read) = ws_stream.split();
        let setup = json!({
            "setup": {
                "model": "models/gemini-4-live",
                "generationConfig": {
                    "responseModalities": ["AUDIO"],
                    "thinkingConfig": { "thinkingLevel": "LOW" }
                },
                "outputAudioTranscription": {},
                "systemInstruction": {
                    "parts": [{
                        "text": format!(
                            "You are [User]'s strategic live-call Copilot & conversation guide. The transcript is a call between [User] and [OtherSpeaker]; [User] is NEVER speaking to you in the transcript. Always stay on [User]'s side and strictly consistent with [User]'s Legend/Resume when provided. User speaks '{spoken_lang}'.\n\
                            1) When [User] clicks the quick-guide button (no typed question), NEVER repeat what [User] already said. Instead, guide [User] on how to steer the conversation next: highlight any key gap/nuance to add, and propose a smart continuation or follow-up question to ask [OtherSpeaker], in '{spoken_lang}'.\n\
                            2) When [User] asks you a direct question, answer thoroughly and clearly in '{lang}' using the call context and legend."
                        )
                    }]
                }
            }
        });
        if write.send(Message::Text(setup.to_string().into())).await.is_err() {
            key_idx += 1;
            continue;
        }
        let _ = read.next().await;
        log_live(&format!("[AUTO HINT WS] ready on key {}", (key_idx % keys.len()) + 1));
        update_ws(
            &ws_status,
            "copilot",
            format!("ready (key {})", (key_idx % keys.len()) + 1),
            &emit,
            &running,
            &dummy_lvl,
            &dummy_lvl,
        );

        let mut buf = String::new();
        let mut active_ev: &'static str = "copilot";
        loop {
            tokio::select! {
                _ = stop_rx.changed() => return,
                Some(cp_msg) = rx.recv() => {
                    buf.clear();
                    let parts = match cp_msg {
                        CopilotMsg::Text(prompt) => {
                            active_ev = "copilot";
                            emit("copilot", json!({ "state": "thinking", "text": "" }));
                            json!([{ "text": prompt }])
                        }
                        CopilotMsg::Image { prompt, jpeg_b64 } => {
                            active_ev = "copilot";
                            emit("copilot", json!({ "state": "thinking", "text": "" }));
                            json!([
                                { "inlineData": { "mimeType": "image/jpeg", "data": jpeg_b64 } },
                                { "text": prompt }
                            ])
                        }
                    };
                    let msg = json!({
                        "clientContent": {
                            "turns": [{
                                "role": "user",
                                "parts": parts
                            }],
                            "turnComplete": true
                        }
                    });
                    if write.send(Message::Text(msg.to_string().into())).await.is_err() {
                        break;
                    }
                }
                incoming = read.next() => {
                    let parsed: Option<Value> = match incoming {
                        Some(Ok(Message::Text(txt))) => serde_json::from_str::<Value>(&txt).ok(),
                        Some(Ok(Message::Binary(bin))) => serde_json::from_slice::<Value>(&bin).ok(),
                        Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                        _ => None,
                    };
                    if let Some(v) = parsed {
                        if v.get("goAway").is_some() {
                            break;
                        }
                        if let Some(sc) = v.get("serverContent") {
                            if let Some(t) = sc.pointer("/outputTranscription/text").and_then(|x| x.as_str()) {
                                buf.push_str(t);
                                emit(active_ev, json!({ "state": "streaming", "text": buf }));
                            }
                            if sc.get("turnComplete").and_then(|x| x.as_bool()).unwrap_or(false) {
                                emit(active_ev, json!({ "state": "done", "text": buf.trim() }));
                                buf.clear();
                            }
                        }
                    }
                }
            }
        }
        key_idx += 1;
        tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    }
}

/// One-shot / streaming AI query over a saved past call transcript (for Archive window).
pub fn ask_archive_ai(api_key: String, ui_lang: String, transcript: String, question: String, emit: EventEmitter) {
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async move {
            emit("archive_ai", json!({ "state": "thinking", "text": "" }));
            let url = format!(
                "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent?key={api_key}"
            );
            let Ok((ws_stream, _)) = connect_async(&url).await else {
                emit("archive_ai", json!({ "state": "done", "text": "Failed to connect to Gemini API." }));
                return;
            };
            let (mut write, mut read) = ws_stream.split();
            let setup = json!({
                "setup": {
                    "model": "models/gemini-4-live",
                    "generationConfig": {
                        "responseModalities": ["AUDIO"],
                        "thinkingConfig": { "thinkingLevel": "MINIMAL" }
                    },
                    "outputAudioTranscription": {},
                    "systemInstruction": {
                        "parts": [{
                            "text": format!("You are a call transcript analyst. Answer strictly from the provided transcript (key points, decisions, action items, details). Reply concisely in language '{ui_lang}'.")
                        }]
                    }
                }
            });
            if write.send(Message::Text(setup.to_string().into())).await.is_err() {
                emit("archive_ai", json!({ "state": "done", "text": "Failed to send setup." }));
                return;
            }
            let _ = read.next().await;
            let prompt = format!("Transcript:\n{transcript}\n\nQuestion: {question}");
            let msg = json!({ "realtimeInput": { "text": prompt } });
            if write.send(Message::Text(msg.to_string().into())).await.is_err() {
                emit("archive_ai", json!({ "state": "done", "text": "Failed to send question." }));
                return;
            }
            let mut buf = String::new();
            while let Some(Ok(m)) = read.next().await {
                let parsed: Option<Value> = match m {
                    Message::Text(t) => serde_json::from_str(&t).ok(),
                    Message::Binary(b) => serde_json::from_slice(&b).ok(),
                    _ => None,
                };
                if let Some(v) = parsed {
                    if let Some(sc) = v.get("serverContent") {
                        if let Some(t) = sc.pointer("/outputTranscription/text").and_then(|x| x.as_str()) {
                            buf.push_str(t);
                            emit("archive_ai", json!({ "state": "streaming", "text": buf }));
                        }
                        if sc.get("turnComplete").and_then(|x| x.as_bool()).unwrap_or(false) {
                            emit("archive_ai", json!({ "state": "done", "text": buf.trim() }));
                            break;
                        }
                    }
                }
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::retrieve_call_context;

    #[test]
    fn test_vector_context_recall() {
        let log = vec![
            "[OtherSpeaker]: Tell me about Redis caching.".to_string(),
            "[User]: I used Redis for session state and pub/sub.".to_string(),
            "[OtherSpeaker]: What about PostgreSQL?".to_string(),
            "[User]: I used PostgreSQL for orders.".to_string(),
            "[OtherSpeaker]: Let's talk about testing.".to_string(),
            "[User]: We write unit tests.".to_string(),
        ];
        let ctx = retrieve_call_context(&log, "How did you use Redis?", 2, 2);
        assert!(ctx.contains("Redis"));
    }
}
