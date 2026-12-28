#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod pipe_client;
mod store;

use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use serde::Serialize;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, RunEvent, WebviewUrl, WebviewWindowBuilder};
use windows::core::w;
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
use windows::Win32::System::Threading::CreateMutexW;

use pipe_client::RendererStatus;
use store::{
    data_dir, load_library, load_preferences, probe_wallpaper_item, save_library,
    save_preferences, set_windows_startup, Preferences, WallpaperItem,
};

static SHOULD_EXIT: AtomicBool = AtomicBool::new(false);

struct AppState {
    library: Mutex<Vec<WallpaperItem>>,
    prefs: Mutex<Preferences>,
}

#[derive(Serialize)]
struct LibraryStatePayload {
    items: Vec<WallpaperItem>,
    prefs: Preferences,
    status: Option<RendererStatus>,
    data_dir: String,
}

#[tauri::command]
fn get_library_state(state: tauri::State<AppState>) -> LibraryStatePayload {
    let items = state.library.lock().unwrap().clone();
    let prefs = state.prefs.lock().unwrap().clone();
    let status = pipe_client::get_status().ok();
    LibraryStatePayload {
        items,
        prefs,
        status,
        data_dir: data_dir().to_string_lossy().to_string(),
    }
}

#[derive(Serialize)]
struct ImportResult {
    file_name: String,
    path: String,
    item: Option<WallpaperItem>,
    error: Option<String>,
}

#[tauri::command]
fn pick_mp4_files() -> Vec<String> {
    rfd::FileDialog::new()
        .add_filter("Wallpapers (Video & HLSL)", &["mp4", "m4v", "mov", "hlsl"])
        .set_title("Import Wallpapers")
        .pick_files()
        .unwrap_or_default()
        .into_iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect()
}

#[tauri::command]
fn import_mp4_paths(paths: Vec<String>, state: tauri::State<AppState>) -> Vec<ImportResult> {
    let mut results = Vec::with_capacity(paths.len());
    let mut lib = state.library.lock().unwrap();
    let mut changed = false;

    for raw_path in paths {
        let p = PathBuf::from(&raw_path);
        let file_name = p
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| raw_path.clone());

        match probe_wallpaper_item(&p) {
            Ok(item) => {
                if let Some(existing) = lib.iter().find(|w| w.path.eq_ignore_ascii_case(&item.path)) {
                    results.push(ImportResult {
                        file_name,
                        path: existing.path.clone(),
                        item: Some(existing.clone()),
                        error: None,
                    });
                } else {
                    lib.push(item.clone());
                    changed = true;
                    results.push(ImportResult {
                        file_name,
                        path: item.path.clone(),
                        item: Some(item),
                        error: None,
                    });
                }
            }
            Err(err) => {
                results.push(ImportResult {
                    file_name,
                    path: raw_path,
                    item: None,
                    error: Some(err),
                });
            }
        }
    }

    if changed {
        let _ = save_library(&lib);
    }
    results
}

#[tauri::command]
fn import_mp4_dialog(state: tauri::State<AppState>) -> Result<Option<WallpaperItem>, String> {
    let picked = rfd::FileDialog::new()
        .add_filter("Video Wallpapers", &["mp4", "m4v", "mov"])
        .set_title("Import Video Wallpaper")
        .pick_file();

    let Some(path) = picked else {
        return Ok(None);
    };

    let item = probe_wallpaper_item(&path)?;
    let mut lib = state.library.lock().unwrap();
    if let Some(existing) = lib.iter().find(|w| w.path.eq_ignore_ascii_case(&item.path)) {
        return Ok(Some(existing.clone()));
    }
    lib.push(item.clone());
    save_library(&lib)?;
    Ok(Some(item))
}

#[tauri::command]
fn apply_wallpaper(
    path: String,
    fit_mode: Option<String>,
    speed: Option<f32>,
    state: tauri::State<AppState>,
) -> Result<RendererStatus, String> {
    let (fps_cap, pause_on_battery, eff_fit, eff_speed) = {
        let mut prefs = state.prefs.lock().unwrap();
        if let Some(fm) = fit_mode {
            prefs.fit_mode = fm;
        }
        if let Some(sp) = speed {
            prefs.playback_speed = sp.clamp(0.25, 2.0);
        }
        (
            prefs.max_fps,
            prefs.pause_on_battery,
            prefs.fit_mode.clone(),
            prefs.playback_speed,
        )
    };

    let is_hlsl = PathBuf::from(&path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("hlsl"))
        .unwrap_or(false);

    if is_hlsl {
        pipe_client::load_shader(&path, fps_cap, pause_on_battery)?;
    } else {
        pipe_client::load_video(&path, fps_cap, pause_on_battery, &eff_fit, eff_speed)?;
    }

    {
        let mut prefs = state.prefs.lock().unwrap();
        prefs.active_wallpaper_path = Some(path);
        save_preferences(&prefs)?;
    }

    pipe_client::get_status()
}

