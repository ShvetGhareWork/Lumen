use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use windows::core::{s, w, HSTRING};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Media::MediaFoundation::{
    MFCreateSourceReaderFromURL, MFShutdown, MFStartup, MFSTARTUP_LITE, MF_MT_FRAME_RATE,
    MF_MT_FRAME_SIZE, MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ,
};

fn default_kind() -> String {
    "video".to_string()
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct WallpaperItem {
    pub id: String,
    pub title: String,
    pub path: String,
    #[serde(default = "default_kind")]
    pub kind: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub size_bytes: u64,
    pub is_favourite: bool,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct Preferences {
    pub active_wallpaper_path: Option<String>,
    pub max_fps: u32,
    pub pause_on_battery: bool,
    pub pause_on_occlusion: bool,
    pub start_with_windows: bool,
    pub fit_mode: String,
    pub playback_speed: f32,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            active_wallpaper_path: None,
            max_fps: 30,
            pause_on_battery: false,
            pause_on_occlusion: true,
            start_with_windows: false,
            fit_mode: "Fill".to_string(),
            playback_speed: 1.0,
        }
    }
}

pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let dir = base.join("Lumen");
    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn load_preferences() -> Preferences {
    let path = data_dir().join("preferences.json");
    let mut prefs: Preferences = fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    prefs.start_with_windows = get_windows_startup();
    prefs
}

pub fn save_preferences(prefs: &Preferences) -> Result<(), String> {
    let path = data_dir().join("preferences.json");
    let json = serde_json::to_string_pretty(prefs).map_err(|e| e.to_string())?;
    fs::write(path, json).map_err(|e| e.to_string())
}

pub fn load_library() -> Vec<WallpaperItem> {
    let path = data_dir().join("library.json");
    let mut items: Vec<WallpaperItem> = fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();

    let mut seeded = false;
    // Seed sample 1080p30 video if library is empty and sample exists.
    if items.is_empty() {
        let sample = PathBuf::from(
            r"C:\Users\ghare\.gemini\antigravity\brain\0e437773-d02b-4530-aa55-f889d750b4f6\scratch\test_1080p30.mp4",
        );
        if sample.exists() {
            if let Ok(item) = probe_wallpaper_item(&sample) {
                items.push(item);
                seeded = true;
            }
        }
    }

    // Seed built-in HLSL shaders if not already in library.
    let shader_dirs = [
        PathBuf::from(r"c:\Lumen\shaders"),
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("shaders")))
            .unwrap_or_default(),
    ];
    for dir in shader_dirs {
        if dir.is_dir() {
            for name in ["aurora_veil.hlsl", "orbital_drift.hlsl", "liquid_prism.hlsl"] {
                let sp = dir.join(name);
                if sp.exists() {
                    if let Ok(item) = probe_wallpaper_item(&sp) {
                        if !items.iter().any(|w| w.path.eq_ignore_ascii_case(&item.path)) {
                            items.push(item);
                            seeded = true;
                        }
                    }
                }
            }
            break;
        }
    }

    if seeded {
        let _ = save_library(&items);
    }
    items
}

pub fn save_library(items: &[WallpaperItem]) -> Result<(), String> {
    let path = data_dir().join("library.json");
    let json = serde_json::to_string_pretty(items).map_err(|e| e.to_string())?;
    fs::write(path, json).map_err(|e| e.to_string())
}

