#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod audio;
mod config;
mod live;
mod policy;

use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
#[cfg(target_os = "windows")]
use tao::platform::windows::WindowExtWindows;
use tao::window::{ResizeDirection, WindowBuilder};
#[cfg(target_os = "windows")]
use windows_sys::Win32::Foundation::HWND;
#[cfg(target_os = "windows")]
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetWindowLongW, SetLayeredWindowAttributes, SetWindowLongW, GWL_EXSTYLE, LWA_ALPHA, WS_EX_LAYERED,
};
use wry::WebViewBuilder;

use audio::{install_vbcable_async, list_audio_devices, play_test_tone, start_capture, CaptureHandle};
use config::{load_config, load_history, save_config, save_history, AppConfig, CallRecord};
use live::{ask_archive_ai, EngineController};
use std::sync::atomic::{AtomicBool, AtomicU64};
use tokio::sync::mpsc;

enum UserEvent {
    EvalJs(String),
    EvalArchiveJs(String),
    IpcMsg(String),
}

#[cfg(target_os = "windows")]
fn apply_opacity(window: &tao::window::Window, opacity: f64) {
    unsafe {
        let h = window.hwnd() as HWND;
        let ex = GetWindowLongW(h, GWL_EXSTYLE);
        SetWindowLongW(h, GWL_EXSTYLE, ex | WS_EX_LAYERED as i32);
        let alpha = (opacity.clamp(0.35, 1.0) * 255.0).round() as u8;
        SetLayeredWindowAttributes(h, 0, alpha, LWA_ALPHA);
    }
}

#[cfg(not(target_os = "windows"))]
fn apply_opacity(_window: &tao::window::Window, _opacity: f64) {}

/// Generate a crisp 64x64 RGBA taskbar/window icon depicting 🗣 (speaking head + sound waves).
fn build_speaking_head_icon() -> Option<tao::window::Icon> {
    const S: usize = 64;
    let mut rgba = vec![0u8; S * S * 4];
    let set_px = |buf: &mut [u8], x: i32, y: i32, r: u8, g: u8, b: u8, a: u8| {
        if x < 0 || y < 0 || x >= S as i32 || y >= S as i32 {
            return;
        }
        let idx = ((y as usize) * S + (x as usize)) * 4;
        let af = a as f32 / 255.0;
        let inv = 1.0 - af;
        buf[idx] = (r as f32 * af + buf[idx] as f32 * inv) as u8;
        buf[idx + 1] = (g as f32 * af + buf[idx + 1] as f32 * inv) as u8;
        buf[idx + 2] = (b as f32 * af + buf[idx + 2] as f32 * inv) as u8;
        buf[idx + 3] = (buf[idx + 3] as f32 + a as f32 * (1.0 - buf[idx + 3] as f32 / 255.0)).min(255.0) as u8;
    };

    // Dark rounded-square background (#121218)
    for y in 0..S as i32 {
        for x in 0..S as i32 {
            let dx = (x as f32 - 31.5).abs() - 22.0;
            let dy = (y as f32 - 31.5).abs() - 22.0;
            let d = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - 8.0;
            if d < 0.5 {
                let cov = ((0.5 - d).clamp(0.0, 1.0) * 255.0) as u8;
                set_px(&mut rgba, x, y, 18, 18, 24, cov);
            }
        }
    }

    // White speaking head silhouette (facing right, left half of icon)
    for y in 12..54 {
        for x in 10..42 {
            let fx = x as f32;
            let fy = y as f32;
            // Cranium circle centered at (24, 26), radius 12
            let d_head = (fx - 24.0).hypot(fy - 26.0) - 12.0;
            // Neck & shoulders
            let d_neck = ((fx - 21.0).abs() - 6.0).max((fy - 44.0).abs() - 8.0);
            // Nose protrusion at (36..39, 25..29)
            let d_nose = ((fx - 36.5).abs() - 2.6).max((fy - 26.5).abs() - 2.2);
            // Chin
            let d_chin = ((fx - 33.5).abs() - 2.8).max((fy - 34.5).abs() - 2.2);
            // Open mouth notch at (34..38, 30..33)
            let in_mouth = fx > 32.5 && fy > 29.8 && fy < 33.2;
            let d = d_head.min(d_neck).min(d_nose).min(d_chin);
            if d < 0.6 && !in_mouth {
                let cov = ((0.6 - d).clamp(0.0, 1.0) * 255.0) as u8;
                set_px(&mut rgba, x, y, 245, 247, 250, cov);
            }
        }
    }

    // Three sound wave arcs on the right side (representing speaking 🗣)
    for y in 14..50 {
        for x in 38..58 {
            let dx = x as f32 - 36.0;
            let dy = y as f32 - 31.0;
            let r = dx.hypot(dy);
            let angle_ok = dx > 0.0 && dy.abs() <= dx * 0.95;
            if angle_ok {
                for &wave_r in &[7.5f32, 13.0, 18.5] {
                    let dist = (r - wave_r).abs();
                    if dist < 1.6 {
                        let cov = ((1.6 - dist).clamp(0.0, 1.0) * 255.0) as u8;
                        set_px(&mut rgba, x, y, 255, 255, 255, cov);
                    }
                }
            }
        }
    }

    tao::window::Icon::from_rgba(rgba, S as u32, S as u32).ok()
}

