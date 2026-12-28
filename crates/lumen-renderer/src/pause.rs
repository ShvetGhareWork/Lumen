use std::ffi::c_void;
use std::mem::size_of;

use windows::core::GUID;
use windows::Win32::Foundation::{BOOL, HANDLE, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::System::Power::{
    GetSystemPowerStatus, RegisterPowerSettingNotification, UnregisterPowerSettingNotification,
    HPOWERNOTIFY, POWERBROADCAST_SETTING, SYSTEM_POWER_STATUS,
};

// Standard Win32 power setting GUIDs (from winnt.h / poclass.h).
const GUID_CONSOLE_DISPLAY_STATE: GUID = GUID::from_u128(0x6FE69556_704A_47A0_8F24_C28D936FDA47);
const GUID_ACDC_POWER_SOURCE: GUID = GUID::from_u128(0x5D3E9A59_E9D5_4B00_A6BD_FF34FF516548);
use windows::Win32::System::RemoteDesktop::{
    WTSRegisterSessionNotification, WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowLongW, GetWindowRect, GetWindowTextW, IsIconic,
    IsWindowVisible, IsZoomed, DEVICE_NOTIFY_WINDOW_HANDLE, GWL_EXSTYLE, PBT_POWERSETTINGCHANGE,
    WM_POWERBROADCAST, WM_WTSSESSION_CHANGE, WS_EX_TOOLWINDOW, WTS_SESSION_LOCK,
    WTS_SESSION_UNLOCK,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PauseReasons {
    pub covering_window: Option<String>,
    pub session_locked: bool,
    pub display_off: bool,
    pub on_battery: bool,
}

impl PauseReasons {
    pub fn any(&self) -> bool {
        self.covering_window.is_some()
            || self.session_locked
            || self.display_off
            || self.on_battery
    }

    pub fn describe(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(win) = &self.covering_window {
            parts.push(format!("fullscreen/maximized window: {win}"));
        }
        if self.session_locked {
            parts.push("lock screen".to_string());
        }
        if self.display_off {
            parts.push("display off".to_string());
        }
        if self.on_battery {
            parts.push("on battery".to_string());
        }
        if parts.is_empty() {
            "active".to_string()
        } else {
            parts.join(" + ")
        }
    }
}

pub struct PauseMonitor {
    hwnd: HWND,
    pause_on_battery: bool,
    wts_registered: bool,
    display_notify: Option<HPOWERNOTIFY>,
    acdc_notify: Option<HPOWERNOTIFY>,
    pub reasons: PauseReasons,
}

impl PauseMonitor {
    pub fn new(hwnd: HWND, pause_on_battery: bool) -> Self {
        // SAFETY: hwnd is a valid window owned by this thread.
        let wts_registered =
            unsafe { WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) }.is_ok();

        // SAFETY: GUID_CONSOLE_DISPLAY_STATE is a valid static GUID and hwnd is valid.
        let display_notify = unsafe {
            RegisterPowerSettingNotification(
                HANDLE(hwnd.0),
                &GUID_CONSOLE_DISPLAY_STATE,
                DEVICE_NOTIFY_WINDOW_HANDLE,
            )
        }
        .ok();

        let mut on_battery = false;
        let acdc_notify = if pause_on_battery {
            let mut status = SYSTEM_POWER_STATUS::default();
            // SAFETY: status is a valid stack SYSTEM_POWER_STATUS.
            if unsafe { GetSystemPowerStatus(&mut status) }.is_ok() {
                on_battery = status.ACLineStatus == 0;
            }
            // SAFETY: GUID_ACDC_POWER_SOURCE is a valid static GUID and hwnd is valid.
            unsafe {
                RegisterPowerSettingNotification(
                    HANDLE(hwnd.0),
                    &GUID_ACDC_POWER_SOURCE,
                    DEVICE_NOTIFY_WINDOW_HANDLE,
                )
            }
            .ok()
        } else {
            None
        };

        Self {
            hwnd,
            pause_on_battery,
            wts_registered,
            display_notify,
            acdc_notify,
            reasons: PauseReasons {
                on_battery,
                ..Default::default()
            },
        }
    }

    pub fn handle_message(&mut self, msg: u32, wparam: WPARAM, lparam: LPARAM) {
        match msg {
            WM_WTSSESSION_CHANGE => {
                let code = wparam.0 as u32;
                if code == WTS_SESSION_LOCK {
                    self.reasons.session_locked = true;
                } else if code == WTS_SESSION_UNLOCK {
                    self.reasons.session_locked = false;
                }
            }
            WM_POWERBROADCAST => {
                if wparam.0 as u32 == PBT_POWERSETTINGCHANGE && lparam.0 != 0 {
                    // SAFETY: For PBT_POWERSETTINGCHANGE, lparam points to a valid POWERBROADCAST_SETTING.
                    let setting = unsafe { &*(lparam.0 as *const POWERBROADCAST_SETTING) };
                    if setting.DataLength >= 4 {
                        // SAFETY: DataLength >= 4 guarantees at least 4 bytes at setting.Data.as_ptr().
                        let val =
                            unsafe { std::ptr::read_unaligned(setting.Data.as_ptr() as *const u32) };
                        if setting.PowerSetting == GUID_CONSOLE_DISPLAY_STATE {
                            // 0 = Off, 1 = On, 2 = Dimmed
                            self.reasons.display_off = val == 0;
                        } else if self.pause_on_battery
                            && setting.PowerSetting == GUID_ACDC_POWER_SOURCE
                        {
                            // 0 = AC, 1 = DC (Battery), 2 = Short-term DC
                            self.reasons.on_battery = val != 0;
                        }
                    }
                }
            }
            _ => {}
        }
    }

    pub fn refresh_window_occlusion(&mut self, monitor_rect: RECT) {
        self.reasons.covering_window = has_covering_window(monitor_rect);
    }
}

impl Drop for PauseMonitor {
    fn drop(&mut self) {
        if self.wts_registered {
            // SAFETY: Paired with WTSRegisterSessionNotification in PauseMonitor::new.
            let _ = unsafe { WTSUnRegisterSessionNotification(self.hwnd) };
        }
        if let Some(h) = self.display_notify.take() {
            // SAFETY: h was returned by RegisterPowerSettingNotification.
            let _ = unsafe { UnregisterPowerSettingNotification(h) };
        }
        if let Some(h) = self.acdc_notify.take() {
            // SAFETY: h was returned by RegisterPowerSettingNotification.
            let _ = unsafe { UnregisterPowerSettingNotification(h) };
        }
    }
}

struct OcclusionSearch {
    monitor: RECT,
    found: Option<String>,
}

fn has_covering_window(monitor: RECT) -> Option<String> {
    let mut search = OcclusionSearch {
        monitor,
        found: None,
    };
    // SAFETY: EnumWindows invokes enum_occlusion_proc synchronously on this thread.
    let _ = unsafe {
        EnumWindows(
            Some(enum_occlusion_proc),
            LPARAM(&mut search as *mut OcclusionSearch as isize),
        )
    };
    search.found
}

unsafe extern "system" fn enum_occlusion_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: lparam points to OcclusionSearch on the stack of has_covering_window.
    let search = &mut *(lparam.0 as *mut OcclusionSearch);

    if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
        return BOOL(1);
    }

    // Ignore cloaked UWP/virtual-desktop windows.
    let mut cloaked: u32 = 0;
    if DwmGetWindowAttribute(
        hwnd,
        DWMWA_CLOAKED,
        &mut cloaked as *mut u32 as *mut c_void,
        size_of::<u32>() as u32,
    )
    .is_ok()
        && cloaked != 0
    {
        return BOOL(1);
    }

    let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
        return BOOL(1);
    }

    let mut cls_buf = [0u16; 64];
    let cls_len = GetClassNameW(hwnd, &mut cls_buf);
    let cls = if cls_len > 0 {
        String::from_utf16_lossy(&cls_buf[..cls_len as usize])
    } else {
        String::new()
    };
    if matches!(
        cls.as_str(),
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "Windows.UI.Core.CoreWindow"
    ) {
        return BOOL(1);
    }

    let mut rect = RECT::default();
    if GetWindowRect(hwnd, &mut rect).is_err() {
        return BOOL(1);
    }
    let w = rect.right - rect.left;
    let h = rect.bottom - rect.top;
    if w <= 0 || h <= 0 {
        return BOOL(1);
    }

    // Check if the window intersects this monitor meaningfully.
    let inter_w = (rect.right.min(search.monitor.right) - rect.left.max(search.monitor.left)).max(0);
    let inter_h = (rect.bottom.min(search.monitor.bottom) - rect.top.max(search.monitor.top)).max(0);
    if inter_w == 0 || inter_h == 0 {
        return BOOL(1);
    }

    let is_maximized = IsZoomed(hwnd).as_bool();
    let covers_monitor = rect.left <= search.monitor.left
        && rect.top <= search.monitor.top
        && rect.right >= search.monitor.right
        && rect.bottom >= search.monitor.bottom;

    if is_maximized || covers_monitor {
        let mut title_buf = [0u16; 128];
        let title_len = GetWindowTextW(hwnd, &mut title_buf);
        let title = if title_len > 0 {
            String::from_utf16_lossy(&title_buf[..title_len as usize])
        } else {
            "<untitled>".to_string()
        };
        search.found = Some(format!("\"{title}\" [class={cls}]"));
        return BOOL(0);
    }

    BOOL(1)
}