#[tauri::command]
fn update_settings(
    max_fps: u32,
    pause_on_battery: bool,
    pause_on_occlusion: bool,
    start_with_windows: bool,
    state: tauri::State<AppState>,
) -> Result<Preferences, String> {
    set_windows_startup(start_with_windows)?;
    let updated = {
        let mut prefs = state.prefs.lock().unwrap();
        prefs.max_fps = max_fps.max(1);
        prefs.pause_on_battery = pause_on_battery;
        prefs.pause_on_occlusion = pause_on_occlusion;
        prefs.start_with_windows = start_with_windows;
        save_preferences(&prefs)?;
        prefs.clone()
    };

    if pipe_client::is_renderer_alive() {
        pipe_client::set_fps(updated.max_fps)?;
        pipe_client::set_pause_on_battery(updated.pause_on_battery)?;
        pipe_client::set_pause_on_occlusion(updated.pause_on_occlusion)?;
    }

    Ok(updated)
}

#[tauri::command]
async fn fetch_wallpaper_url(
    url: String,
    state: tauri::State<'_, AppState>,
) -> Result<ImportResult, String> {
    let trimmed = url.trim().to_string();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err("URL must start with http:// or https://".into());
    }

    let dl_dir = data_dir().join("Downloads");
    std::fs::create_dir_all(&dl_dir).map_err(|e| e.to_string())?;

    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let url_no_query = trimmed.split('?').next().unwrap_or(&trimmed).to_lowercase();
    let is_direct_hlsl = url_no_query.ends_with(".hlsl");
    let is_direct_vid = url_no_query.ends_with(".mp4")
        || url_no_query.ends_with(".m4v")
        || url_no_query.ends_with(".mov");

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let final_path: PathBuf = tauri::async_runtime::spawn_blocking(move || -> Result<PathBuf, String> {
        if is_direct_hlsl || is_direct_vid {
            let ext = if is_direct_hlsl { "hlsl" } else { "mp4" };
            let raw_name = url_no_query
                .rsplit('/')
                .next()
                .filter(|s| !s.is_empty() && s.len() < 80)
                .unwrap_or("fetched");
            let clean_stem = raw_name
                .trim_end_matches(".hlsl")
                .trim_end_matches(".mp4")
                .trim_end_matches(".m4v")
                .trim_end_matches(".mov")
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
                .collect::<String>();
            let dest = dl_dir.join(format!("{clean_stem}_{stamp}.{ext}"));

            let out = Command::new("curl.exe")
                .args(["-L", "-f", "-sS", "--max-time", "90", "-o"])
                .arg(&dest)
                .arg(&trimmed)
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .map_err(|e| format!("Failed to run curl.exe: {e}"))?;
            if !out.status.success() {
                let _ = std::fs::remove_file(&dest);
                return Err(format!(
                    "Download failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            if is_direct_hlsl {
                return Ok(dest);
            }
            if probe_wallpaper_item(&dest).is_ok() {
                return Ok(dest);
            }
            // Transcode to hardware-friendly 8-bit H.264 if direct download used an unsupported codec.
            let h264_dest = dl_dir.join(format!("{clean_stem}_{stamp}_h264.mp4"));
            let ff = Command::new("ffmpeg.exe")
                .args(["-y", "-i"])
                .arg(&dest)
                .args([
                    "-c:v", "libx264", "-pix_fmt", "yuv420p", "-profile:v", "high",
                    "-crf", "18", "-an",
                ])
                .arg(&h264_dest)
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .map_err(|e| format!("ffmpeg transcode failed: {e}"))?;
            let _ = std::fs::remove_file(&dest);
            if !ff.status.success() {
                let _ = std::fs::remove_file(&h264_dest);
                return Err("Downloaded video could not be decoded or transcoded.".into());
            }
            return Ok(h264_dest);
        }

        // Non-direct URL (e.g., YouTube / Pexels / web page): use yt-dlp + ffmpeg.
        let raw_dl = dl_dir.join(format!("lumen_dl_{stamp}.%(ext)s"));
        let ytdlp = Command::new("yt-dlp.exe")
            .args([
                "--no-playlist",
                "-f",
                "bv*[height<=1080][fps<=60]/bv*[height<=1080]/bv*",
                "--merge-output-format",
                "mp4",
                "-o",
            ])
            .arg(&raw_dl)
            .arg(&trimmed)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("yt-dlp.exe not found or failed ({e}). Paste a direct .mp4/.hlsl URL instead."))?;

        if !ytdlp.status.success() {
            return Err(format!(
                "yt-dlp failed: {}",
                String::from_utf8_lossy(&ytdlp.stderr).lines().last().unwrap_or("unknown error")
            ));
        }

        let downloaded = std::fs::read_dir(&dl_dir)
            .map_err(|e| e.to_string())?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .find(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.starts_with(&format!("lumen_dl_{stamp}")))
                    .unwrap_or(false)
            })
            .ok_or_else(|| "Downloaded file not found".to_string())?;

        let h264_dest = dl_dir.join(format!("wallpaper_{stamp}.mp4"));
        let ff = Command::new("ffmpeg.exe")
            .args(["-y", "-i"])
            .arg(&downloaded)
            .args([
                "-c:v", "libx264", "-pix_fmt", "yuv420p", "-profile:v", "high",
                "-crf", "18", "-an",
            ])
            .arg(&h264_dest)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("ffmpeg.exe failed: {e}"))?;
        let _ = std::fs::remove_file(&downloaded);
        if !ff.status.success() {
            let _ = std::fs::remove_file(&h264_dest);
            return Err("ffmpeg failed to convert downloaded video to H.264 MP4.".into());
        }
        Ok(h264_dest)
    })
    .await
    .map_err(|e| format!("Task join error: {e}"))??;

    let file_name = final_path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "fetched.mp4".into());

    match probe_wallpaper_item(&final_path) {
        Ok(item) => {
            let mut lib = state.library.lock().unwrap();
            if !lib.iter().any(|w| w.path.eq_ignore_ascii_case(&item.path)) {
                lib.push(item.clone());
                let _ = save_library(&lib);
            }
            Ok(ImportResult {
                file_name,
                path: item.path.clone(),
                item: Some(item),
                error: None,
            })
        }
        Err(err) => Ok(ImportResult {
            file_name,
            path: final_path.to_string_lossy().to_string(),
            item: None,
            error: Some(err),
        }),
    }
}

