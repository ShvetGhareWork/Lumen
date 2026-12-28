use windows::core::{w, Error, Result};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::InvalidateRect;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, FindWindowW, GetClientRect, SendMessageTimeoutW, SetParent,
    SetWindowPos, ShowWindow, SystemParametersInfoW, HWND_BOTTOM, SMTO_NORMAL, SPIF_SENDCHANGE,
    SPI_GETDESKWALLPAPER, SPI_SETDESKWALLPAPER, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_SHOWNOACTIVATE,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopMode {
    /// Windows 11 24H2+ where SHELLDLL_DefView is a direct child of Progman.
    Win11RaisedProgman,
    /// Windows 10 / Windows 11 <= 23H2 where SHELLDLL_DefView sits inside a top-level WorkerW.
    ClassicWorkerW,
}

#[derive(Debug, Clone, Copy)]
pub struct DesktopHost {
    pub progman: HWND,
    pub target_parent: HWND,
    pub defview: HWND,
    pub mode: DesktopMode,
    pub width: i32,
    pub height: i32,
}

/// Discovers the desktop wallpaper host window for both Windows 11 24H2+ and classic Windows 10/11.
pub fn find_desktop_host() -> Result<DesktopHost> {
    // SAFETY: FindWindowW is a standard Win32 lookup with static null-terminated UTF-16 class name.
    let progman = unsafe { FindWindowW(w!("Progman"), None)? };

    // Ask Explorer/Progman to spawn the WorkerW wallpaper layer (undocumented 0x052C).
    // Safe to send even if WorkerW already exists; 1000ms timeout prevents hanging if Explorer is busy.
    let mut _result = 0usize;
    // SAFETY: progman is a valid HWND returned by FindWindowW; _result is a valid stack mut ref.
    unsafe {
        let _ = SendMessageTimeoutW(
            progman,
            0x052C,
            WPARAM(0x0000_000D),
            LPARAM(0x0000_0001),
            SMTO_NORMAL,
            1000,
            Some(&mut _result),
        );
    }

    // Check if SHELLDLL_DefView is a direct child of Progman (Windows 11 24H2+ / 26H2+ behavior).
    // SAFETY: progman is a valid HWND; FindWindowExW returns Err if not found.
    if let Ok(defview) = unsafe { FindWindowExW(progman, None, w!("SHELLDLL_DefView"), None) } {
        // On 24H2+, Progman may also have a WorkerW child behind SHELLDLL_DefView.
        // Prefer parenting to that WorkerW child if present; otherwise parent directly to Progman
        // and place our window immediately below SHELLDLL_DefView in Z-order.
        let worker_child = unsafe { FindWindowExW(progman, None, w!("WorkerW"), None) }.ok();

        let mut rect = RECT::default();
        // SAFETY: progman is a valid HWND and rect is a valid stack RECT.
        unsafe { GetClientRect(progman, &mut rect)? };
        let width = (rect.right - rect.left).max(1);
        let height = (rect.bottom - rect.top).max(1);

        let target_parent = match worker_child {
            Some(worker) => {
                // Ensure the WorkerW child is visible, covers Progman, and sits behind SHELLDLL_DefView.
                // SAFETY: worker and defview are valid child HWNDs of progman.
                unsafe {
                    let _ = ShowWindow(worker, SW_SHOWNOACTIVATE);
                    let _ = SetWindowPos(
                        worker,
                        defview,
                        0,
                        0,
                        width,
                        height,
                        SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    );
                }
                worker
            }
            None => progman,
        };

        return Ok(DesktopHost {
            progman,
            target_parent,
            defview,
            mode: DesktopMode::Win11RaisedProgman,
            width,
            height,
        });
    }

    // Classic mode (Windows 10 / Windows 11 <= 23H2):
    // Find the top-level WorkerW that contains SHELLDLL_DefView, then get the next WorkerW behind it.
    let mut state = EnumState {
        defview: HWND::default(),
        worker_with_defview: HWND::default(),
    };
    // SAFETY: EnumWindows invokes enum_worker_proc synchronously on this thread with a pointer to `state`.
    unsafe {
        EnumWindows(
            Some(enum_worker_proc),
            LPARAM(&mut state as *mut EnumState as isize),
        )?;
    }

    if state.worker_with_defview.0.is_null() {
        return Err(Error::from_win32());
    }

    // SAFETY: state.worker_with_defview is a valid top-level HWND found by EnumWindows.
    let wallpaper_worker =
        unsafe { FindWindowExW(None, state.worker_with_defview, w!("WorkerW"), None)? };

    let mut rect = RECT::default();
    // SAFETY: wallpaper_worker is a valid HWND and rect is a valid stack RECT.
    unsafe { GetClientRect(wallpaper_worker, &mut rect)? };
    let width = (rect.right - rect.left).max(1);
    let height = (rect.bottom - rect.top).max(1);

    Ok(DesktopHost {
        progman,
        target_parent: wallpaper_worker,
        defview: state.defview,
        mode: DesktopMode::ClassicWorkerW,
        width,
        height,
    })
}

