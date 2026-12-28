use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

const PIPE_PATH: &str = r"\\.\pipe\LumenRendererPipe";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct MonitorStatus {
    pub index: usize,
    pub name: String,
    pub is_primary: bool,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct RendererStatus {
    pub playing: bool,
    pub is_shader: bool,
    pub paused: bool,
    pub manual_paused: bool,
    pub pause_reason: String,
    pub video_path: Option<String>,
    pub fps_cap: u32,
    pub pause_on_battery: bool,
    pub pause_on_occlusion: bool,
    pub cpu_pct: f64,
    pub working_set_mb: f64,
    pub private_bytes_mb: f64,
    pub gpu_local_mb: f64,
    pub gpu_shared_mb: f64,
    pub adapter_name: String,
    pub monitors: Vec<MonitorStatus>,
}

#[derive(Debug, Deserialize)]
pub struct PipeResponse {
    pub ok: bool,
    pub error: Option<String>,
    pub status: Option<RendererStatus>,
}

pub fn send_raw(json_line: &str) -> Result<PipeResponse, String> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(PIPE_PATH)
        .map_err(|e| format!("Renderer pipe unavailable: {e}"))?;

    file.write_all(json_line.as_bytes())
        .map_err(|e| format!("Pipe write failed: {e}"))?;
    file.write_all(b"\n")
        .map_err(|e| format!("Pipe newline write failed: {e}"))?;
    file.flush().map_err(|e| format!("Pipe flush failed: {e}"))?;

    let mut reader = BufReader::new(file);
    let mut resp_line = String::new();
    reader
        .read_line(&mut resp_line)
        .map_err(|e| format!("Pipe read failed: {e}"))?;

    serde_json::from_str::<PipeResponse>(resp_line.trim())
        .map_err(|e| format!("Invalid pipe response JSON: {e}"))
}

pub fn is_renderer_alive() -> bool {
    send_raw(r#"{"cmd":"status"}"#).is_ok()
}

pub fn ensure_renderer_running(
    initial_video: &str,
    fps_cap: u32,
    pause_on_battery: bool,
) -> Result<(), String> {
    if is_renderer_alive() {
        return Ok(());
    }

    let exe = find_renderer_exe()?;
    let mut cmd = Command::new(&exe);
    cmd.arg(initial_video)
        .arg("--fps")
        .arg(fps_cap.max(1).to_string());
    if pause_on_battery {
        cmd.arg("--pause-on-battery");
    }
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.spawn()
        .map_err(|e| format!("Failed to launch {}: {e}", exe.display()))?;

    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline {
        if is_renderer_alive() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(80));
    }
    Err("Timed out waiting for lumen-renderer pipe".into())
}

pub fn load_video(
    path: &str,
    fps_cap: u32,
    pause_on_battery: bool,
    fit_mode: &str,
    speed: f32,
) -> Result<(), String> {
    if !is_renderer_alive() {
        ensure_renderer_running(path, fps_cap, pause_on_battery)?;
        if fit_mode != "Fill" {
            let _ = set_fit_mode(fit_mode);
        }
        if (speed - 1.0).abs() > 0.01 {
            let _ = set_speed(speed);
        }
        return Ok(());
    }
    let payload = serde_json::json!({
        "cmd": "load_video",
        "path": path,
        "fit_mode": fit_mode,
        "speed": speed
    })
    .to_string();
    let resp = send_raw(&payload)?;
    if resp.ok {
        Ok(())
    } else {
        Err(resp.error.unwrap_or_else(|| "Failed to load video".into()))
    }
}

pub fn load_shader(path: &str, fps_cap: u32, pause_on_battery: bool) -> Result<(), String> {
    if !is_renderer_alive() {
        return ensure_renderer_running(path, fps_cap, pause_on_battery);
    }
    let payload = serde_json::json!({ "cmd": "load_shader", "path": path }).to_string();
    let resp = send_raw(&payload)?;
    if resp.ok {
        Ok(())
    } else {
        Err(resp.error.unwrap_or_else(|| "Failed to load shader".into()))
    }
}

pub fn set_fps(fps: u32) -> Result<(), String> {
    let payload = serde_json::json!({ "cmd": "set_fps", "fps": fps }).to_string();
    let resp = send_raw(&payload)?;
    if resp.ok {
        Ok(())
    } else {
        Err(resp.error.unwrap_or_else(|| "Failed to set FPS".into()))
    }
}

pub fn set_pause_on_battery(enabled: bool) -> Result<(), String> {
    let payload = serde_json::json!({ "cmd": "set_pause_on_battery", "enabled": enabled }).to_string();
    let resp = send_raw(&payload)?;
    if resp.ok {
        Ok(())
    } else {
        Err(resp.error.unwrap_or_else(|| "Failed to set battery pause".into()))
    }
}

pub fn set_pause_on_occlusion(enabled: bool) -> Result<(), String> {
    let payload = serde_json::json!({ "cmd": "set_pause_on_occlusion", "enabled": enabled }).to_string();
    let resp = send_raw(&payload)?;
    if resp.ok {
        Ok(())
    } else {
        Err(resp.error.unwrap_or_else(|| "Failed to set occlusion pause".into()))
    }
}

pub fn set_fit_mode(fit_mode: &str) -> Result<(), String> {
    let payload = serde_json::json!({ "cmd": "set_fit_mode", "fit_mode": fit_mode }).to_string();
    let resp = send_raw(&payload)?;
    if resp.ok {
        Ok(())
    } else {
        Err(resp.error.unwrap_or_else(|| "Failed to set fit mode".into()))
    }
}

pub fn set_speed(speed: f32) -> Result<(), String> {
    let payload = serde_json::json!({ "cmd": "set_speed", "speed": speed }).to_string();
    let resp = send_raw(&payload)?;
    if resp.ok {
        Ok(())
    } else {
        Err(resp.error.unwrap_or_else(|| "Failed to set speed".into()))
    }
}

pub fn pause() -> Result<(), String> {
    let resp = send_raw(r#"{"cmd":"pause"}"#)?;
    if resp.ok {
        Ok(())
    } else {
        Err(resp.error.unwrap_or_else(|| "Pause failed".into()))
    }
}

pub fn resume() -> Result<(), String> {
    let resp = send_raw(r#"{"cmd":"resume"}"#)?;
    if resp.ok {
        Ok(())
    } else {
        Err(resp.error.unwrap_or_else(|| "Resume failed".into()))
    }
}

pub fn get_status() -> Result<RendererStatus, String> {
    let resp = send_raw(r#"{"cmd":"status"}"#)?;
    resp.status.ok_or_else(|| {
        resp.error
            .unwrap_or_else(|| "Status missing from renderer response".into())
    })
}

pub fn quit_renderer() {
    let _ = send_raw(r#"{"cmd":"quit"}"#);
}

fn find_renderer_exe() -> Result<PathBuf, String> {
    if let Ok(cur) = std::env::current_exe() {
        if let Some(dir) = cur.parent() {
            let sibling = dir.join("lumen-renderer.exe");
            if sibling.exists() {
                return Ok(sibling);
            }
        }
    }
    let release = PathBuf::from(r"c:\Lumen\target\release\lumen-renderer.exe");
    if release.exists() {
        return Ok(release);
    }
    let debug = PathBuf::from(r"c:\Lumen\target\debug\lumen-renderer.exe");
    if debug.exists() {
        return Ok(debug);
    }
    Err("Could not locate lumen-renderer.exe".into())
}