#[tauri::command]
fn open_data_folder() -> Result<(), String> {
    let dir = data_dir();
    std::process::Command::new("explorer.exe")
        .arg(dir)
        .spawn()
        .map_err(|e| format!("Failed to open Explorer: {e}"))?;
    Ok(())
}

#[tauri::command]
fn set_preview_options(
    fit_mode: String,
    speed: f32,
    state: tauri::State<AppState>,
) -> Result<(), String> {
    let clamped = speed.clamp(0.25, 2.0);
    {
        let mut prefs = state.prefs.lock().unwrap();
        prefs.fit_mode = fit_mode.clone();
        prefs.playback_speed = clamped;
        save_preferences(&prefs)?;
    }
    if pipe_client::is_renderer_alive() {
        pipe_client::set_fit_mode(&fit_mode)?;
        pipe_client::set_speed(clamped)?;
    }
    Ok(())
}

#[tauri::command]
fn remove_wallpaper(path: String, state: tauri::State<AppState>) -> Result<(), String> {
    let mut lib = state.library.lock().unwrap();
    lib.retain(|w| !w.path.eq_ignore_ascii_case(&path));
    save_library(&lib)?;
    drop(lib);

    let active = state.prefs.lock().unwrap().active_wallpaper_path.clone();
    if active
        .as_deref()
        .map(|p| p.eq_ignore_ascii_case(&path))
        .unwrap_or(false)
    {
        pipe_client::quit_renderer();
        let mut prefs = state.prefs.lock().unwrap();
        prefs.active_wallpaper_path = None;
        save_preferences(&prefs)?;
    }
    Ok(())
}

