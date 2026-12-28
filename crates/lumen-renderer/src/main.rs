mod desktop;
mod pause;
mod pipe;
mod renderer;
mod video;

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows::core::{w, Result};
use windows::Win32::Foundation::{BOOL, ERROR_ALREADY_EXISTS, FILETIME, GetLastError, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::Console::{
    SetConsoleCtrlHandler, CTRL_CLOSE_EVENT, CTRL_C_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, GetCurrentThreadId, GetProcessTimes,
};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
    MsgWaitForMultipleObjects, PeekMessageW, PostQuitMessage, PostThreadMessageW, RegisterClassW,
    RegisterWindowMessageW, TranslateMessage, CS_HREDRAW, CS_VREDRAW, MSG, PM_REMOVE, QS_ALLINPUT,
    WM_DESTROY, WM_DISPLAYCHANGE, WM_POWERBROADCAST, WM_QUIT, WM_WTSSESSION_CHANGE, WNDCLASSW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
};

use desktop::{
    attach_to_desktop, attach_to_desktop_rect, enumerate_monitors, find_desktop_host,
    get_current_wallpaper_path, restore_normal_wallpaper, MonitorInfo,
};
use pause::{PauseMonitor, PauseReasons};
use pipe::{
    start_pipe_server, MonitorStatus, PipeRequest, PipeResponse, RendererStatus, WM_PIPE_CMD,
};
use renderer::{D3D11Renderer, FitMode};
use video::VideoDecoder;

static RUNNING: AtomicBool = AtomicBool::new(true);
static CLEANUP_DONE: AtomicBool = AtomicBool::new(false);
static MAIN_THREAD_ID: AtomicU32 = AtomicU32::new(0);
static TASKBAR_CREATED_MSG: AtomicU32 = AtomicU32::new(0);
static NEEDS_REATTACH: AtomicBool = AtomicBool::new(false);
static NEEDS_RESIZE: AtomicBool = AtomicBool::new(false);

thread_local! {
    static PAUSE_MON: RefCell<Option<PauseMonitor>> = const { RefCell::new(None) };
}

