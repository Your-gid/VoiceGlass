# 🗣️ VoiceGlass

**Real-time, bidirectional AI voice translator & live meeting Copilot for voice calls — built in Rust for ultra-low latency, portability, and zero setup friction.**

VoiceGlass sits transparently between your microphone, your headphones, and any calling app (Zoom, Discord, Google Meet, Microsoft Teams, Telegram, WhatsApp, etc.). You speak in your native language and the other person hears a natural, real-time translated voice; when they reply, you hear their speech translated into your language — with **full-duplex overlap** (both sides can speak at the same time without cutting each other off).

---

## ✨ Key Features

- **Real-Time Bidirectional Speech Translation**
  - **Channel 1 (Your Voice → Call):** Captures your physical microphone (`16 kHz` PCM, `40 ms` chunks), translates via Gemini Live, and routes the synthesized voice (`24 kHz` PCM) into your virtual call microphone.
  - **Channel 2 (Call Audio → Headphones):** Captures incoming call audio via virtual loopback, translates it in real time, and plays it directly to your headphones with **no ducking** so overlapping speech is never lost.
- **Built-in Live AI Copilot (`gemini-4-live`)**
  - Dedicated WebSocket session that receives the live conversation transcript in real time.
  - Ask for suggested replies, summaries, or instant answers right inside the compact meeting window.
- **Call Archive & Post-Call AI Q&A**
  - Every finished call is automatically saved to your local call history.
  - Open any past call in a dedicated Archive window to review the transcript and ask Copilot follow-up questions.
- **15 Interface Languages (with RTL support)**
  - English, Русский, Español, Deutsch, Français, Italiano, Português, 中文, 日本語, 한국어, Українська, Türkçe, Polski, العربية (RTL), हिन्दी.
  - Includes translated voice descriptions (`Aoede`, `Kore`, `Leda`, `Puck`, `Charon`, `Fenrir`, `Orus`, and `Auto`).
- **Out-of-the-Box First-Run Setup Wizard**
  - Launches in English on first run:
    1. Pick your interface language (live preview across the entire UI).
    2. Automatic OS detection and one-click virtual audio driver setup for **Windows**, **macOS**, and **Linux**.
- **Automatic Default Audio Routing & Restoration**
  - Automatically switches system call defaults when a meeting starts and restores your physical microphone and headphones when the meeting ends or the app closes.
- **Portable & Lightweight**
  - Single native executable (`~4.5 MB` on Windows) using `tao` + `wry` (WebView2 / WebKit) and `cpal` (WASAPI / CoreAudio / ALSA-PulseAudio).
  - Config (`voiceglass_config.json`) and call history (`voiceglass_history.json`) are stored right next to the executable (with automatic fallback to `~/.config/VoiceGlass` if the binary folder is read-only).
- **Dual Gemini API Key Failover**
  - Configure a primary and backup Gemini API key for seamless continuity.

---

## 🔄 How Audio Routing Works

```text
┌────────────────────┐      16 kHz PCM       ┌──────────────────────────┐
│  Your Microphone   │ ────────────────────▶ │  VoiceGlass (Channel 1)  │
└────────────────────┘                       │  Gemini Live Translate   │
                                             └────────────┬─────────────┘
                                                          │ 24 kHz Translated Voice
                                                          ▼
┌────────────────────┐                       ┌──────────────────────────┐
│  Your Headphones   │ ◀──────────────────── │ Virtual Mic (Cable 1)    │
└─────────▲──────────┘   24 kHz Translated   │ → Used by Zoom/Discord   │
          │              Speech              └──────────────────────────┘
          │
┌─────────┴──────────┐      16 kHz PCM       ┌──────────────────────────┐
│ VoiceGlass (Ch. 2) │ ◀──────────────────── │ Virtual Loopback (Cbl 2) │
│ Gemini Live Trans. │                       │ ← Audio from Call App    │
└─────────┬──────────┘                       └──────────────────────────┘
          │
          ▼ Live Transcript Context
┌────────────────────────────────────────────┐
│  VoiceGlass Copilot (gemini-4-live)        │
└────────────────────────────────────────────┘
```

---

## 🖥️ Supported Platforms & Automatic Driver Setup

