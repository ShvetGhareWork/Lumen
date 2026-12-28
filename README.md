# Lumen

**A native, ultra-lightweight live wallpaper engine for Windows 11 written in Rust.**

Lumen pairs a pure **Win32 + Direct3D 11 + Media Foundation** renderer (`lumen-renderer`) with an on-demand **Tauri 2** control UI (`lumen-ui`). Wallpapers are **never** rendered inside a browser or WebView: when you close the window to the system tray, the WebView2 process is destroyed completely while `lumen-renderer` keeps playing behind your desktop icons at **~0.45% CPU**.

![Lumen Wallpaper Library](docs/lumen-library.jpg)

---

## Why Lumen Is Different

Most live wallpaper apps either keep a Chromium/WebView process alive in the background (hundreds of MB of RAM and extra IPC/compositor overhead) or route decoded video frames through CPU memory. Lumen is built from the ground up for minimal overhead:

| Design Choice | What Lumen Does | Why It Matters |
| :--- | :--- | :--- |
| **Zero-WebView Background** | Closing `lumen-ui` destroys the WebView2 window; only the ~5 MB tray host and native renderer stay alive. | No idle browser memory or JS timers running behind your games. |
| **Zero-CPU-Copy Video Pipeline** | Media Foundation (`IMFSourceReader`) shares the D3D11 device via `IMFDXGIDeviceManager` and outputs `DXGI_FORMAT_NV12` GPU textures directly to a D3D11 `ps_5_0` pixel shader. | Decoded frames never touch system RAM on the CPU side; `0` dropped frames across 5+ minutes of 1080p30 playback. |
| **iGPU-First Adapter Selection** | Uses `IDXGIFactory6::EnumAdapterByGpuPreference` (`DXGI_GPU_PREFERENCE_MINIMUM_POWER`) to run on the integrated GPU on hybrid laptops. | Keeps your discrete RTX/Radeon GPU asleep on battery and free for games. |
| **Windows 11 24H2+ / 26H2+ Native** | Detects both Windows 11's raised `Progman`/`WorkerW` child hierarchy and classic `WorkerW` sibling layering, with Per-Monitor V2 DPI awareness. | Renders crisp at native physical resolution behind desktop icons on the latest Windows 11 builds. |
| **Instant Auto-Pause** | Suspends decoding and rendering on fullscreen/maximized windows, lock screen (`Win+L`), display off, and optionally battery power; resumes without fast-forwarding. | **0.000% CPU** and **0.00% GPU Video Decode** while you work or game. |

---

## Measured & Reproducible Benchmarks

All numbers below were measured directly on **Windows 11 26H2 (Build 26300)**, **Intel Core i5 (13th Gen)**, **16 GB RAM**, **Intel(R) UHD Graphics** at **1920×1080** physical resolution (`30 FPS` cap):

| Workload | Avg CPU | Private Bytes | Working Set | GPU Local | Dropped Frames |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **1080p30 H.264 MP4 (5 min, active)** | **`0.454%`** | `135.50–140.65 MB` | `141.12–144.82 MB` | `85.37 MB` | **`0 / 9,523`** (`31` loops) |
| **HLSL Shader (`aurora_veil.hlsl`, 10s)** | **`0.234%`** | `47.44–48.39 MB` | `51.51–55.04 MB` | `23.82 MB` | **`0 / 297`** |
| **1080p30 MP4 (paused on occlusion)** | **`0.000%`** | `136.34–136.51 MB` | `150.06–150.12 MB` | `68.89 MB` | `0` |

> **Note on Intel UMA memory:** On integrated GPUs (`Intel(R) UHD Graphics`), DXVA2/D3D11 decode reference surfaces and swap-chain buffers (`~69–85 MB` `GPU Local`) live in unified system memory and are counted inside the process's `PrivateBytes`. For HLSL shader wallpapers (no video decoder pool), total `PrivateBytes` is **`~48 MB`**.

### Reproduce These Numbers Yourself
`lumen-renderer.exe` includes built-in `GetProcessTimes`, `GetProcessMemoryInfo`, and `IDXGIAdapter3::QueryVideoMemoryInfo` telemetry:

```powershell
# 1. Benchmark a 1080p30 H.264 MP4 for 5 minutes (300s)
.\target\release\lumen-renderer.exe "C:\path\to\1080p30.mp4" --no-occlusion-pause --duration 300

# 2. Benchmark an HLSL shader for 10 seconds
.\target\release\lumen-renderer.exe .\shaders\aurora_veil.hlsl --no-occlusion-pause --duration 10

# 3. Verify paused CPU = 0.000% with a maximized window open
.\target\release\lumen-renderer.exe "C:\path\to\1080p30.mp4" --duration 10
```

