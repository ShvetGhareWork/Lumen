use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use windows::core::w;
use windows::Win32::Foundation::{CloseHandle, ERROR_PIPE_CONNECTED, HANDLE, LPARAM, WPARAM};
use windows::Win32::Storage::FileSystem::{
    FlushFileBuffers, ReadFile, WriteFile, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_MESSAGE,
    PIPE_TYPE_MESSAGE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_APP};

pub const PIPE_NAME_STR: &str = r"\\.\pipe\LumenRendererPipe";
pub const WM_PIPE_CMD: u32 = WM_APP + 1;

#[derive(Debug, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum PipeRequest {
    LoadVideo {
        path: String,
        #[serde(default)]
        fit_mode: Option<String>,
        #[serde(default)]
        speed: Option<f32>,
    },
    LoadShader {
        path: String,
    },
    Pause,
    Resume,
    SetFps { fps: u32 },
    SetFitMode { fit_mode: String },
    SetSpeed { speed: f32 },
    SetPauseOnBattery { enabled: bool },
    SetPauseOnOcclusion { enabled: bool },
    Status,
    Quit,
}

#[derive(Debug, Serialize)]
pub struct PipeResponse {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<RendererStatus>,
}

#[derive(Debug, Serialize, Clone)]
pub struct MonitorStatus {
    pub index: usize,
    pub name: String,
    pub is_primary: bool,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Serialize, Clone)]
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

pub struct PendingPipeCommand {
    pub req: PipeRequest,
    pub reply_tx: mpsc::SyncSender<PipeResponse>,
}

pub fn start_pipe_server(main_thread_id: u32) -> Receiver<PendingPipeCommand> {
    let (tx, rx): (Sender<PendingPipeCommand>, Receiver<PendingPipeCommand>) = mpsc::channel();
    let tx = Mutex::new(tx);

    std::thread::Builder::new()
        .name("lumen-pipe-server".into())
        .spawn(move || {
            let pipe_name = w!(r"\\.\pipe\LumenRendererPipe");
            loop {
                // SAFETY: CreateNamedPipeW creates a standard duplex message-mode named pipe instance.
                let pipe = unsafe {
                    CreateNamedPipeW(
                        pipe_name,
                        PIPE_ACCESS_DUPLEX,
                        PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT,
                        PIPE_UNLIMITED_INSTANCES,
                        4096,
                        4096,
                        0,
                        None,
                    )
                };
                if pipe.is_invalid() {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                    continue;
                }

                // SAFETY: ConnectNamedPipe blocks until a client connects or ERROR_PIPE_CONNECTED.
                let connected = unsafe { ConnectNamedPipe(pipe, None) };
                let ok = connected.is_ok()
                    || windows::core::Error::from_win32().code()
                        == ERROR_PIPE_CONNECTED.to_hresult();

                if ok {
                    handle_pipe_client(pipe, &tx, main_thread_id);
                    // SAFETY: FlushFileBuffers and DisconnectNamedPipe complete the client session.
                    unsafe {
                        let _ = FlushFileBuffers(pipe);
                        let _ = DisconnectNamedPipe(pipe);
                    }
                }

                // SAFETY: CloseHandle releases this pipe instance handle.
                unsafe {
                    let _ = CloseHandle(pipe);
                }
            }
        })
        .expect("spawn pipe server thread");

    rx
}

fn handle_pipe_client(
    pipe: HANDLE,
    tx: &Mutex<Sender<PendingPipeCommand>>,
    main_thread_id: u32,
) {
    let mut buf = [0u8; 4096];
    let mut bytes_read = 0u32;
    // SAFETY: pipe is a connected HANDLE and buf is a valid mutable byte slice.
    let read_res = unsafe { ReadFile(pipe, Some(&mut buf), Some(&mut bytes_read), None) };
    if read_res.is_err() || bytes_read == 0 {
        return;
    }

    let raw = String::from_utf8_lossy(&buf[..bytes_read as usize]);
    let resp = match serde_json::from_str::<PipeRequest>(raw.trim()) {
        Ok(req) => {
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            let sent = tx
                .lock()
                .ok()
                .and_then(|guard| guard.send(PendingPipeCommand { req, reply_tx }).ok())
                .is_some();
            if sent {
                // Wake the main renderer thread immediately even if it is sleeping in MsgWaitForMultipleObjects.
                // SAFETY: PostThreadMessageW safely posts WM_PIPE_CMD to the main thread.
                unsafe {
                    let _ = PostThreadMessageW(main_thread_id, WM_PIPE_CMD, WPARAM(0), LPARAM(0));
                }
                reply_rx
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .unwrap_or_else(|_| PipeResponse {
                        ok: false,
                        error: Some("Renderer timed out handling command".into()),
                        status: None,
                    })
            } else {
                PipeResponse {
                    ok: false,
                    error: Some("Renderer command channel closed".into()),
                    status: None,
                }
            }
        }
        Err(e) => PipeResponse {
            ok: false,
            error: Some(format!("Invalid JSON command: {e}")),
            status: None,
        },
    };

    if let Ok(mut json) = serde_json::to_string(&resp) {
        json.push('\n');
        let mut written = 0u32;
        // SAFETY: pipe is connected and json bytes are valid for the duration of WriteFile.
        unsafe {
            let _ = WriteFile(pipe, Some(json.as_bytes()), Some(&mut written), None);
        }
    }
}