| Platform | Virtual Audio Drivers | First-Run Behavior |
| :--- | :--- | :--- |
| **Windows** | **VB-Audio Virtual Cable** + **Hi-Fi Cable** | Downloads both official packs in a hidden background PowerShell process and launches both installers simultaneously. |
| **macOS** | **BlackHole 2ch** + **BlackHole 16ch** | Installs both via Homebrew (`brew install --cask blackhole-2ch` & `blackhole-16ch`), or opens the official Existential Audio download page if Homebrew is not installed. |
| **Linux** | **PipeWire / PulseAudio Null Sinks** | Creates `voiceglass_mic_cable` and `voiceglass_sys_cable` instantly via `pactl load-module module-null-sink` and persists them in `~/.config/pulse/default.pa`. |

---

## 🚀 Quick Start (Windows Portable)

1. Download **`VoiceGlass-windows-x64.exe`** from [**Releases**](https://github.com/Your-gid/VoiceGlass/releases/latest) — no Rust, Python, or VC++ Redistributable required.
2. Run **`VoiceGlass-windows-x64.exe`**:
   - **Step 1:** Choose your preferred interface language.
   - **Step 2:** Click **Install Audio Driver** if the virtual audio devices are not yet present, then enter your **Gemini API Key** (you can get one from [Google AI Studio](https://aistudio.google.com/)).
   - **Step 3:** Click **Finish & Open VoiceGlass**.
3. Select the spoken/target languages for **My Voice** and **Speaker**, then click **Start**.
   - The window automatically shrinks into a compact always-on-top **Meeting Mode** with live subtitles and the **Copilot** input bar.

---

## 🛠️ Installing & Building on Linux and macOS

### Linux (Ubuntu / Debian / Fedora / Arch)

1. **Install system dependencies & Rust:**
   - **Ubuntu / Debian:**
     ```bash
     sudo apt-get update
     sudo apt-get install -y git build-essential pkg-config libwebkit2gtk-4.1-dev libgtk-3-dev libasound2-dev pulseaudio-utils
     ```
   - **Fedora:**
     ```bash
     sudo dnf install -y git gcc pkg-config webkit2gtk4.1-devel gtk3-devel alsa-lib-devel pulseaudio-utils
     ```
   - **Arch Linux:**
     ```bash
     sudo pacman -S --needed git base-devel pkgconf webkit2gtk-4.1 gtk3 alsa-lib libpulse
     ```
   - **Install Rust (if not installed):**
     ```bash
     curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
     source "$HOME/.cargo/env"
     ```

2. **Clone and build VoiceGlass:**
   ```bash
   git clone https://github.com/Your-gid/VoiceGlass.git
   cd VoiceGlass
   cargo build --release
   ./target/release/voiceglass
   ```
   On first launch, click **Install Audio Driver** in the setup wizard to automatically create the PipeWire/PulseAudio virtual sinks (`voiceglass_mic_cable` and `voiceglass_sys_cable`).

---

### macOS (Apple Silicon & Intel)

1. **Install Xcode Command Line Tools & Rust:**
   ```bash
   xcode-select --install
   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
   source "$HOME/.cargo/env"
   ```

2. **Clone and build VoiceGlass:**
   ```bash
   git clone https://github.com/Your-gid/VoiceGlass.git
   cd VoiceGlass
   cargo build --release
   ./target/release/voiceglass
   ```
   On first launch, click **Install Audio Driver** to install **BlackHole 2ch** and **BlackHole 16ch** via Homebrew (or download them from [existential.audio/blackhole](https://existential.audio/blackhole/) if Homebrew is not installed).

---

### Windows (Building from Source)

Requires [Rust](https://rustup.rs/) (MSVC toolchain) and WebView2 (pre-installed on Windows 10/11):
```powershell
git clone https://github.com/Your-gid/VoiceGlass.git
cd VoiceGlass
cargo build --release
.\target\release\voiceglass.exe
```

---

## ⚙️ Configuration & Privacy

- All audio streams and transcripts go **directly** from your machine to the official Google Gemini Live WebSocket API (`generativelanguage.googleapis.com`) using your own API key(s).
- No third-party relay servers, no telemetry, and no cloud storage.
- Settings (`voiceglass_config.json`) and call history (`voiceglass_history.json`) remain strictly local.

---

## 📄 License

This project is licensed under the [MIT License](LICENSE) — anyone is free to use, modify, and distribute the code for any purpose.

---

## 💖 Support

* **USDT (TRC-20):** TBqmrCobqw8tHewLGTSsdi5Nc47EuU3hmc
* **USDT (TON):** UQC2slsGHVN6LwnP5vlkO7kpXQew6MDmn-AbPNq9_wjdCmvM
