use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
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

pub struct EngineController {
    running: Arc<AtomicBool>,
    mic_muted: Arc<AtomicBool>,
    sys_muted: Arc<AtomicBool>,
    mic_translate_voice: Arc<AtomicBool>,
    sys_translate_voice: Arc<AtomicBool>,
    mic_level: Arc<Mutex<f32>>,
    sys_level: Arc<Mutex<f32>>,
    ws_status: Arc<Mutex<WsStatus>>,
    transcript_log: Arc<Mutex<Vec<String>>>,
    call_messages: Arc<Mutex<Vec<CallMessage>>>,
    call_title: Arc<Mutex<String>>,
    spoken_lang: Arc<Mutex<String>>,
    copilot_tx: Arc<Mutex<Option<mpsc::UnboundedSender<String>>>>,
    stop_tx: Arc<Mutex<Option<tokio::sync::watch::Sender<bool>>>>,
    emit: EventEmitter,
}

impl EngineController {
    pub fn new(emit: EventEmitter) -> Self {
        Self {
            running: Arc::new(AtomicBool::new(false)),
            mic_muted: Arc::new(AtomicBool::new(false)),
            sys_muted: Arc::new(AtomicBool::new(false)),
            mic_translate_voice: Arc::new(AtomicBool::new(true)),
            sys_translate_voice: Arc::new(AtomicBool::new(true)),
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
            spoken_lang: Arc::new(Mutex::new("ru".into())),
            copilot_tx: Arc::new(Mutex::new(None)),
            stop_tx: Arc::new(Mutex::new(None)),
            emit,
        }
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
        let full = if prompt.trim().is_empty() {
            let ask_line = format!(
                "Язык моей речи: {sp_lang}. Напиши ТОЛЬКО готовую фразу (1-3 предложения) от первого лица на языке {sp_lang}, которую я могу сразу произнести вслух в ответ. БЕЗ вводных слов, БЕЗ советов, БЕЗ пояснений и БЕЗ кавычек — только сама речь."
            );
            if ctx_str.is_empty() {
                ask_line
            } else {
                format!("Контекст звонка:\n{ctx_str}\n\n{ask_line}")
            }
        } else {
            let q = prompt.trim();
            if ctx_str.is_empty() {
                format!("Язык моей речи: {sp_lang}.\nЗапрос: {q}")
            } else {
                format!("Язык моей речи: {sp_lang}.\nКонтекст звонка:\n{ctx_str}\n\nЗапрос: {q}")
            }
        };
        log_live(&format!("[COPILOT ASK] len={} ctx_len={}", full.len(), ctx_str.len()));
        if let Some(tx) = self.copilot_tx.lock().unwrap().as_ref() {
            let _ = tx.send(full);
        }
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
            return Err("Добавьте хотя бы один Gemini API ключ в Настройках.".into());
        }

        self.running.store(true, Ordering::Relaxed);
        self.mic_muted.store(cfg.mic.muted, Ordering::Relaxed);
        self.sys_muted.store(cfg.sys.muted, Ordering::Relaxed);
        self.mic_translate_voice.store(true, Ordering::Relaxed);
        self.sys_translate_voice.store(true, Ordering::Relaxed);
        self.transcript_log.lock().unwrap().clear();
        self.call_messages.lock().unwrap().clear();
        *self.call_title.lock().unwrap() = format!(
            "{} ↔ {}",
            cfg.mic.src_lang.to_uppercase(),
            cfg.mic.dst_lang.to_uppercase()
        );
        *self.spoken_lang.lock().unwrap() = cfg.mic.src_lang.clone();

        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        *self.stop_tx.lock().unwrap() = Some(stop_tx);
        let sys_duck_until_ms = Arc::new(AtomicU64::new(0));

