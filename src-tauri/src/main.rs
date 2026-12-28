#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod pipe_client;
mod store;

use std::path::PathBuf;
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
    load_library, load_preferences, probe_video_item, save_library, save_preferences,
    Preferences, WallpaperItem,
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
    }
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

    let item = probe_video_item(&path)?;
    let mut lib = state.library.lock().unwrap();
    if let Some(existing) = lib.iter().find(|w| w.path.eq_ignore_ascii_case(&item.path)) {
        return Ok(Some(existing.clone()));
    }
    lib.push(item.clone());
    save_library(&lib)?;
    Ok(Some(item))
}

#[tauri::command]
fn apply_wallpaper(path: String, state: tauri::State<AppState>) -> Result<RendererStatus, String> {
    let (fps_cap, pause_on_battery) = {
        let prefs = state.prefs.lock().unwrap();
        (prefs.max_fps, prefs.pause_on_battery)
    };

    pipe_client::load_video(&path, fps_cap, pause_on_battery)?;

    {
        let mut prefs = state.prefs.lock().unwrap();
        prefs.active_wallpaper_path = Some(path);
        save_preferences(&prefs)?;
    }

    pipe_client::get_status()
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
            import_mp4_dialog,
            apply_wallpaper,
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