fn main() {
    if let Err(err) = run() {
        eprintln!("lumen-renderer error: {err:?}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    // Enforce single renderer instance via a named Win32 mutex.
    // SAFETY: CreateMutexW with a static UTF-16 name is safe; handle lives for process lifetime.
    let _instance_mutex = unsafe { CreateMutexW(None, false, w!("Local\\LumenRendererSingleInstance"))? };
    // SAFETY: GetLastError reads thread-local Win32 error immediately after CreateMutexW.
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        eprintln!("[Lumen] Another lumen-renderer instance is already running. Exiting.");
        std::process::exit(1);
    }

    // Enable Per-Monitor V2 DPI awareness before any Win32 window or rect queries so
    // GetClientRect and the DXGI swap chain use the monitor's physical pixel resolution.
    // SAFETY: SetProcessDpiAwarenessContext is called once at startup before any windows exist.
    let dpi_ok = unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).is_ok()
    };
    println!("[Lumen] Per-Monitor V2 DPI awareness enabled: {dpi_ok}");

    let cli = parse_cli_args();
    let duration_limit = cli.duration;

    // Save current static wallpaper path so we can restore it cleanly on exit.
    let saved_wallpaper = get_current_wallpaper_path();

    // Record main thread ID for Ctrl+C -> WM_QUIT wakeup.
    // SAFETY: GetCurrentThreadId has no preconditions.
    MAIN_THREAD_ID.store(unsafe { GetCurrentThreadId() }, Ordering::SeqCst);

    // SAFETY: ctrl_handler has the required Win32 signature and only writes atomics / posts WM_QUIT.
    unsafe {
        let _ = SetConsoleCtrlHandler(Some(ctrl_handler), true);
    }

    // Register Explorer's TaskbarCreated broadcast so we can re-attach if explorer.exe restarts.
    // SAFETY: Static UTF-16 literal "TaskbarCreated".
    let taskbar_msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    TASKBAR_CREATED_MSG.store(taskbar_msg, Ordering::SeqCst);

    let pipe_rx = start_pipe_server(MAIN_THREAD_ID.load(Ordering::Acquire));
    println!("[Lumen] Named pipe server listening at {}", pipe::PIPE_NAME_STR);

    let mut host = find_desktop_host()?;
    println!(
        "[Lumen] Desktop host found: mode={:?}, progman=0x{:X}, parent=0x{:X}, defview=0x{:X}, size={}x{}",
        host.mode,
        host.progman.0 as usize,
        host.target_parent.0 as usize,
        host.defview.0 as usize,
        host.width,
        host.height
    );

    // SAFETY: GetModuleHandleW(None) returns the current executable's HINSTANCE.
    let hinstance = unsafe { GetModuleHandleW(None)? };
    let class_name = w!("LumenWallpaperWindow");

    let wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinstance.into(),
        lpszClassName: class_name,
        ..Default::default()
    };

    // SAFETY: wc is a valid WNDCLASSW with a static class name and valid wnd_proc.
    unsafe {
        RegisterClassW(&wc);
    }

    // Create a borderless, non-activating, click-through popup window, then parent it to the desktop host.
    // SAFETY: Standard CreateWindowExW call with valid class name and hinstance.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT,
            class_name,
            w!("Lumen Renderer"),
            WS_POPUP,
            0,
            0,
            host.width,
            host.height,
            None,
            None,
            hinstance,
            None,
        )?
    };

    let mut gfx = match D3D11Renderer::new(hwnd, host.width as u32, host.height as u32) {
        Ok(g) => g,
        Err(e) => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            restore_normal_wallpaper(&saved_wallpaper, host.progman);
            CLEANUP_DONE.store(true, Ordering::Release);
            return Err(e);
        }
    };
    println!("[Lumen] GPU Adapter: {}", gfx.adapter_name);

    let mut monitors: Vec<MonitorInfo> = enumerate_monitors();
    if monitors.is_empty() {
        monitors.push(MonitorInfo {
            index: 0,
            name: "Display 1".into(),
            is_primary: true,
            screen_rect: RECT {
                left: 0,
                top: 0,
                right: host.width,
                bottom: host.height,
            },
            rel_x: 0,
            rel_y: 0,
            width: host.width,
            height: host.height,
        });
    }
    let primary_mon = monitors[0].clone();
    println!(
        "[Lumen] Monitors detected ({}): {}",
        monitors.len(),
        monitors
            .iter()
            .map(|m| format!(
                "#{} {} ({}x{} primary={})",
                m.index + 1,
                m.name,
                m.width,
                m.height,
                m.is_primary
            ))
            .collect::<Vec<_>>()
            .join(", ")
    );

    let mut is_shader_mode = false;
    let mut video_decoder = if let Some(wp_path) = &cli.video_path {
        let is_hlsl = wp_path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("hlsl"))
            .unwrap_or(false);
        if is_hlsl {
            match std::fs::read_to_string(wp_path)
                .map_err(|e| e.to_string())
                .and_then(|src| gfx.load_custom_shader(&src))
            {
                Ok(()) => {
                    is_shader_mode = true;
                    println!("[Lumen] HLSL shader loaded: {}", wp_path.display());
                    None
                }
                Err(msg) => {
                    eprintln!("[Lumen] ERROR: {msg}");
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                    restore_normal_wallpaper(&saved_wallpaper, host.progman);
                    CLEANUP_DONE.store(true, Ordering::Release);
                    std::process::exit(1);
                }
            }
        } else {
            match VideoDecoder::open(wp_path, gfx.device()) {
                Ok(dec) => {
                    println!(
                        "[Lumen] Video opened: {} ({}x{} @ {:.2} fps, muted)",
                        wp_path.display(),
                        dec.width,
                        dec.height,
                        dec.fps
                    );
                    println!(
                        "[Lumen] Hardware decoding active: {} | Decoder MFT: {}",
                        dec.hardware_active, dec.decoder_name
                    );
                    Some(dec)
                }
                Err(msg) => {
                    eprintln!("[Lumen] ERROR: {msg}");
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                    restore_normal_wallpaper(&saved_wallpaper, host.progman);
                    CLEANUP_DONE.store(true, Ordering::Release);
                    std::process::exit(1);
                }
            }
        }
    } else {
        println!("[Lumen] No wallpaper path provided; running Phase 1 ambient shader mode.");
        None
    };

    attach_to_desktop_rect(
        hwnd,
        &host,
        primary_mon.rel_x,
        primary_mon.rel_y,
        primary_mon.width,
        primary_mon.height,
    )?;
    let _ = gfx.resize(primary_mon.width as u32, primary_mon.height as u32);
    println!(
        "[Lumen] Attached native window 0x{:X} behind desktop icons at ({}, {}, {}x{}).",
        hwnd.0 as usize,
        primary_mon.rel_x,
        primary_mon.rel_y,
        primary_mon.width,
        primary_mon.height
    );
    println!(
        "[Lumen] Direct3D 11 swap chain initialized at physical resolution {}x{} (FPS cap={}, pause_on_battery={}). Press Ctrl+C or close window to exit.",
        primary_mon.width, primary_mon.height, cli.max_fps, cli.pause_on_battery
    );

    // Initialize Phase 3 pause monitor (fullscreen/maximized occlusion, lock screen, display off, battery).
    PAUSE_MON.with(|cell| {
        *cell.borrow_mut() = Some(PauseMonitor::new(hwnd, cli.pause_on_battery));
    });

    let monitor_rect = primary_mon.screen_rect;

    let logical_cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let start = Instant::now();
    let (start_ws_mb, start_priv_mb) = memory_metrics_mb().unwrap_or((0.0, 0.0));
    let (start_gpu_local, start_gpu_shared) = gfx.query_gpu_memory_mb().unwrap_or((0.0, 0.0));
    println!(
        "[Lumen] Start Mem: WorkingSet = {start_ws_mb:.2} MB, PrivateBytes = {start_priv_mb:.2} MB, GPU Local = {start_gpu_local:.2} MB, GPU Shared = {start_gpu_shared:.2} MB"
    );

    let start_cpu_100ns = process_cpu_time_100ns().unwrap_or(0);
    let mut cpu_window_start = Instant::now();
    let mut cpu_window_start_100ns = start_cpu_100ns;
    let mut last_interval_log = Instant::now();
    let mut last_interval_cpu_100ns = start_cpu_100ns;

    let mut loop_start = Instant::now();
    let mut first_pts_100ns: Option<i64> = None;
    let mut last_frame_target: Option<Instant> = None;
    let mut prev_pts_100ns: Option<i64> = None;
    let mut duplicate_loop_frames: u64 = 0;

    let mut current_video_path: Option<PathBuf> = cli.video_path.clone();
    let mut current_fps_cap: u32 = cli.max_fps;
    let mut current_pause_on_battery: bool = cli.pause_on_battery;
    let mut current_pause_on_occlusion: bool = !cli.no_occlusion_pause;
    let mut current_fit_mode: FitMode = FitMode::Fill;
    let mut current_speed: f32 = 1.0;
    let mut manual_paused: bool = false;
    let mut latest_cpu_pct: f64 = 0.0;
    let mut last_quick_cpu_time = Instant::now();
    let mut last_quick_cpu_100ns = start_cpu_100ns;

    let mut min_present_interval = Duration::from_secs_f64(1.0 / current_fps_cap.max(1) as f64);
    let mut last_present_time: Option<Instant> = None;

    let mut presented_frames: u64 = 0;
    let mut dropped_frames: u64 = 0;
    let mut loop_count: u64 = 0;
    let _frame_budget = min_present_interval;

    let mut last_occlusion_check = Instant::now() - Duration::from_secs(1);
    let mut was_paused = false;
    let mut prev_reasons = PauseReasons::default();
    let mut pause_started: Option<Instant> = None;

    while RUNNING.load(Ordering::Acquire) {
        if let Some(limit) = duration_limit {
            if start.elapsed() >= limit {
                break;
            }
        }

        let frame_start = Instant::now();
        pump_messages(&mut host, hwnd, &mut gfx);
        if !RUNNING.load(Ordering::Acquire) {
            break;
        }

        // Process any incoming Named Pipe commands from lumen-ui.
        while let Ok(pending) = pipe_rx.try_recv() {
            let reply = match pending.req {
                PipeRequest::LoadVideo {
                    path,
                    fit_mode,
                    speed,
                } => {
                    let p = PathBuf::from(&path);
                    match VideoDecoder::open(&p, gfx.device()) {
                        Ok(dec) => {
                            if let Some(fm) = fit_mode {
                                current_fit_mode = FitMode::from_str(&fm);
                            }
                            if let Some(sp) = speed {
                                current_speed = sp.clamp(0.25, 2.0);
                            }
                            println!(
                                "[Lumen] Pipe LoadVideo: {} ({}x{} @ {:.2} fps, hw={}, fit={:?}, speed={:.2}x)",
                                p.display(),
                                dec.width,
                                dec.height,
                                dec.fps,
                                dec.hardware_active,
                                current_fit_mode,
                                current_speed
                            );
                            gfx.clear_custom_shader();
                            is_shader_mode = false;
                            video_decoder = Some(dec);
                            current_video_path = Some(p);
                            first_pts_100ns = None;
                            last_frame_target = None;
                            prev_pts_100ns = None;
                            manual_paused = false;
                            PipeResponse {
                                ok: true,
                                error: None,
                                status: None,
                            }
                        }
                        Err(err) => PipeResponse {
                            ok: false,
                            error: Some(err),
                            status: None,
                        },
                    }
                }
                PipeRequest::LoadShader { path } => {
                    let p = PathBuf::from(&path);
                    match std::fs::read_to_string(&p)
                        .map_err(|e| format!("Failed to read shader {}: {e}", p.display()))
                        .and_then(|src| gfx.load_custom_shader(&src))
                    {
                        Ok(()) => {
                            println!("[Lumen] Pipe LoadShader: {}", p.display());
                            video_decoder = None;
                            is_shader_mode = true;
                            current_video_path = Some(p);
                            manual_paused = false;
                            PipeResponse {
                                ok: true,
                                error: None,
                                status: None,
                            }
                        }
                        Err(err) => PipeResponse {
                            ok: false,
                            error: Some(err),
                            status: None,
                        },
                    }
                }
                PipeRequest::Pause => {
                    manual_paused = true;
                    println!("[Lumen] Pipe Pause requested.");
                    PipeResponse {
                        ok: true,
                        error: None,
                        status: None,
                    }
                }
                PipeRequest::Resume => {
                    manual_paused = false;
                    println!("[Lumen] Pipe Resume requested.");
                    PipeResponse {
                        ok: true,
                        error: None,
                        status: None,
                    }
                }
                PipeRequest::SetFps { fps } => {
                    current_fps_cap = fps.max(1);
                    min_present_interval =
                        Duration::from_secs_f64(1.0 / current_fps_cap as f64);
                    println!("[Lumen] Pipe SetFps: {current_fps_cap}");
                    PipeResponse {
                        ok: true,
                        error: None,
                        status: None,
                    }
                }
                PipeRequest::SetFitMode { fit_mode } => {
                    current_fit_mode = FitMode::from_str(&fit_mode);
                    println!("[Lumen] Pipe SetFitMode: {current_fit_mode:?}");
                    PipeResponse {
                        ok: true,
                        error: None,
                        status: None,
                    }
                }
                PipeRequest::SetSpeed { speed } => {
                    current_speed = speed.clamp(0.25, 2.0);
                    println!("[Lumen] Pipe SetSpeed: {current_speed:.2}x");
                    PipeResponse {
                        ok: true,
                        error: None,
                        status: None,
                    }
                }
                PipeRequest::SetPauseOnBattery { enabled } => {
                    current_pause_on_battery = enabled;
                    PAUSE_MON.with(|cell| {
                        *cell.borrow_mut() = Some(PauseMonitor::new(hwnd, enabled));
                    });
                    println!("[Lumen] Pipe SetPauseOnBattery: {enabled}");
                    PipeResponse {
                        ok: true,
                        error: None,
                        status: None,
                    }
                }
                PipeRequest::SetPauseOnOcclusion { enabled } => {
                    current_pause_on_occlusion = enabled;
                    if !enabled {
                        PAUSE_MON.with(|cell| {
                            if let Some(mon) = cell.borrow_mut().as_mut() {
                                mon.reasons.covering_window = None;
                            }
                        });
                    }
                    println!("[Lumen] Pipe SetPauseOnOcclusion: {enabled}");
                    PipeResponse {
                        ok: true,
                        error: None,
                        status: None,
                    }
                }
                PipeRequest::Status => {
                    let (ws_mb, priv_mb) = memory_metrics_mb().unwrap_or((0.0, 0.0));
                    let (gpu_l, gpu_s) = gfx.query_gpu_memory_mb().unwrap_or((0.0, 0.0));
                    let reasons = PAUSE_MON.with(|cell| {
                        cell.borrow()
                            .as_ref()
                            .map(|m| m.reasons.clone())
                            .unwrap_or_default()
                    });
                    let reason_str = if manual_paused {
                        "manual pause".to_string()
                    } else {
                        reasons.describe()
                    };
                    let mon_status = monitors
                        .iter()
                        .map(|m| MonitorStatus {
                            index: m.index,
                            name: m.name.clone(),
                            is_primary: m.is_primary,
                            width: m.width,
                            height: m.height,
                        })
                        .collect();
                    PipeResponse {
                        ok: true,
                        error: None,
                        status: Some(RendererStatus {
                            playing: video_decoder.is_some() || is_shader_mode,
                            is_shader: is_shader_mode,
                            paused: manual_paused || reasons.any(),
                            manual_paused,
                            pause_reason: reason_str,
                            video_path: current_video_path
                                .as_ref()
                                .map(|p| p.to_string_lossy().to_string()),
                            fps_cap: current_fps_cap,
                            pause_on_battery: current_pause_on_battery,
                            pause_on_occlusion: current_pause_on_occlusion,
                            cpu_pct: latest_cpu_pct,
                            working_set_mb: ws_mb,
                            private_bytes_mb: priv_mb,
                            gpu_local_mb: gpu_l,
                            gpu_shared_mb: gpu_s,
                            adapter_name: gfx.adapter_name.clone(),
                            monitors: mon_status,
                        }),
                    }
                }
                PipeRequest::Quit => {
                    println!("[Lumen] Pipe Quit requested.");
                    RUNNING.store(false, Ordering::Release);
                    PipeResponse {
                        ok: true,
                        error: None,
                        status: None,
                    }
                }
            };
            let _ = pending.reply_tx.send(reply);
        }

        if !RUNNING.load(Ordering::Acquire) {
            break;
        }

        if current_pause_on_occlusion
            && last_occlusion_check.elapsed() >= Duration::from_millis(250)
        {
            last_occlusion_check = Instant::now();
            PAUSE_MON.with(|cell| {
                if let Some(mon) = cell.borrow_mut().as_mut() {
                    mon.refresh_window_occlusion(monitor_rect);
                }
            });
        }

        let cur_reasons = PAUSE_MON.with(|cell| {
            cell.borrow()
                .as_ref()
                .map(|m| m.reasons.clone())
                .unwrap_or_default()
        });
        let is_paused = manual_paused || cur_reasons.any();

        if is_paused && !was_paused {
            was_paused = true;
            prev_reasons = cur_reasons.clone();
            pause_started = Some(Instant::now());
            println!("[Lumen] PAUSED (reason: {})", cur_reasons.describe());
        } else if is_paused && cur_reasons != prev_reasons {
            prev_reasons = cur_reasons.clone();
            println!("[Lumen] PAUSE REASON UPDATED: {}", cur_reasons.describe());
        } else if !is_paused && was_paused {
            was_paused = false;
            if let Some(ps) = pause_started.take() {
                let pause_dur = ps.elapsed();
                // Shift timeline forward so video resumes smoothly without fast-forwarding.
                loop_start += pause_dur;
                if let Some(lft) = last_frame_target.as_mut() {
                    *lft += pause_dur;
                }
                if let Some(lpt) = last_present_time.as_mut() {
                    *lpt += pause_dur;
                }
                println!(
                    "[Lumen] RESUMED after {:.2}s (was: {})",
                    pause_dur.as_secs_f64(),
                    prev_reasons.describe()
                );
            }
            prev_reasons = PauseReasons::default();
        }

        if is_paused {
            // While paused: do zero decoding and zero D3D11 rendering; block in MsgWaitForMultipleObjects.
            // SAFETY: MsgWaitForMultipleObjects waits up to 250ms or until a Win32 message arrives.
            unsafe {
                let _ = MsgWaitForMultipleObjects(None, false, 250, QS_ALLINPUT);
            }
        } else if let Some(dec) = video_decoder.as_mut() {
            match dec.next_frame() {
                Ok((frame, looped)) => {
                    let frame_dur =
                        Duration::from_nanos((dec.frame_duration_100ns.max(1) as u64) * 100);

                    if looped {
                        loop_count += 1;
                        if let Some(prev_pts) = prev_pts_100ns {
                            if frame.pts_100ns == prev_pts {
                                duplicate_loop_frames += 1;
                                println!(
                                    "[Lumen] Notice: duplicate PTS {} at loop #{} boundary",
                                    frame.pts_100ns, loop_count
                                );
                            }
                        }
                        // Wait out the final frame's display duration from the previous loop
                        // so each 10.000s loop maintains an exact 10.000s cadence.
                        if let Some(prev_target) = last_frame_target {
                            let next_loop_start = prev_target + frame_dur;
                            while RUNNING.load(Ordering::Acquire) {
                                let now = Instant::now();
                                if now >= next_loop_start {
                                    break;
                                }
                                let rem = next_loop_start - now;
                                std::thread::sleep(rem.min(Duration::from_millis(10)));
                                pump_messages(&mut host, hwnd, &mut gfx);
                            }
                            loop_start = next_loop_start;
                        } else {
                            loop_start = Instant::now();
                        }
                        first_pts_100ns = Some(frame.pts_100ns);
                    } else if first_pts_100ns.is_none() {
                        loop_start = Instant::now();
                        first_pts_100ns = Some(frame.pts_100ns);
                    }
                    prev_pts_100ns = Some(frame.pts_100ns);

                    if !RUNNING.load(Ordering::Acquire) {
                        break;
                    }

                    let base_pts = first_pts_100ns.unwrap_or(frame.pts_100ns);
                    let raw_rel_ns = ((frame.pts_100ns - base_pts).max(0) as f64) * 100.0;
                    let rel_ns = (raw_rel_ns / current_speed.max(0.25) as f64) as u64;
                    let target_time = loop_start + Duration::from_nanos(rel_ns);
                    last_frame_target = Some(target_time);
                    let late_threshold = frame_dur * 2;

                    // Sleep until the frame's presentation timestamp while keeping Win32 messages responsive.
                    while RUNNING.load(Ordering::Acquire) {
                        let now = Instant::now();
                        if now >= target_time {
                            break;
                        }
                        let rem = target_time - now;
                        std::thread::sleep(rem.min(Duration::from_millis(10)));
                        pump_messages(&mut host, hwnd, &mut gfx);
                    }

                    if !RUNNING.load(Ordering::Acquire) {
                        break;
                    }

                    // Enforce FPS cap only when the video's native frame rate exceeds the cap.
                    let fps_throttled = if dec.fps > (current_fps_cap as f64 + 0.5) {
                        last_present_time
                            .map(|t| {
                                Instant::now().duration_since(t) + Duration::from_millis(2)
                                    < min_present_interval
                            })
                            .unwrap_or(false)
                    } else {
                        false
                    };

                    let now = Instant::now();
                    if now > target_time + late_threshold {
                        dropped_frames += 1;
                        let late_ms = now.duration_since(target_time).as_secs_f64() * 1000.0;
                        println!(
                            "[Lumen] Drop #{dropped_frames}: loop={loop_count}, presented={presented_frames}, late={late_ms:.1}ms, pts={:.3}s",
                            (frame.pts_100ns - base_pts) as f64 / 10_000_000.0
                        );
                    } else if !fps_throttled {
                        if let Err(e) = gfx.render_nv12(
                            &frame.texture,
                            frame.subresource_index,
                            dec.width,
                            dec.height,
                            current_fit_mode,
                        ) {
                            eprintln!("[Lumen] Render error: {e:?}");
                        } else {
                            presented_frames += 1;
                            last_present_time = Some(Instant::now());
                        }
                    }
                }
                Err(msg) => {
                    eprintln!("[Lumen] Video playback error: {msg}");
                    break;
                }
            }
        } else {
            let elapsed_sec = start.elapsed().as_secs_f32();
            if let Err(e) = gfx.render(elapsed_sec) {
                eprintln!("[Lumen] Render error: {e:?}");
            } else {
                presented_frames += 1;
            }
            let render_elapsed = frame_start.elapsed();
            if render_elapsed < min_present_interval {
                std::thread::sleep(min_present_interval - render_elapsed);
            }
        }

        if last_quick_cpu_time.elapsed() >= Duration::from_secs(2) {
            let wall_secs = last_quick_cpu_time.elapsed().as_secs_f64();
            last_quick_cpu_time = Instant::now();
            let now_cpu = process_cpu_time_100ns().unwrap_or(last_quick_cpu_100ns);
            latest_cpu_pct = calc_cpu_pct(
                now_cpu.saturating_sub(last_quick_cpu_100ns),
                wall_secs,
                logical_cpus,
            );
            last_quick_cpu_100ns = now_cpu;
        }

        if last_interval_log.elapsed() >= Duration::from_secs(10) {
            let wall_secs = last_interval_log.elapsed().as_secs_f64();
            last_interval_log = Instant::now();
            let now_cpu = process_cpu_time_100ns().unwrap_or(last_interval_cpu_100ns);
            let cpu_pct = calc_cpu_pct(
                now_cpu.saturating_sub(last_interval_cpu_100ns),
                wall_secs,
                logical_cpus,
            );
            last_interval_cpu_100ns = now_cpu;
            let (ws_mb, priv_mb) = memory_metrics_mb().unwrap_or((0.0, 0.0));
            let (gpu_l, gpu_s) = gfx.query_gpu_memory_mb().unwrap_or((0.0, 0.0));
            let state_tag = if is_paused { "PAUSED" } else { "ACTIVE" };
            println!(
                "[Lumen] Metrics (10s, {state_tag}): CPU = {cpu_pct:.3}%, WS = {ws_mb:.2} MB, Priv = {priv_mb:.2} MB, GpuL = {gpu_l:.2} MB, GpuS = {gpu_s:.2} MB, Presented = {presented_frames}, Dropped = {dropped_frames}, Loops = {loop_count}"
            );
        }

        if cpu_window_start.elapsed() >= Duration::from_secs(60) {
            let wall_secs = cpu_window_start.elapsed().as_secs_f64();
            cpu_window_start = Instant::now();
            let now_cpu = process_cpu_time_100ns().unwrap_or(cpu_window_start_100ns);
            let avg_cpu_pct = calc_cpu_pct(
                now_cpu.saturating_sub(cpu_window_start_100ns),
                wall_secs,
                logical_cpus,
            );
            cpu_window_start_100ns = now_cpu;
            let (ws_mb, priv_mb) = memory_metrics_mb().unwrap_or((0.0, 0.0));
            println!(
                "[Lumen] Metrics (60s avg): CPU = {avg_cpu_pct:.3}%, WS = {ws_mb:.2} MB, Priv = {priv_mb:.2} MB"
            );
        }
    }

    let total_secs = start.elapsed().as_secs_f64();
    let (end_ws_mb, end_priv_mb) = memory_metrics_mb().unwrap_or((0.0, 0.0));
    let (end_gpu_local, end_gpu_shared) = gfx.query_gpu_memory_mb().unwrap_or((0.0, 0.0));
    if let Some(now_cpu) = process_cpu_time_100ns() {
        let total_avg_cpu = calc_cpu_pct(
            now_cpu.saturating_sub(start_cpu_100ns),
            total_secs,
            logical_cpus,
        );
        println!(
            "[Lumen] Summary ({total_secs:.1}s): AvgCPU = {total_avg_cpu:.3}%, StartWS = {start_ws_mb:.2} MB, EndWS = {end_ws_mb:.2} MB, StartPriv = {start_priv_mb:.2} MB, EndPriv = {end_priv_mb:.2} MB, GpuLocal = {end_gpu_local:.2} MB, GpuShared = {end_gpu_shared:.2} MB, Presented = {presented_frames}, Dropped = {dropped_frames}, DupLoopPts = {duplicate_loop_frames}, Loops = {loop_count}"
        );
    }

    PAUSE_MON.with(|cell| {
        *cell.borrow_mut() = None;
    });

    println!("[Lumen] Shutting down and restoring normal wallpaper...");
    // SAFETY: hwnd is owned by this thread and destroyed once on exit.
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
    restore_normal_wallpaper(&saved_wallpaper, host.progman);
    println!("[Lumen] Clean exit.");
    CLEANUP_DONE.store(true, Ordering::Release);
    Ok(())
}