/// Parents `child_hwnd` into the discovered desktop host behind desktop icons.
pub fn attach_to_desktop(child_hwnd: HWND, host: &DesktopHost) -> Result<()> {
    // SAFETY: child_hwnd and host.target_parent are valid HWNDs owned by the current/desktop session.
    unsafe {
        SetParent(child_hwnd, host.target_parent)?;
    }

    // If parented directly to Progman (24H2+ without WorkerW child), place immediately behind SHELLDLL_DefView.
    // If parented to WorkerW, place at the bottom/fill of WorkerW.
    let z_after = if host.target_parent == host.progman {
        host.defview
    } else {
        HWND_BOTTOM
    };

    // SAFETY: child_hwnd and z_after are valid HWNDs / pseudo-HWNDs.
    unsafe {
        SetWindowPos(
            child_hwnd,
            z_after,
            0,
            0,
            host.width,
            host.height,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )?;
        let _ = ShowWindow(child_hwnd, SW_SHOWNOACTIVATE);
    }

    Ok(())
}

/// Captures the current static desktop wallpaper path so it can be restored cleanly on exit.
pub fn get_current_wallpaper_path() -> Vec<u16> {
    let mut buf = vec![0u16; 260];
    // SAFETY: buf is a valid mutable UTF-16 buffer of length 260; SPI_GETDESKWALLPAPER writes up to MAX_PATH chars.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETDESKWALLPAPER,
            buf.len() as u32,
            Some(buf.as_mut_ptr() as *mut _),
            Default::default(),
        )
    };
    if ok.is_err() {
        buf.clear();
        buf.push(0);
    }
    buf
}

/// Restores the user's normal static wallpaper and forces a desktop repaint on exit.
pub fn restore_normal_wallpaper(saved_path: &[u16], progman: HWND) {
    if !saved_path.is_empty() {
        // SAFETY: saved_path is a null-terminated UTF-16 buffer; SPIF_SENDCHANGE notifies Explorer without rewriting INI.
        let _ = unsafe {
            SystemParametersInfoW(
                SPI_SETDESKWALLPAPER,
                0,
                Some(saved_path.as_ptr() as *mut _),
                SPIF_SENDCHANGE,
            )
        };
    }
    if !progman.0.is_null() {
        // SAFETY: progman is a window handle; InvalidateRect safely requests a repaint if still valid.
        unsafe {
            let _ = InvalidateRect(progman, None, true);
        }
    }
}

struct EnumState {
    defview: HWND,
    worker_with_defview: HWND,
}

unsafe extern "system" fn enum_worker_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: lparam is a valid pointer to EnumState passed synchronously by EnumWindows.
    let state = &mut *(lparam.0 as *mut EnumState);
    if let Ok(defview) = FindWindowExW(hwnd, None, w!("SHELLDLL_DefView"), None) {
        state.defview = defview;
        state.worker_with_defview = hwnd;
        return BOOL(0); // Stop enumeration
    }
    BOOL(1) // Continue
}
