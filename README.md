# Lumen

A lightweight, native live wallpaper engine and manager for **Windows 11** written in Rust.

Lumen separates its **Direct3D 11 + Media Foundation renderer** (`lumen-renderer`) from its **Tauri 2 UI & tray controller** (`lumen-ui`). Wallpapers are **never** rendered inside a WebView: closing the UI window destroys the WebView2 process completely while `lumen-renderer` continues playing behind your desktop icons.

---

## Features

- **Windows 11 24H2+ / 26H2+ Native Layering:** Supports both Windows 11's raised `Progman`/`WorkerW` child architecture and classic Windows 10/11 `WorkerW` sibling layering, with Per-Monitor V2 DPI awareness.
- **Zero-Copy Hardware Video Playback:** Decodes H.264 MP4s on the GPU using Media Foundation (`IMFSourceReader`) + `IMFDXGIDeviceManager` shared with Direct3D 11 (`DXGI_FORMAT_NV12` → `R8_UNORM`/`R8G8_UNORM` pixel shader). Prefers the integrated GPU (`DXGI_GPU_PREFERENCE_MINIMUM_POWER`) on hybrid systems.
- **Real-Time HLSL Shader Wallpapers:** Compiles and runs custom `ps_5_0` HLSL pixel shaders directly on Direct3D 11 (includes `aurora_veil.hlsl`, `orbital_drift.hlsl`, and `liquid_prism.hlsl`).
- **Smart Auto-Pause:** Automatically suspends decoding and rendering when:
  - A fullscreen or maximized window covers the desktop (`EnumWindows` + `DWMWA_CLOAKED`),
  - The session is locked (`Win+L` / `WM_WTSSESSION_CHANGE`),
  - The display turns off (`GUID_CONSOLE_DISPLAY_STATE`), or
  - Running on battery power (optional, `GUID_ACDC_POWER_SOURCE`).
  Resumes smoothly from the exact timestamp without fast-forwarding.
- **Tauri 2 Desktop Manager:**
  - **Library:** Search (`Ctrl+K`), filter (`All`, `Video`, `Shader`, `Favourites`), apply, and manage wallpapers.
  - **Preview:** Live in-app preview with **Fit Mode** (`Fill`, `Fit`, `Stretch`, `Center`), **Speed** (`0.25x`–`2.00x`), and monitor readout.
  - **Import:** Drag-and-drop or browse `.mp4`, `.m4v`, `.mov`, and `.hlsl` files with Media Foundation / `D3DCompile` validation.
  - **Settings:** Start with Windows (`HKCU\...\Run`), FPS limit (`30`, `60`, `120`, `144`), fullscreen pause, battery pause, and data folder access.
  - **Performance:** Live CPU%, GPU memory (`Local`/`Shared`), RAM (`PrivateBytes`/`WorkingSet`), and pause reason telemetry.
- **Resilient Lifecycle:** Single-instance Win32 mutexes for both UI and renderer, automatic re-attachment on Explorer restarts (`TaskbarCreated`), display change handling (`WM_DISPLAYCHANGE`), and clean static wallpaper restoration on exit or console close.

---

## Architecture

```text
┌────────────────────────────────────┐
│  lumen-ui.exe (Tauri 2 + WebView2) │  ← WebView destroyed when closed to tray
│  System Tray · Library · Settings  │
└─────────────────┬──────────────────┘
                  │  Named Pipe (\\.\pipe\LumenRendererPipe)
                  ▼
┌────────────────────────────────────┐
│  lumen-renderer.exe (Native Rust)  │
│  Win32 Progman/WorkerW Attachment  │
│  Direct3D 11 + Media Foundation    │
│  Pause Monitor (Occlusion/Power)   │
└────────────────────────────────────┘
```