fn pump_messages(host: &mut desktop::DesktopHost, hwnd: HWND, gfx: &mut D3D11Renderer) {
    let mut msg = MSG::default();
    // SAFETY: msg is a valid stack MSG struct; PeekMessageW dispatches messages for this thread.
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            if msg.message == WM_QUIT {
                RUNNING.store(false, Ordering::Release);
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    if NEEDS_REATTACH.swap(false, Ordering::AcqRel) {
        println!("[Lumen] Explorer/TaskbarCreated detected, re-attaching...");
        if let Ok(new_host) = find_desktop_host() {
            *host = new_host;
            let _ = attach_to_desktop(hwnd, host);
            let _ = gfx.resize(host.width as u32, host.height as u32);
        }
    }

    if NEEDS_RESIZE.swap(false, Ordering::AcqRel) {
        let mut rect = windows::Win32::Foundation::RECT::default();
        // SAFETY: host.target_parent is a valid HWND.
        if unsafe { GetClientRect(host.target_parent, &mut rect) }.is_ok() {
            let w = (rect.right - rect.left).max(1);
            let h = (rect.bottom - rect.top).max(1);
            let _ = attach_to_desktop(hwnd, &DesktopHostWithSize(host, w, h));
            let _ = gfx.resize(w as u32, h as u32);
        }
    }
}

#[allow(non_snake_case)]
fn DesktopHostWithSize(base: &desktop::DesktopHost, width: i32, height: i32) -> desktop::DesktopHost {
    desktop::DesktopHost {
        progman: base.progman,
        target_parent: base.target_parent,
        defview: base.defview,
        mode: base.mode,
        width,
        height,
    }
}

struct CliArgs {
    video_path: Option<PathBuf>,
    duration: Option<Duration>,
    max_fps: u32,
    pause_on_battery: bool,
    no_occlusion_pause: bool,
}

fn parse_cli_args() -> CliArgs {
    let mut video_path = None;
    let mut duration = None;
    let mut max_fps = 30u32;
    let mut pause_on_battery = false;
    let mut no_occlusion_pause = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--duration" {
            if let Some(val) = args.next() {
                if let Ok(secs) = val.parse::<u64>() {
                    duration = Some(Duration::from_secs(secs));
                }
            }
        } else if arg == "--video" {
            if let Some(val) = args.next() {
                video_path = Some(PathBuf::from(val));
            }
        } else if arg == "--fps" {
            if let Some(val) = args.next() {
                if let Ok(fps) = val.parse::<u32>() {
                    max_fps = fps.max(1);
                }
            }
        } else if arg == "--pause-on-battery" {
            pause_on_battery = true;
        } else if arg == "--no-occlusion-pause" {
            no_occlusion_pause = true;
        } else if !arg.starts_with("--") && video_path.is_none() {
            video_path = Some(PathBuf::from(arg));
        }
    }
    CliArgs {
        video_path,
        duration,
        max_fps,
        pause_on_battery,
        no_occlusion_pause,
    }
}

