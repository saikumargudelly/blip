use std::path::Path;

use windows::core::{w, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

pub(super) fn has_concealed_format() -> bool {
    // SAFETY: `RegisterClipboardFormatW` and `IsClipboardFormatAvailable` are thread-safe Win32 queries.
    unsafe {
        let fmt_exclude =
            RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
        if fmt_exclude != 0 && IsClipboardFormatAvailable(fmt_exclude).is_ok() {
            return true;
        }

        let fmt_viewer_ignore = RegisterClipboardFormatW(w!("Clipboard Viewer Ignore"));
        if fmt_viewer_ignore != 0 && IsClipboardFormatAvailable(fmt_viewer_ignore).is_ok() {
            return true;
        }

        let fmt_can_include = RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory"));
        if fmt_can_include != 0
            && IsClipboardFormatAvailable(fmt_can_include).is_ok()
            && !is_can_include_allowed(fmt_can_include)
        {
            return true;
        }
    }
    false
}

unsafe fn is_can_include_allowed(fmt_can_include: u32) -> bool {
    if OpenClipboard(HWND(0)).is_err() {
        return true;
    }
    let allowed = (|| {
        let Ok(handle) = GetClipboardData(fmt_can_include) else {
            return false;
        };
        let hmem = HGLOBAL(handle.0 as *mut core::ffi::c_void);
        if hmem.0.is_null() || GlobalSize(hmem) < std::mem::size_of::<u32>() {
            return false;
        }
        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            return false;
        }
        let bytes = std::slice::from_raw_parts(ptr as *const u8, std::mem::size_of::<u32>());
        let flag = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let _ = GlobalUnlock(hmem);
        flag != 0
    })();
    let _ = CloseClipboard();
    allowed
}

pub(super) fn focused_app_identifiers() -> Vec<String> {
    // SAFETY: Standard Win32 foreground window and process image name query.
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0 == 0 {
            return Vec::new();
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return Vec::new();
        }
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return Vec::new();
        };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_FORMAT(0),
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok || len == 0 {
            return Vec::new();
        }
        let full_path = String::from_utf16_lossy(&buf[..len as usize]);
        Path::new(&full_path)
            .file_name()
            .map(|name| vec![name.to_string_lossy().into_owned()])
            .unwrap_or_default()
    }
}