        let (cp_tx, cp_rx) = mpsc::unbounded_channel::<String>();
        *self.copilot_tx.lock().unwrap() = Some(cp_tx);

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
        let mic_level = self.mic_level.clone();
        let sys_level = self.sys_level.clone();
        let ws_status = self.ws_status.clone();
        let transcript_log = self.transcript_log.clone();
        let call_messages = self.call_messages.clone();
        let emit = self.emit.clone();
        let cp_tx_auto = self.copilot_tx.clone();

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
                    let cp_auto = cfg.copilot_auto;
                    let cp_tx_c = cp_tx_auto.clone();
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
                            cp_tx_c,
                            stop_rx_c,
                        )
                        .await;
                    }));
                }

                if cfg.copilot_enabled {
                    let keys_c = keys.clone();
                    let lang = cfg.copilot_lang.clone();
                    let sp_lang = cfg.mic.src_lang.clone();
                    let running_c = running.clone();
                    let ws_c = ws_status.clone();
                    let emit_c = emit.clone();
                    let stop_rx_c = stop_rx.clone();
                    handles.push(tokio::spawn(async move {
                        run_copilot(keys_c, lang, sp_lang, cp_rx, running_c, ws_c, emit_c, stop_rx_c).await;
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
                hist.insert(
                    0,
                    CallRecord {
                        id: format!("call_{ts}"),
                        started_at: format!("{ts}"),
                        title: if preview.is_empty() { title } else { format!("{title} · {preview}") },
                        messages: msgs,
                    },
                );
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

fn build_setup_msg(engine_model: &str, ch_name: &str, ch: &ChannelConfig) -> Value {
    let mut gen_cfg = json!({
        "responseModalities": ["AUDIO"]
    });
    if !ch.voice.trim().is_empty() {
        gen_cfg["speechConfig"] = json!({
            "voiceConfig": { "prebuiltVoiceConfig": { "voiceName": ch.voice.trim() } }
        });
    }

    if engine_model == "gemini-4-live-translate" {
        gen_cfg["translationConfig"] = json!({
            "targetLanguageCode": ch.dst_lang,
            "echoTargetLanguage": ch_name == "mic" || ch.src_lang == ch.dst_lang
        });
        json!({
            "setup": {
                "model": "models/gemini-4-live-translate",
                "generationConfig": gen_cfg,
                "inputAudioTranscription": {},
                "outputAudioTranscription": {},
                "systemInstruction": {
                    "parts": [{
                        "text": format!(
                            "You are a strict verbatim simultaneous translator from {} to {}. Translate ONLY what is clearly spoken, preserving exact meaning and context. Never invent words, never answer questions, never continue a conversation, and stay silent on noise or silence.",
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
                "inputAudioTranscription": {},
                "outputAudioTranscription": {},
                "systemInstruction": {
                    "parts": [{
                        "text": format!(
                            "You are a simultaneous voice interpreter. Translate everything spoken from {} into {} immediately and naturally. Speak ONLY the translation in {}. Never answer questions or add commentary.",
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
    copilot_auto: bool,
    copilot_tx: Arc<Mutex<Option<mpsc::UnboundedSender<String>>>>,
    mut stop_rx: tokio::sync::watch::Receiver<bool>,
) {
    let (audio_tx, mut audio_rx) = mpsc::channel::<Vec<u8>>(32);
    let _cap = match start_capture(in_dev.as_deref(), is_loopback, muted, sys_duck_until_ms.clone(), level.clone(), audio_tx) {
        Ok(c) => {
            log_live(&format!("[{ch_name}] capture started: {in_dev:?} loopback={is_loopback}"));
            c
        }
        Err(e) => {
            log_live(&format!("[{ch_name}] capture ERR: {e}"));
            emit("error", json!({ "message": format!("Аудиовход ({ch_name}): {e}") }));
            return;
        }
    };
    let pb: Arc<PlaybackHandle> = match start_playback(out_dev.as_deref()) {
        Ok(p) => {
            log_live(&format!("[{ch_name}] playback started: {out_dev:?}"));
            Arc::new(p)
        }
        Err(e) => {
            log_live(&format!("[{ch_name}] playback ERR: {e}"));
            emit("error", json!({ "message": format!("Аудиовыход ({ch_name}): {e}") }));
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
        let mut sent_chunks: u64 = 0;
        let mut recv_audio_bytes: usize = 0;
        let mut prev_tr_voice = translate_voice.load(Ordering::Relaxed);
        loop {
            tokio::select! {
                _ = stop_rx.changed() => {
                    return;
                }
                Some(pcm) = audio_rx.recv() => {
                    sent_chunks += 1;
                    if sent_chunks == 1 || sent_chunks % 50 == 0 {
                        log_live(&format!("[{ch_name}] sent_chunks={sent_chunks} recv_audio_bytes={recv_audio_bytes}"));
                    }
                    // When voice translation is toggled OFF for this channel, route raw audio directly (passthrough)
                    // while still streaming to Gemini Live for live transcription/translation in chat.
                    let cur_tr_voice = translate_voice.load(Ordering::Relaxed);
                    if cur_tr_voice != prev_tr_voice {
                        pb.clear();
                        prev_tr_voice = cur_tr_voice;
                    }
                    if !cur_tr_voice {
                        pb.push_16k_pcm(&pcm);
                    }
                    let msg = json!({
                        "realtimeInput": {
                            "audio": {
                                "mimeType": "audio/pcm;rate=16000",
                                "data": B64.encode(&pcm)
                            }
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
                        Some(Ok(Message::Close(cf))) => {
                            emit("error", json!({ "message": format!("WS {ch_name} closed: {cf:?}") }));
                            break;
                        }
                        Some(Err(e)) => {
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
                            if let Some(t) = sc.pointer("/inputTranscription/text").and_then(|x| x.as_str()) {
                                emit("transcript", json!({ "channel": ch_name, "kind": "in", "text": t }));
                                push_log(&transcript_log, ch_name, "IN", t, false, &copilot_tx);
                            }
                            if let Some(t) = sc.pointer("/outputTranscription/text").and_then(|x| x.as_str()) {
                                emit("transcript", json!({ "channel": ch_name, "kind": "out", "text": t }));
                                push_log(&transcript_log, ch_name, "OUT", t, copilot_auto && ch_name == "sys", &copilot_tx);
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
                            }
                            if let Some(parts) = sc.pointer("/modelTurn/parts").and_then(|x| x.as_array()) {
                                for p in parts {
                                    if let Some(b64) = p.pointer("/inlineData/data").and_then(|x| x.as_str()) {
                                        if let Ok(pcm) = B64.decode(b64) {
                                            recv_audio_bytes += pcm.len();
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
                        }
                    }
                }
            }
        }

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

fn push_log(
    log: &Arc<Mutex<Vec<String>>>,
    ch: &str,
    kind: &str,
    text: &str,
    auto_ask: bool,
    copilot_tx: &Arc<Mutex<Option<mpsc::UnboundedSender<String>>>>,
) {
    let clean = text.trim();
    if clean.is_empty() {
        return;
    }
    // Keep all translated dialogue turns (kind == "out") so Copilot always has full context.
    if kind != "out" {
        return;
    }
    let who = if ch == "mic" { "[Я]: " } else { "[Собеседник]: " };
    {
        let mut guard = log.lock().unwrap();
        if let Some(last) = guard.last_mut() {
            if last.starts_with(who) {
                last.push(' ');
                last.push_str(clean);
            } else {
                guard.push(format!("{who}{clean}"));
            }
        } else {
            guard.push(format!("{who}{clean}"));
        }
        if guard.len() > 24 {
            let excess = guard.len() - 24;
            guard.drain(0..excess);
        }
    }
    if auto_ask && clean.contains('?') {
        if let Some(tx) = copilot_tx.lock().unwrap().as_ref() {
            let ctx = log.lock().unwrap().iter().rev().take(10).cloned().collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
            let _ = tx.send(format!("Контекст звонка:\n{ctx}\n\nСобеседник задал вопрос. Подскажи краткий точный ответ для меня (1-3 предложения)."));
        }
    }
}

async fn run_copilot(
    keys: Vec<String>,
    lang: String,
    spoken_lang: String,
    mut rx: mpsc::UnboundedReceiver<String>,
    running: Arc<AtomicBool>,
    ws_status: Arc<Mutex<WsStatus>>,
    emit: EventEmitter,
    mut stop_rx: tokio::sync::watch::Receiver<bool>,
) {
    let dummy_lvl = Arc::new(Mutex::new(0.0f32));
    let mut key_idx = if keys.len() > 1 { 1 } else { 0 };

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
                    "thinkingConfig": { "thinkingLevel": "MINIMAL" }
                },
                "outputAudioTranscription": {},
                "systemInstruction": {
                    "parts": [{
                        "text": format!(
                            "Ты — скрытый Copilot-ассистент пользователя на живом созвоне. Пользователь говорит на языке '{spoken_lang}' (приложение само переводит его речь собеседнику).\n\
                            Правила:\n\
                            1) Когда пользователь просит подсказку ответа (без своего вопроса), выдавай ТОЛЬКО готовую реплику от первого лица на языке '{spoken_lang}', которую можно сразу прочитать вслух (1-3 предложения). ЗАПРЕЩЕНО писать вводные слова, советы вроде 'Ответь на английском' или 'Можешь сказать:', пояснения и кавычки.\n\
                            2) Когда пользователь задаёт конкретный вопрос, отвечай на него как обычный ассистент по делу на языке '{lang}' (1-4 предложения), опираясь на контекст звонка."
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
        loop {
            tokio::select! {
                _ = stop_rx.changed() => return,
                Some(prompt) = rx.recv() => {
                    buf.clear();
                    emit("copilot", json!({ "state": "thinking", "text": "" }));
                    let msg = json!({
                        "clientContent": {
                            "turns": [{
                                "role": "user",
                                "parts": [{ "text": prompt }]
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
                                emit("copilot", json!({ "state": "streaming", "text": buf }));
                            }
                            if sc.get("turnComplete").and_then(|x| x.as_bool()).unwrap_or(false) {
                                emit("copilot", json!({ "state": "done", "text": buf.trim() }));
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
pub fn ask_archive_ai(api_key: String, transcript: String, question: String, emit: EventEmitter) {
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async move {
            emit("archive_ai", json!({ "state": "thinking", "text": "" }));
            let url = format!(
                "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent?key={api_key}"
            );
            let Ok((ws_stream, _)) = connect_async(&url).await else {
                emit("archive_ai", json!({ "state": "done", "text": "Ошибка подключения к Gemini API." }));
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
                            "text": "Ты — аналитик прошедшего созвона. Отвечай строго по тексту разговора, помогай выделить главное, договорённости, задачи и детали. Отвечай на русском, чётко и структурированно."
                        }]
                    }
                }
            });
            if write.send(Message::Text(setup.to_string().into())).await.is_err() {
                emit("archive_ai", json!({ "state": "done", "text": "Ошибка отправки setup." }));
                return;
            }
            let _ = read.next().await;
            let prompt = format!("Транскрипт прошедшего разговора:\n{transcript}\n\nВопрос пользователя: {question}");
            let msg = json!({ "realtimeInput": { "text": prompt } });
            if write.send(Message::Text(msg.to_string().into())).await.is_err() {
                emit("archive_ai", json!({ "state": "done", "text": "Ошибка отправки вопроса." }));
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