#[tauri::command]
fn toggle_favourite(path: String, state: tauri::State<AppState>) -> Result<bool, String> {
    let mut lib = state.library.lock().unwrap();
    let mut new_val = false;
    if let Some(item) = lib.iter_mut().find(|w| w.path.eq_ignore_ascii_case(&path)) {
        item.is_favourite = !item.is_favourite;
        new_val = item.is_favourite;
    }
    save_library(&lib)?;
    Ok(new_val)
}

#[tauri::command]
fn pause_wallpaper() -> Result<RendererStatus, String> {
    pipe_client::pause()?;
    pipe_client::get_status()
}

#[tauri::command]
fn resume_wallpaper() -> Result<RendererStatus, String> {
    pipe_client::resume()?;
    pipe_client::get_status()
}

#[tauri::command]
fn restore_default_wallpaper(state: tauri::State<AppState>) -> Result<(), String> {
    pipe_client::quit_renderer();
    let mut prefs = state.prefs.lock().unwrap();
    prefs.active_wallpaper_path = None;
    save_preferences(&prefs)
}

fn open_or_focus_main_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
        return;
    }

    let _ = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
        .title("Lumen")
        .inner_size(1180.0, 760.0)
        .min_inner_size(900.0, 600.0)
        .decorations(false)
        .resizable(true)
        .build();
}

fn main() {
    // Enforce single UI/tray instance via a named Win32 mutex.
    // SAFETY: CreateMutexW with static UTF-16 name; handle lives for process lifetime.
    let _ui_mutex = unsafe { CreateMutexW(None, false, w!("Local\\LumenUISingleInstance")) };
    // SAFETY: GetLastError reads thread-local error immediately after CreateMutexW.
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        return;
    }

    let initial_library = load_library();
    let initial_prefs = load_preferences();

    // Resume last active wallpaper on startup if present.
    if let Some(active_path) = &initial_prefs.active_wallpaper_path {
        if PathBuf::from(active_path).exists() {
            let _ = pipe_client::load_video(
                active_path,
                initial_prefs.max_fps,
                initial_prefs.pause_on_battery,
                &initial_prefs.fit_mode,
                initial_prefs.playback_speed,
            );
        }
    }

    let app = tauri::Builder::default()
        .manage(AppState {
            library: Mutex::new(initial_library),
            prefs: Mutex::new(initial_prefs),
        })
        .invoke_handler(tauri::generate_handler![
            get_library_state,
            pick_mp4_files,
            import_mp4_paths,
            import_mp4_dialog,
            apply_wallpaper,
            set_preview_options,
            update_settings,
            fetch_wallpaper_url,
            open_data_folder,
            remove_wallpaper,
            toggle_favourite,
            pause_wallpaper,
            resume_wallpaper,
            restore_default_wallpaper,
        ])
        .setup(|app| {
            let open_item = MenuItem::with_id(app, "open", "Open Lumen", true, None::<&str>)?;
            let toggle_pause_item =
                MenuItem::with_id(app, "toggle_pause", "Pause / Resume Wallpaper", true, None::<&str>)?;
            let quit_item = MenuItem::with_id(app, "quit", "Quit Lumen", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open_item, &toggle_pause_item, &quit_item])?;

            let mut tray_builder = TrayIconBuilder::new()
                .menu(&menu)
                .tooltip("Lumen Live Wallpaper")
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "open" => open_or_focus_main_window(app),
                    "toggle_pause" => {
                        if let Ok(st) = pipe_client::get_status() {
                            if st.manual_paused {
                                let _ = pipe_client::resume();
                            } else {
                                let _ = pipe_client::pause();
                            }
                        }
                    }
                    "quit" => {
                        pipe_client::quit_renderer();
                        SHOULD_EXIT.store(true, Ordering::Release);
                        app.exit(0);
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        open_or_focus_main_window(tray.app_handle());
                    }
                });

            if let Some(icon) = app.default_window_icon() {
                tray_builder = tray_builder.icon(icon.clone());
            }
            tray_builder.build(app)?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error building Lumen Tauri app");

    app.run(|_app_handle, event| {
        if let RunEvent::ExitRequested { api, .. } = event {
            // Closing the UI window destroys the webview; keep the tray + renderer alive
            // unless the user explicitly clicked "Quit Lumen" in the tray.
            if !SHOULD_EXIT.load(Ordering::Acquire) {
                api.prevent_exit();
            }
        }
    });
}
