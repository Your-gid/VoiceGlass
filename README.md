# 🎚 VoiceGlass

**Real-time, bidirectional AI voice translator, live meeting Copilot, and unified teleprompter for voice calls — built in Rust for ultra-low latency, portability, stealth screen-sharing privacy, and zero setup friction.**

VoiceGlass sits transparently between your microphone, your headphones, and any calling app (Zoom, Discord, Google Meet, Microsoft Teams, Telegram, WhatsApp, etc.). You speak in your native language and the other person hears a natural, real-time translated voice; when they reply, you hear their speech translated into your language — with **full-duplex overlap**, **instant `<1 ms` raw passthrough**, **a unified live teleprompter**, **local semantic Legend/Resume recall**, **3-mode capture privacy (`Normal` / `Hidden` / `Clear`)**, and **global screenshot analysis**.

---

## ✨ Key Features

- **Real-Time Bidirectional Speech Translation (`gemini-4-live-translate`)**
  - **Channel 1 (Your Voice → Call):** Captures your physical microphone (`16 kHz` PCM, `20 ms` chunks), translates via Gemini Live with ultra-responsive VAD (`80 ms` silence threshold, `30 ms` prefix padding) and dedicated WebSocket writer task, and routes the synthesized voice (`24 kHz` PCM, smooth `1.12x` catch-up) into your virtual call microphone.
  - **Channel 2 (Call Audio → Headphones):** Captures incoming call audio via virtual loopback, translates it in real time, and plays it directly to your headphones with **no ducking** so overlapping speech is never lost.
- **Immediate Startup Audio Routing & Idle Passthrough**
  - Automatically switches Windows default call/communication audio devices to virtual cables (`CABLE Output` / `Hi-Fi Cable Input`) **immediately on app launch** (not just when a call starts) and runs `<1 ms` raw audio passthrough in idle preview so your mic and headphones work seamlessly before and between calls.
  - Automatically restores your physical microphone and headphones when the app closes.
- **Unified Live Teleprompter Window (Under-Webcam)**
  - A compact, borderless, auto-scrolling teleprompter window positioned right under your webcam (never shown in the Windows taskbar):
    - **Green text:** Live B1–B2 conversational suggested answers to the other speaker's questions.
    - **White text:** Real-time continuation of your own speech — if you are reading the prompt aloud, it picks up seamlessly from the exact end without repeating already-spoken lines; if you switch topics, it pivots with you.
  - Automatically closes when a call ends and stays out of the way in the main menu.
- **Local Semantic / Vector Search + Legend / Resume Context (PDF, DOCX, TXT, MD, JSON, CSV, HTML, XML)**
  - Upload your personal legend, resume, or reference document directly in **Settings** (with one-click clear `✕`).
  - **100% Native Pure-Rust Extraction:** Uses `pdf-extract` for PDFs and `zip` + XML parsing for DOCX — no Python or external tools required inside the single `.exe`.
  - **Local Hybrid Recall (`< 0.1 ms`):** Stores up to `60,000` characters locally in `voiceglass_config.json` and retrieves the core profile header plus the most relevant sections via local vector/keyword similarity for both live calls and long multi-session conversations.
  - **Strict Experience Grounding:** Distinguishes documented personal experience in your Legend/Resume from general technical discussion so prompts never invent fake job history.
- **3-Mode Capture & Screen-Sharing Privacy (`Normal` / `Hidden` / `Clear`)**
  - **Normal Mode:** Standard visible window across all screens and screen captures.
  - **Hidden Mode:** Excludes all VoiceGlass windows (main window, teleprompter, archive) from screen capture (`WDA_EXCLUDEFROMCAPTURE`), removes them from the Windows taskbar, and hides cleanly to the system tray (`🎚`) on minimize.
  - **Clear Mode:** Displays a synchronized clean translator-only mirror window (`clear_mirror.html`) to screen capture / screen sharing — showing only live transcription, translation toggles, settings, and call history **without** Copilot, auto-hints, teleprompter, legend, or capture-mode UI — while you keep full Copilot and teleprompter controls on your physical screen.
- **Redesigned Compact Meeting Mode & Under-Webcam Layout**
  - Automatically positions the Meeting Mode window at the top of the screen under your webcam (`56%` width, `680–1040 px`; `2/3` to the right of screen center, `1/3` to the left) so your gaze stays natural.
  - Maximized chat area from the very top edge, with a compact two-row bottom dock:
    - **Row 1:** Short Copilot input → status pills (`Mic`, `Audio`, `Copilot`) + `Mic` mute + `Off` button (also serves as the window drag handle) → **GPU-accelerated 7-dot recording equalizer pill** (`transform: scaleY`, zero layout lag) → `✦` quick-guide button.
    - **Row 2:** `My translation`, `Speaker translation`, and `Auto-hints` toggles.
  - **Deferred User Bubble:** While you speak, your speech animates cleanly in the bottom equalizer pill; your full transcript appears in the chat as a single clean bubble once the other speaker begins speaking (or on click / call end).
- **Smart Auto-Scroll**
  - Incoming dialogue will **not** yank your scroll position away while you are reading above. Normal auto-scroll resumes automatically once you scroll down to the bottom.