User preferences and the wallpaper library are persisted in `%APPDATA%\Lumen\` (`preferences.json` and `library.json`).

---

## Measured Benchmarks

Measured on **Windows 11 26H2 (Build 26300)**, **Intel Core i5 (13th Gen)**, **16 GB RAM**, rendering at **1920×1080** on **Intel(R) UHD Graphics**:

| Workload | Avg CPU | Private Bytes | GPU Local | Dropped Frames |
| :--- | :--- | :--- | :--- | :--- |
| **1080p30 H.264 MP4 (5 min, active)** | `0.454%` | `135.50–140.65 MB` | `85.37 MB` | `0 / 9,523` (`31` loops) |
| **HLSL Shader (`aurora_veil.hlsl`, 10s)** | `0.234%` | `47.44–48.39 MB` | `23.82 MB` | `0 / 297` |
| **1080p30 MP4 (paused on occlusion)** | `0.000%` | `136.34–136.51 MB` | `68.89 MB` | `0` |

---

## Building from Source

### Prerequisites
- **Windows 11** (or Windows 10 1903+)
- **Rust** (`stable-x86_64-pc-windows-msvc` toolchain)
- **Visual Studio 2022 Build Tools** with **Desktop development with C++** (`MSVC` + Windows 11 SDK)

### Build
```powershell
cargo +stable-x86_64-pc-windows-msvc build --release
```

Binaries are output to:
- `target\release\lumen-ui.exe`
- `target\release\lumen-renderer.exe`

### Install Locally (Per-User)
```powershell
powershell -ExecutionPolicy Bypass -File .\installer\install.ps1
```
This installs Lumen to `%LOCALAPPDATA%\Lumen`, creates a Start Menu shortcut, and registers an uninstaller (`installer\uninstall.ps1`) in Windows **Installed Apps**.

---

## Renderer CLI Usage

`lumen-renderer.exe` can also be run standalone from the command line:

```powershell
# Play a looping MP4 at 30 FPS cap with battery pause enabled
.\target\release\lumen-renderer.exe "C:\path\to\wallpaper.mp4" --fps 30 --pause-on-battery

# Run a custom HLSL pixel shader
.\target\release\lumen-renderer.exe .\shaders\aurora_veil.hlsl --fps 60
```

Available flags:
- `--video <path>` (or positional `<path>`): `.mp4` / `.m4v` / `.mov` / `.hlsl` file
- `--fps <n>`: FPS cap (default `30`)
- `--pause-on-battery`: Pause playback when on DC battery power
- `--no-occlusion-pause`: Disable fullscreen/maximized window pause
- `--duration <secs>`: Exit automatically after `<secs>` seconds (useful for benchmarking)

---

## Writing Custom HLSL Shaders

Lumen compiles `.hlsl` files as `ps_5_0` with entry point `ps_main`. Your shader receives a fullscreen triangle (`VSOut`) and the following constant buffer:

```hlsl
cbuffer Params : register(b0) {
    float u_time;        // Elapsed seconds
    float u_aspect;      // Viewport width / height
    float2 u_resolution; // Viewport size in pixels
};

struct VSOut {
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};

float4 ps_main(VSOut i) : SV_Target {
    return float4(i.uv, 0.5 + 0.5 * sin(u_time), 1.0);
}
```

See [shaders/aurora_veil.hlsl](shaders/aurora_veil.hlsl) for a complete example, and import your `.hlsl` file directly via the **Import** tab.

---

## Project Structure

```text
├── crates/lumen-renderer/   # Native Win32 + D3D11 + Media Foundation renderer
├── src-tauri/               # Tauri 2 UI backend, tray icon, preferences, pipe client
├── ui/                      # Frontend HTML/CSS/JS (Library, Preview, Import, Settings, Performance)
├── shaders/                 # Built-in HLSL pixel shader wallpapers
├── installer/               # Per-user Windows install & uninstall scripts
└── screens/                 # Reference Stitch UI designs
```

### `unsafe` Rust Policy
`unsafe` is strictly isolated to Win32, Direct3D 11, DXGI, Media Foundation, and Registry FFI calls, with every `unsafe` block documented by a `// SAFETY:` comment explaining its invariants.

---

## License

Licensed under the [MIT License](LICENSE).