pub fn probe_wallpaper_item(path: &Path) -> Result<WallpaperItem, String> {
    if !path.exists() || !path.is_file() {
        return Err(format!("File not found: {}", path.display()));
    }
    let meta = fs::metadata(path).map_err(|e| format!("Failed to read metadata: {e}"))?;
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let path_str = canonical
        .to_string_lossy()
        .strip_prefix(r"\\?\")
        .unwrap_or(&canonical.to_string_lossy())
        .to_string();

    let title = path
        .file_stem()
        .map(|s| {
            s.to_string_lossy()
                .replace(['_', '-'], " ")
                .split_whitespace()
                .map(|w| {
                    let mut c = w.chars();
                    match c.next() {
                        Some(first) => first.to_uppercase().collect::<String>() + c.as_str(),
                        None => String::new(),
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_else(|| "Untitled Wallpaper".to_string());

    let is_hlsl = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("hlsl"))
        .unwrap_or(false);

    if is_hlsl {
        let src = fs::read_to_string(path).map_err(|e| format!("Failed to read shader: {e}"))?;
        validate_hlsl(&src)?;
        return Ok(WallpaperItem {
            id: path_str.clone(),
            title,
            path: path_str,
            kind: "shader".to_string(),
            width: 0,
            height: 0,
            fps: 30,
            size_bytes: meta.len(),
            is_favourite: false,
        });
    }

    let (width, height, fps) = probe_mf_metadata(&path_str)?;

    Ok(WallpaperItem {
        id: path_str.clone(),
        title,
        path: path_str,
        kind: "video".to_string(),
        width,
        height,
        fps,
        size_bytes: meta.len(),
        is_favourite: false,
    })
}

fn validate_hlsl(hlsl_source: &str) -> Result<(), String> {
    let mut code = None;
    let mut err = None;
    // SAFETY: hlsl_source bytes and static entry/target strings are valid for D3DCompile.
    let hr = unsafe {
        D3DCompile(
            hlsl_source.as_ptr() as *const _,
            hlsl_source.len(),
            s!("import_check.hlsl"),
            None,
            None,
            s!("ps_main"),
            s!("ps_5_0"),
            0,
            0,
            &mut code,
            Some(&mut err),
        )
    };
    if let Err(e) = hr {
        if let Some(err_blob) = err {
            // SAFETY: err_blob is a valid ANSI error string from D3DCompile.
            let msg = unsafe {
                std::slice::from_raw_parts(
                    err_blob.GetBufferPointer() as *const u8,
                    err_blob.GetBufferSize(),
                )
            };
            return Err(format!("HLSL compile error: {}", String::from_utf8_lossy(msg)));
        }
        return Err(format!("HLSL compile failed: {e}"));
    }
    Ok(())
}

fn probe_mf_metadata(path_str: &str) -> Result<(u32, u32, u32), String> {
    // SAFETY: CoInitializeEx + MFStartup(MFSTARTUP_LITE) initialize COM/MF for metadata probing.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_LITE).map_err(|e| format!("MFStartup failed: {e}"))?;
    }

    let res = (|| {
        let url = HSTRING::from(path_str);
        // SAFETY: url is a valid HSTRING; reader inspects container metadata.
        let reader = unsafe { MFCreateSourceReaderFromURL(&url, None) }
            .map_err(|e| format!("Unsupported or corrupt video file: {e}"))?;
        let first_video = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        // SAFETY: GetNativeMediaType inspects the encoded video stream header without decoding.
        let mt = unsafe { reader.GetNativeMediaType(first_video, 0) }
            .map_err(|e| format!("No video stream found in file: {e}"))?;

        let frame_size = unsafe { mt.GetUINT64(&MF_MT_FRAME_SIZE) }
            .map_err(|e| format!("Missing video dimensions: {e}"))?;
        let width = (frame_size >> 32) as u32;
        let height = (frame_size & 0xFFFF_FFFF) as u32;

        let fps = match unsafe { mt.GetUINT64(&MF_MT_FRAME_RATE) } {
            Ok(packed) => {
                let num = (packed >> 32) as u32;
                let den = (packed & 0xFFFF_FFFF) as u32;
                if num > 0 && den > 0 {
                    (num as f64 / den as f64).round() as u32
                } else {
                    30
                }
            }
            Err(_) => 30,
        };

        Ok((width, height, fps))
    })();

    // SAFETY: Paired with MFStartup above.
    unsafe {
        let _ = MFShutdown();
    }
    res
}

pub fn get_windows_startup() -> bool {
    let mut hkey = HKEY::default();
    // SAFETY: RegOpenKeyExW opens HKCU Run key for reading.
    let ok = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Run"),
            0,
            KEY_READ,
            &mut hkey,
        )
    };
    if ok.is_err() {
        return false;
    }
    let mut size = 0u32;
    // SAFETY: Querying size of "Lumen" value in HKCU Run key.
    let exists = unsafe { RegQueryValueExW(hkey, w!("Lumen"), None, None, None, Some(&mut size)) };
    // SAFETY: Closing opened registry key.
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    exists.is_ok()
}

pub fn set_windows_startup(enabled: bool) -> Result<(), String> {
    let mut hkey = HKEY::default();
    // SAFETY: RegOpenKeyExW opens HKCU Run key for writing.
    unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Run"),
            0,
            KEY_WRITE,
            &mut hkey,
        )
        .ok()
    }
    .map_err(|e| format!("Failed to open Windows Run registry key: {e}"))?;

    let res = if enabled {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let val_str = format!("\"{}\"", exe.display());
        let mut wide: Vec<u16> = val_str.encode_utf16().collect();
        wide.push(0);
        // SAFETY: wide is a null-terminated UTF-16 slice; byte len is wide.len() * 2.
        let bytes =
            unsafe { std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2) };
        unsafe { RegSetValueExW(hkey, w!("Lumen"), 0, REG_SZ, Some(bytes)).ok() }
            .map_err(|e| format!("Failed to set startup entry: {e}"))
    } else {
        // SAFETY: Deletes "Lumen" startup value if present.
        let _ = unsafe { RegDeleteValueW(hkey, w!("Lumen")) };
        Ok(())
    };

    // SAFETY: Closing opened registry key.
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    res
}