fn calc_cpu_pct(delta_100ns: u64, wall_secs: f64, logical_cpus: usize) -> f64 {
    if wall_secs <= 0.0 || logical_cpus == 0 {
        return 0.0;
    }
    (delta_100ns as f64) / (wall_secs * 10_000_000.0 * logical_cpus as f64) * 100.0
}

fn process_cpu_time_100ns() -> Option<u64> {
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: GetCurrentProcess() returns a valid pseudo-handle; all 4 FILETIME pointers are valid.
    let ok = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    if ok.is_ok() {
        let k = ((kernel.dwHighDateTime as u64) << 32) | (kernel.dwLowDateTime as u64);
        let u = ((user.dwHighDateTime as u64) << 32) | (user.dwLowDateTime as u64);
        Some(k + u)
    } else {
        None
    }
}

/// Returns `(working_set_mb, private_bytes_mb)`.
fn memory_metrics_mb() -> Option<(f64, f64)> {
    let mut pmc = PROCESS_MEMORY_COUNTERS_EX::default();
    pmc.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    // SAFETY: GetCurrentProcess() returns a pseudo-handle; PROCESS_MEMORY_COUNTERS_EX is accepted when cb is set.
    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut pmc as *mut PROCESS_MEMORY_COUNTERS_EX as *mut _,
            pmc.cb,
        )
    };
    if ok.is_ok() {
        Some((
            pmc.WorkingSetSize as f64 / (1024.0 * 1024.0),
            pmc.PrivateUsage as f64 / (1024.0 * 1024.0),
        ))
    } else {
        None
    }
}