Actual raw output from the 5-minute 1080p30 run:
```text
[Lumen] GPU Adapter: Intel(R) UHD Graphics (Vendor=0x8086, Device=0x46A3, DedicatedVRAM=128 MB, SharedSys=8035 MB)
[Lumen] Hardware decoding active: true | Decoder MFT: Hardware DXVA2/D3D11 Decoder MFT
[Lumen] Summary (317.4s): AvgCPU = 0.454%, StartWS = 141.12 MB, EndWS = 144.82 MB, StartPriv = 135.50 MB, EndPriv = 138.38 MB, GpuLocal = 85.37 MB, GpuShared = 0.00 MB, Presented = 9523, Dropped = 0, DupLoopPts = 0, Loops = 31
```

---

## Features

- **Library:** Search (`Ctrl+K`), filter (`All`, `Video`, `Shader`, `Favourites`), real video frame thumbnails, and live procedural shader thumbnails.
- **Preview:** In-app video & live shader preview with **Fit Mode** (`Fill`, `Fit`, `Stretch`, `Center`), **Playback Speed** (`0.25x`–`2.00x`), and target monitor info.
- **Import:** Drag-and-drop or browse `.mp4`, `.m4v`, `.mov`, and `.hlsl` files with Media Foundation / `D3DCompile` validation.
- **Settings:** Start with Windows (`HKCU\...\Run`), FPS cap (`30`, `60`, `120`, `144`), fullscreen/maximized pause, battery pause, and data folder access.
- **Performance:** Real-time CPU% sparkline, GPU memory (`Local`/`Shared`), RAM (`PrivateBytes`/`WorkingSet`), and pause reason diagnostics.
- **Resilient Lifecycle:** Single-instance Win32 mutexes for both UI and renderer, automatic re-attachment on Explorer restarts (`TaskbarCreated`), display change handling (`WM_DISPLAYCHANGE`), and clean static wallpaper restoration on exit.

---

## Where to Get Wallpapers

Lumen plays any hardware-decodable **H.264 `.mp4`** (muted, looping) and any **`ps_5_0` `.hlsl` pixel shader**:

1. **Free High-Res Video Loops:** Download `.mp4` loops from [Pexels Videos](https://www.pexels.com/videos/), [Pixabay Videos](https://pixabay.com/videos/), or [MotionBGs](https://motionbgs.com/) and drop them into Lumen's **Import** tab.
2. **Convert Any Video for Zero-CPU Hardware Decode:** If a downloaded video uses VP9, AV1, or 10-bit HEVC and fails to open, transcode it to 8-bit H.264 `yuv420p` (stripped of audio) with `ffmpeg`:
   ```powershell
   ffmpeg -i input.mp4 -c:v libx264 -pix_fmt yuv420p -profile:v high -crf 18 -an wallpaper_h264.mp4
   ```
3. **Custom HLSL Shaders:** Port any Shadertoy-style fragment shader to `ps_main` using `u_time`, `u_aspect`, and `u_resolution` (see [shaders/aurora_veil.hlsl](shaders/aurora_veil.hlsl)) and drop the `.hlsl` file into **Import**.

---

## Architecture

```text
┌────────────────────────────────────┐
│  lumen-ui.exe (Tauri 2 + WebView2) │  ← WebView2 destroyed when closed to tray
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

Preferences and the wallpaper library are stored in `%APPDATA%\Lumen\` (`preferences.json` and `library.json`).

---

## Building from Source

### Prerequisites
- **Windows 11** (or Windows 10 1903+)
- **Rust** (`stable-x86_64-pc-windows-msvc` toolchain)
- **Visual Studio 2022 Build Tools** with **Desktop development with C++** (`MSVC` + Windows 11 SDK)

### Build & Install
```powershell
# Build both lumen-ui.exe and lumen-renderer.exe
cargo +stable-x86_64-pc-windows-msvc build --release

# Optional: install per-user to %LOCALAPPDATA%\Lumen with Start Menu shortcut
powershell -ExecutionPolicy Bypass -File .\installer\install.ps1
```

---

## Project Structure

```text
├── crates/lumen-renderer/   # Native Win32 + D3D11 + Media Foundation renderer
├── src-tauri/               # Tauri 2 UI backend, tray icon, preferences, pipe client
├── ui/                      # Frontend HTML/CSS/JS (Library, Preview, Import, Settings, Performance)
├── shaders/                 # Built-in HLSL pixel shader wallpapers
├── installer/               # Per-user Windows install & uninstall scripts
├── docs/                    # Screenshots for documentation
└── screens/                 # Reference Stitch UI designs
```

### `unsafe` Rust Policy
`unsafe` is strictly isolated to Win32, Direct3D 11, DXGI, Media Foundation, and Registry FFI boundaries, with every `unsafe` block documented by a `// SAFETY:` comment explaining its invariants.

---

## License

Licensed under the [MIT License](LICENSE).