fn languages_json() -> Value {
    json!([
        {"code": "ru", "name": "Русский"},
        {"code": "en", "name": "English"},
        {"code": "es", "name": "Español"},
        {"code": "de", "name": "Deutsch"},
        {"code": "fr", "name": "Français"},
        {"code": "it", "name": "Italiano"},
        {"code": "pt", "name": "Português"},
        {"code": "zh", "name": "中文 (Chinese)"},
        {"code": "ja", "name": "日本語 (Japanese)"},
        {"code": "ko", "name": "한국어 (Korean)"},
        {"code": "uk", "name": "Українська"},
        {"code": "tr", "name": "Türkçe"},
        {"code": "pl", "name": "Polski"},
        {"code": "ar", "name": "العربية"},
        {"code": "hi", "name": "हिन्दी"}
    ])
}

fn voices_json() -> Value {
    json!([
        {"id": "Aoede", "name": "Aoede (чистый женский)"},
        {"id": "Kore", "name": "Kore (чёткий женский)"},
        {"id": "Leda", "name": "Leda (мягкий женский)"},
        {"id": "Puck", "name": "Puck (живой мужской)"},
        {"id": "Charon", "name": "Charon (глубокий мужской)"},
        {"id": "Fenrir", "name": "Fenrir (уверенный мужской)"},
        {"id": "Orus", "name": "Orus (спокойный мужской)"},
        {"id": "", "name": "Авто (клон голоса говорящего)"}
    ])
}

