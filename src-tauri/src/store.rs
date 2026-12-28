use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use windows::core::HSTRING;
use windows::Win32::Media::MediaFoundation::{
    MFCreateSourceReaderFromURL, MFShutdown, MFStartup, MFSTARTUP_LITE, MF_MT_FRAME_RATE,
    MF_MT_FRAME_SIZE, MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct WallpaperItem {
    pub id: String,
    pub title: String,
    pub path: String,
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
    pub fit_mode: String,
    pub playback_speed: f32,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            active_wallpaper_path: None,
            max_fps: 30,
            pause_on_battery: false,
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
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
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

    // If first run and our sample 1080p30 clip exists, seed it so the user has an immediate item to test.
    if items.is_empty() {
        let sample = PathBuf::from(
            r"C:\Users\ghare\.gemini\antigravity\brain\0e437773-d02b-4530-aa55-f889d750b4f6\scratch\test_1080p30.mp4",
        );
        if sample.exists() {
            if let Ok(item) = probe_video_item(&sample) {
                items.push(item);
                let _ = save_library(&items);
            }
        }
    }
    items
}

pub fn save_library(items: &[WallpaperItem]) -> Result<(), String> {
    let path = data_dir().join("library.json");
    let json = serde_json::to_string_pretty(items).map_err(|e| e.to_string())?;
    fs::write(path, json).map_err(|e| e.to_string())
}

pub fn probe_video_item(path: &Path) -> Result<WallpaperItem, String> {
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
        .map(|s| s.to_string_lossy().replace(['_', '-'], " "))
        .unwrap_or_else(|| "Untitled Wallpaper".to_string());

    let (width, height, fps) = probe_mf_metadata(&path_str)?;

    Ok(WallpaperItem {
        id: path_str.clone(),
        title,
        path: path_str,
        width,
        height,
        fps,
        size_bytes: meta.len(),
        is_favourite: false,
    })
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