- **Independent Per-Channel Translation / Raw Passthrough Toggles**
  - **My translation**, **Speaker translation**, and **Auto-hints** all start OFF by default when a call begins so you can enable each on demand.
  - Turning a translation toggle OFF routes **raw untranslated audio (`< 1 ms` direct passthrough inside `start_capture`)** while **preserving live transcription** in the chat window in the speaker's original language.
- **Strategic Live Copilot (`✦` Quick Guide & Chat)**
  - Dedicated `gemini-4-live` session with full real-time dialogue context (`[User]` vs `[OtherSpeaker]`) and your **Legend / Resume** snippet.
  - Press **`✦`** (quick guide) to get immediate coaching on how to steer the conversation or what follow-up question to ask, or type any direct question.
  - Renders rich formatted responses including **fenced code blocks** and inline code.
- **Global Screenshot Analysis (`Ctrl+H`)**
  - Press **`Ctrl+H`** anywhere during a call to capture your full screen **excluding the VoiceGlass window itself** (`WDA_EXCLUDEFROMCAPTURE` on Windows), and automatically send it to Copilot with your customizable prompt from Settings.
- **Call Archive, Continuation & Post-Call AI Q&A**
  - Every finished call is automatically saved locally (`voiceglass_history.json`) without artificial turn limits.
  - Reopen any past call in the dedicated Archive window for **AI Q&A**, or click **Continue Call** to resume a new meeting with the full prior conversation context and save new turns back into the same call record (ideal for multi-stage interviews).
- **Hot-Swap Audio Device Discovery**
  - Newly connected headphones or microphones appear automatically in the device dropdowns without restarting the app.
- **15 Interface Languages (with RTL support)**
  - English, Русский, Español, Deutsch, Français, Italiano, Português, 中文, 日本語, 한국어, Українська, Türkçe, Polski, العربية (RTL), हिन्दी.
- **Out-of-the-Box First-Run Setup Wizard**
  - Launches in English on first run: pick your language, then one-click virtual audio driver setup for **Windows**, **macOS**, and **Linux**.
- **Dual Gemini API Key Failover**
  - Configure a primary and backup Gemini API key for seamless continuity.

---

## ⌨️ Global Shortcuts

| Shortcut | Action |
| :--- | :--- |
| **`Ctrl+H`** | Capture full screen (excluding VoiceGlass) and send to Copilot with your configured screenshot prompt |
| **`Ctrl+Shift+Space`** | Toggle Always-on-Top (`pinned` / `unpinned`) for the VoiceGlass window |

---

## 🔄 How Audio & AI Routing Works

```text
┌────────────────────┐      16 kHz PCM       ┌──────────────────────────┐
│  Your Microphone   │ ────────────────────▶ │  VoiceGlass (Channel 1)  │
└────────────────────┘   (20 ms chunks)      │  Gemini Live Translate   │
                                             └────────────┬─────────────┘
                                                          │ 24 kHz Translated Voice
                                                          │ (or <1 ms Raw Passthrough)
                                                          ▼
┌────────────────────┐                       ┌──────────────────────────┐
│  Your Headphones   │ ◀──────────────────── │ Virtual Mic (Cable 1)    │
└─────────▲──────────┘   24 kHz Translated   │ → Used by Zoom/Discord   │
          │              or Raw Passthrough  └──────────────────────────┘
          │
┌─────────┴──────────┐      16 kHz PCM       ┌──────────────────────────┐
│ VoiceGlass (Ch. 2) │ ◀──────────────────── │ Virtual Loopback (Cbl 2) │
│ Gemini Live Trans. │   (20 ms chunks)      │ ← Audio from Call App    │
└─────────┬──────────┘                       └──────────────────────────┘
          │
          ├──▶ Live Transcript + Legend Recall ──▶ Strategic Copilot (WS #3: gemini-4-live)
          │
          └──▶ Speaker + User Turns + Context ───▶ Unified Teleprompter & Auto-Hints (WS #4: gemini-4-live)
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
   - **Step 3:** *(Optional)* In **Settings**, upload your **Legend / Resume** file (`.pdf`, `.docx`, `.txt`, `.md`, `.json`, etc.) so the teleprompter, Auto-hints, and Copilot ground their answers in your real experience.
3. Select the spoken/target languages for **My Voice** and **Speaker**, choose your capture privacy mode (`Normal`, `Hidden`, or `Clear`), and click **Start**.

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

- All audio streams, screenshots (`Ctrl+H`), and transcripts go **directly** from your machine to the official Google Gemini Live WebSocket API (`generativelanguage.googleapis.com`) using your own API key(s).
- Your API keys (`voiceglass_config.json`), Legend/Resume context, and Call History (`voiceglass_history.json`) are stored **strictly locally** and ignored by `.gitignore` — never committed or sent to any third-party server.
- No third-party relay servers, no telemetry, and no cloud storage.

---

## 📄 License

This project is licensed under the [MIT License](LICENSE) — anyone is free to use, modify, and distribute the code for any purpose.

---

## 💖 Support

* **USDT (TRC-20):** TBqmrCobqw8tHewLGTSsdi5Nc47EuU3hmc
* **USDT (TON):** UQC2slsGHVN6LwnP5vlkO7kpXQew6MDmn-AbPNq9_wjdCmvM