unsafe extern "system" fn ctrl_handler(ctrl_type: u32) -> BOOL {
    if ctrl_type == CTRL_C_EVENT
        || ctrl_type == CTRL_CLOSE_EVENT
        || ctrl_type == CTRL_LOGOFF_EVENT
        || ctrl_type == CTRL_SHUTDOWN_EVENT
    {
        RUNNING.store(false, Ordering::Release);
        let tid = MAIN_THREAD_ID.load(Ordering::Acquire);
        if tid != 0 {
            let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        // Wait for the main thread to destroy the wallpaper window and restore the normal wallpaper
        // before returning TRUE (for CTRL_CLOSE_EVENT, Windows terminates the process on return).
        let deadline = Instant::now() + Duration::from_secs(3);
        while !CLEANUP_DONE.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        return BOOL(1);
    }
    BOOL(0)
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let taskbar_msg = TASKBAR_CREATED_MSG.load(Ordering::Acquire);
    if taskbar_msg != 0 && msg == taskbar_msg {
        NEEDS_REATTACH.store(true, Ordering::Release);
        return LRESULT(0);
    }

    match msg {
        WM_PIPE_CMD => LRESULT(0),
        WM_WTSSESSION_CHANGE | WM_POWERBROADCAST => {
            PAUSE_MON.with(|cell| {
                if let Some(mon) = cell.borrow_mut().as_mut() {
                    mon.handle_message(msg, wparam, lparam);
                }
            });
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            NEEDS_RESIZE.store(true, Ordering::Release);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