fn main() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy: EventLoopProxy<UserEvent> = event_loop.create_proxy();

    let cfg_arc = Arc::new(Mutex::new(load_config()));
    let initial_cfg = cfg_arc.lock().unwrap().clone();
    policy::restore_if_stuck_on_virtual(initial_cfg.mic.input_device.as_deref(), initial_cfg.sys.output_device.as_deref());

    let app_icon = build_speaking_head_icon();
    let window = WindowBuilder::new()
        .with_title("VoiceGlass")
        .with_window_icon(app_icon.clone())
        .with_inner_size(LogicalSize::new(920.0, 580.0))
        .with_min_inner_size(LogicalSize::new(280.0, 300.0))
        .with_decorations(false)
        .with_transparent(false)
        .with_resizable(true)
        .with_always_on_top(initial_cfg.always_on_top)
        .build(&event_loop)
        .expect("Failed to create window");

    apply_opacity(&window, initial_cfg.opacity);

    let proxy_emit = proxy.clone();
    let emit = Arc::new(move |ev: &str, payload: Value| {
        let js = format!(
            "window.onVoiceGlassEvent && window.onVoiceGlassEvent({}, {});",
            serde_json::to_string(ev).unwrap_or_default(),
            serde_json::to_string(&payload).unwrap_or_else(|_| "{}".into())
        );
        let _ = proxy_emit.send_event(UserEvent::EvalJs(js));
    });

    let engine = Arc::new(EngineController::new(emit.clone()));
    let proxy_ipc = proxy.clone();
    let saved_defaults: Arc<Mutex<Option<policy::SavedDefaults>>> = Arc::new(Mutex::new(None));
    let archive_state: Arc<Mutex<Option<(tao::window::Window, wry::WebView)>>> = Arc::new(Mutex::new(None));
    let selected_call: Arc<Mutex<Option<CallRecord>>> = Arc::new(Mutex::new(None));

    let proxy_arch_emit = proxy.clone();
    let emit_arch = Arc::new(move |ev: &str, payload: Value| {
        let js = format!(
            "window.onArchiveEvent && window.onArchiveEvent({}, {});",
            serde_json::to_string(ev).unwrap_or_default(),
            serde_json::to_string(&payload).unwrap_or_else(|_| "{}".into())
        );
        let _ = proxy_arch_emit.send_event(UserEvent::EvalArchiveJs(js));
    });

    // Live setup-screen audio level preview (runs only when engine is idle)
    let preview_mic_lvl = Arc::new(Mutex::new(0.0f32));
    let preview_sys_lvl = Arc::new(Mutex::new(0.0f32));
    let preview_caps: Arc<Mutex<(Option<CaptureHandle>, Option<CaptureHandle>)>> =
        Arc::new(Mutex::new((None, None)));

    let start_preview = {
        let pm = preview_mic_lvl.clone();
        let ps = preview_sys_lvl.clone();
        let pc = preview_caps.clone();
        move |cfg: &AppConfig| {
            let mut guard = pc.lock().unwrap();
            guard.0 = None;
            guard.1 = None;
            let inv = list_audio_devices();
            let mic_dev = cfg.mic.input_device.clone().or(inv.default_mic);
            let sys_dev = cfg.sys.input_device.clone().or(inv.default_loopback);
            let (tx1, _rx1) = mpsc::channel(4);
            let (tx2, _rx2) = mpsc::channel(4);
            if let Ok(h1) = start_capture(mic_dev.as_deref(), false, Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)), pm.clone(), tx1) {
                guard.0 = Some(h1);
            }
            if let Ok(h2) = start_capture(sys_dev.as_deref(), true, Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)), ps.clone(), tx2) {
                guard.1 = Some(h2);
            }
        }
    };
    start_preview(&initial_cfg);

    let main_html = include_str!("../ui/index.html").replace("/*__I18N_JS__*/", include_str!("../ui/i18n.js"));
    let webview = WebViewBuilder::new()
        .with_transparent(false)
        .with_background_color((13, 13, 17, 255))
        .with_html(main_html)
        .with_ipc_handler(move |req| {
            let _ = proxy_ipc.send_event(UserEvent::IpcMsg(req.body().to_string()));
        })
        .build(&window)
        .expect("Failed to create WebView2");

    // Background level meter loop (streams live levels both in idle preview and active meeting)
    let eng_meter = engine.clone();
    let emit_meter = emit.clone();
    let pm_loop = preview_mic_lvl.clone();
    let ps_loop = preview_sys_lvl.clone();
    std::thread::spawn(move || loop {
        std::thread::sleep(std::time::Duration::from_millis(85));
        if eng_meter.is_running() {
            emit_meter("status", eng_meter.status_json());
        } else {
            let ml = *pm_loop.lock().unwrap();
            let sl = *ps_loop.lock().unwrap();
            emit_meter("preview_levels", json!({ "mic": ml, "sys": sl }));
        }
    });

    event_loop.run(move |event, el_target, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(UserEvent::EvalJs(js)) => {
                let _ = webview.evaluate_script(&js);
            }
            Event::UserEvent(UserEvent::EvalArchiveJs(js)) => {
                if let Some((_, ref awv)) = *archive_state.lock().unwrap() {
                    let _ = awv.evaluate_script(&js);
                }
            }
            Event::UserEvent(UserEvent::IpcMsg(raw)) => {
                if let Ok(msg) = serde_json::from_str::<Value>(&raw) {
                    let cmd = msg.get("cmd").and_then(|v| v.as_str()).unwrap_or("");
                    let req_id = msg.get("id").and_then(|v| v.as_u64());
                    let args = msg.get("args").cloned().unwrap_or(json!({}));
                    let mut reply: Option<Value> = None;

                    match cmd {
                        "init" => {
                            let c = cfg_arc.lock().unwrap().clone();
                            let devs = list_audio_devices();
                            let hist = load_history();
                            reply = Some(json!({
                                "config": c,
                                "devices": devs,
                                "history": hist,
                                "languages": languages_json(),
                                "voices": voices_json(),
                                "os": std::env::consts::OS
                            }));
                        }
                        "refresh_devices" => {
                            reply = Some(json!({ "devices": list_audio_devices(), "os": std::env::consts::OS }));
                        }
                        "delete_history" => {
                            let del_id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
                            let mut hist = load_history();
                            hist.retain(|h| h.id != del_id);
                            save_history(&hist);
                            reply = Some(json!({ "history": hist }));
                        }
                        "open_archive" => {
                            let call_id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
                            if let Some(rec) = load_history().into_iter().find(|h| h.id == call_id) {
                                *selected_call.lock().unwrap() = Some(rec.clone());
                                let mut guard = archive_state.lock().unwrap();
                                if let Some((_, ref awv)) = *guard {
                                    let js = format!("window.loadArchiveCall && window.loadArchiveCall({});", serde_json::to_string(&rec).unwrap_or_default());
                                    let _ = awv.evaluate_script(&js);
                                } else {
                                    let aw = WindowBuilder::new()
                                        .with_title("VoiceGlass · Архив")
                                        .with_window_icon(app_icon.clone())
                                        .with_inner_size(LogicalSize::new(390.0, 520.0))
                                        .with_min_inner_size(LogicalSize::new(280.0, 300.0))
                                        .with_decorations(false)
                                        .with_transparent(false)
                                        .with_resizable(true)
                                        .build(el_target)
                                        .expect("Archive window");
                                    apply_opacity(&aw, cfg_arc.lock().unwrap().opacity);
                                    let p_arch = proxy.clone();
                                    let arch_html = include_str!("../ui/archive.html").replace("/*__I18N_JS__*/", include_str!("../ui/i18n.js"));
                                    let awv = WebViewBuilder::new()
                                        .with_transparent(false)
                                        .with_background_color((13, 13, 17, 255))
                                        .with_html(arch_html)
                                        .with_ipc_handler(move |req| {
                                            let _ = p_arch.send_event(UserEvent::IpcMsg(req.body().to_string()));
                                        })
                                        .build(&aw)
                                        .expect("Archive webview");
                                    *guard = Some((aw, awv));
                                }
                            }
                            reply = Some(json!({ "ok": true }));
                        }
                        "archive_ready" => {
                            if let Some(ref rec) = *selected_call.lock().unwrap() {
                                if let Some((_, ref awv)) = *archive_state.lock().unwrap() {
                                    let lang = cfg_arc.lock().unwrap().ui_lang.clone();
                                    let js = format!(
                                        "window.setArchiveLang && window.setArchiveLang({}); window.loadArchiveCall && window.loadArchiveCall({});",
                                        serde_json::to_string(&lang).unwrap_or_default(),
                                        serde_json::to_string(rec).unwrap_or_default()
                                    );
                                    let _ = awv.evaluate_script(&js);
                                }
                            }
                        }
                        "archive_ask" => {
                            let tr = args.get("transcript").and_then(|v| v.as_str()).unwrap_or("").to_string();
                            let q = args.get("question").and_then(|v| v.as_str()).unwrap_or("").to_string();
                            let key = cfg_arc.lock().unwrap().api_keys.iter().find(|k| !k.trim().is_empty()).cloned().unwrap_or_default();
                            if !key.is_empty() {
                                ask_archive_ai(key, tr, q, emit_arch.clone());
                            }
                        }
                        "archive_drag" => {
                            if let Some((ref aw, _)) = *archive_state.lock().unwrap() {
                                let _ = aw.drag_window();
                            }
                        }
                        "archive_resize" => {
                            let edge = args.get("edge").and_then(|v| v.as_str()).unwrap_or("");
                            let dir = match edge {
                                "left" => Some(ResizeDirection::West),
                                "right" => Some(ResizeDirection::East),
                                "top" => Some(ResizeDirection::North),
                                "bottom" => Some(ResizeDirection::South),
                                "bottom-right" => Some(ResizeDirection::SouthEast),
                                _ => None,
                            };
                            if let (Some(d), Some((ref aw, _))) = (dir, &*archive_state.lock().unwrap()) {
                                let _ = aw.drag_resize_window(d);
                            }
                        }
                        "archive_close" => {
                            *archive_state.lock().unwrap() = None;
                        }
                        "save_settings" => {
                            if let Ok(new_cfg) = serde_json::from_value::<AppConfig>(args) {
                                save_config(&new_cfg);
                                *cfg_arc.lock().unwrap() = new_cfg.clone();
                                if !engine.is_running() {
                                    start_preview(&new_cfg);
                                }
                                reply = Some(serde_json::to_value(new_cfg).unwrap_or(json!({})));
                            }
                        }
                        "test_output" => {
                            let dev = args.get("device").and_then(|v| v.as_str());
                            match play_test_tone(dev) {
                                Ok(_) => reply = Some(json!({ "ok": true })),
                                Err(e) => {
                                    emit("error", json!({ "message": format!("Тест выхода: {e}") }));
                                    reply = Some(json!({ "ok": false }));
                                }
                            }
                        }
                        "start_engine" => {
                            {
                                let mut g = preview_caps.lock().unwrap();
                                g.0 = None;
                                g.1 = None;
                            }
                            std::thread::sleep(std::time::Duration::from_millis(80));
                            let mut c = cfg_arc.lock().unwrap().clone();
                            let inv = list_audio_devices();
                            if c.mic.input_device.is_none() {
                                c.mic.input_device = inv.default_mic.clone();
                            }
                            if c.mic.output_device.is_none() {
                                c.mic.output_device = inv.default_mic_out.clone();
                            }
                            if c.sys.input_device.is_none() {
                                c.sys.input_device = inv.default_loopback.clone();
                            }
                            if c.sys.output_device.is_none() {
                                c.sys.output_device = inv.default_out.clone();
                            }
                            if inv.has_virtual_cable && inv.has_second_cable {
                                *saved_defaults.lock().unwrap() = Some(policy::switch_to_virtual_defaults());
                            }
                            match engine.start(c) {
                                Ok(_) => reply = Some(json!({ "ok": true })),
                                Err(e) => {
                                    if let Some(sd) = saved_defaults.lock().unwrap().take() {
                                        let c2 = cfg_arc.lock().unwrap().clone();
                                        policy::restore_defaults(sd, c2.mic.input_device.as_deref(), c2.sys.output_device.as_deref());
                                    }
                                    emit("error", json!({ "message": e }));
                                    reply = Some(json!({ "ok": false }));
                                }
                            }
                        }
                        "stop_engine" => {
                            engine.stop();
                            let c = cfg_arc.lock().unwrap().clone();
                            if let Some(sd) = saved_defaults.lock().unwrap().take() {
                                policy::restore_defaults(sd, c.mic.input_device.as_deref(), c.sys.output_device.as_deref());
                            }
                            start_preview(&c);
                            reply = Some(json!({ "ok": true }));
                        }
                        "set_muted" => {
                            let ch = args.get("channel").and_then(|v| v.as_str()).unwrap_or("mic");
                            let muted = args.get("muted").and_then(|v| v.as_bool()).unwrap_or(false);
                            engine.set_muted(ch, muted);
                            reply = Some(json!({ "ok": true }));
                        }
                        "set_translate_voice" => {
                            let ch = args.get("channel").and_then(|v| v.as_str()).unwrap_or("mic");
                            let enabled = args.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
                            engine.set_translate_voice(ch, enabled);
                            reply = Some(json!({ "ok": true }));
                        }
                        "ask_copilot" => {
                            let prompt = args.get("prompt").and_then(|v| v.as_str()).unwrap_or("");
                            let ctx = args.get("context").and_then(|v| v.as_str()).unwrap_or("");
                            engine.ask_copilot(prompt, ctx);
                            reply = Some(json!({ "ok": true }));
                        }
                        "install_vbcable" => {
                            let emit_vb = emit.clone();
                            let _ = install_vbcable_async(move || {
                                emit_vb("devices_updated", json!({ "devices": list_audio_devices() }));
                            });
                            reply = Some(json!({ "ok": true }));
                        }
                        "set_opacity" => {
                            let val = args.get("opacity").and_then(|v| v.as_f64()).unwrap_or(0.88);
                            apply_opacity(&window, val);
                            reply = Some(json!({ "ok": true }));
                        }
                        "set_always_on_top" => {
                            let flag = args.get("flag").and_then(|v| v.as_bool()).unwrap_or(false);
                            window.set_always_on_top(flag);
                            reply = Some(json!({ "ok": true }));
                        }
                        "set_window_mode" => {
                            let mode = args.get("mode").and_then(|v| v.as_str()).unwrap_or("normal");
                            if window.is_maximized() {
                                window.set_maximized(false);
                            }
                            let pin = cfg_arc.lock().unwrap().always_on_top;
                            if mode == "meeting" {
                                window.set_inner_size(LogicalSize::new(390.0, 500.0));
                                window.set_always_on_top(true);
                            } else {
                                window.set_inner_size(LogicalSize::new(920.0, 580.0));
                                window.set_always_on_top(pin);
                            }
                            let op = cfg_arc.lock().unwrap().opacity;
                            apply_opacity(&window, op);
                            reply = Some(json!({ "ok": true }));
                        }
                        "start_drag" => {
                            let _ = window.drag_window();
                        }
                        "start_resize" => {
                            let edge = args.get("edge").and_then(|v| v.as_str()).unwrap_or("");
                            let dir = match edge {
                                "left" => Some(ResizeDirection::West),
                                "right" => Some(ResizeDirection::East),
                                "top" => Some(ResizeDirection::North),
                                "bottom" => Some(ResizeDirection::South),
                                "top-left" => Some(ResizeDirection::NorthWest),
                                "top-right" => Some(ResizeDirection::NorthEast),
                                "bottom-left" => Some(ResizeDirection::SouthWest),
                                "bottom-right" => Some(ResizeDirection::SouthEast),
                                _ => None,
                            };
                            if let Some(d) = dir {
                                let _ = window.drag_resize_window(d);
                            }
                        }
                        "toggle_maximize" => {
                            let next = !window.is_maximized();
                            window.set_maximized(next);
                            reply = Some(json!({ "maximized": next }));
                        }
                        "minimize" => window.set_minimized(true),
                        "close" => {
                            engine.stop();
                            if let Some(sd) = saved_defaults.lock().unwrap().take() {
                                let c2 = cfg_arc.lock().unwrap().clone();
                                policy::restore_defaults(sd, c2.mic.input_device.as_deref(), c2.sys.output_device.as_deref());
                            }
                            *control_flow = ControlFlow::Exit;
                        }
                        _ => {}
                    }

                    if let (Some(id), Some(data)) = (req_id, reply) {
                        let js = format!(
                            "window.__vgResolve && window.__vgResolve({id}, {});",
                            serde_json::to_string(&data).unwrap_or_else(|_| "null".into())
                        );
                        let _ = webview.evaluate_script(&js);
                    }
                }
            }
            Event::WindowEvent {
                window_id,
                event: WindowEvent::CloseRequested,
                ..
            } => {
                if window_id == window.id() {
                    engine.stop();
                    if let Some(sd) = saved_defaults.lock().unwrap().take() {
                        let c2 = cfg_arc.lock().unwrap().clone();
                        policy::restore_defaults(sd, c2.mic.input_device.as_deref(), c2.sys.output_device.as_deref());
                    }
                    *control_flow = ControlFlow::Exit;
                } else {
                    *archive_state.lock().unwrap() = None;
                }
            }
            _ => {}
        }
    });
}
