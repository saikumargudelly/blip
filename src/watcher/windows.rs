use std::sync::{
    atomic::{AtomicU32, Ordering},
    Arc,
};
use std::thread;
use std::time::Duration;

use windows::core::w;
use windows::Win32::Foundation::{HGLOBAL, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, GetClipboardData, IsClipboardFormatAvailable,
    OpenClipboard, RegisterClipboardFormatW, RemoveClipboardFormatListener,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    PostThreadMessageW, RegisterClassW, TranslateMessage, HWND_MESSAGE, MSG, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_CLIPBOARDUPDATE, WM_QUIT, WNDCLASSW,
};

use crate::db::MAX_ENTRY_BYTES;

use super::{decode_bounded_utf16, should_skip_windows_clipboard, ClipboardIngestor, WatcherGuard};

const CF_UNICODETEXT_U32: u32 = 13;
const OPEN_CLIPBOARD_RETRIES: usize = 5;
const OPEN_CLIPBOARD_RETRY_DELAY: Duration = Duration::from_millis(10);

struct ClipboardLockGuard;

impl Drop for ClipboardLockGuard {
    fn drop(&mut self) {
        // SAFETY: Paired with successful `OpenClipboard`.
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

struct GlobalLockGuard(HGLOBAL);

impl Drop for GlobalLockGuard {
    fn drop(&mut self) {
        // SAFETY: Paired with non-null `GlobalLock(self.0)`. Dropped before `ClipboardLockGuard`.
        unsafe {
            let _ = GlobalUnlock(self.0);
        }
    }
}

pub fn post_quit_to_thread(thread_id: u32) {
    // SAFETY: `PostThreadMessageW` is thread-safe for posting `WM_QUIT`.
    unsafe {
        let _ = PostThreadMessageW(thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
    }
}

pub fn start_watcher(ingestor: ClipboardIngestor) -> Result<WatcherGuard, String> {
    let thread_id = Arc::new(AtomicU32::new(0));
    let thread_id_worker = Arc::clone(&thread_id);

    let join_handle = thread::Builder::new()
        .name("blip-watcher-windows".to_owned())
        .spawn(move || {
            run_windows_watcher_loop(&ingestor, &thread_id_worker);
        })
        .map_err(|e| format!("failed to spawn Windows clipboard watcher: {e}"))?;

    Ok(WatcherGuard {
        thread_id,
        ignored_keywords: std::sync::Arc::default(),
        excluded_apps: std::sync::Arc::default(),
        join_handle: Some(join_handle),
    })
}

unsafe extern "system" fn watcher_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn run_windows_watcher_loop(ingestor: &ClipboardIngestor, thread_id_out: &AtomicU32) {
    // SAFETY: Dedicated Win32 `HWND_MESSAGE` window and message loop on `blip-watcher-windows`.
    unsafe {
        thread_id_out.store(GetCurrentThreadId(), Ordering::Release);

        let class_name = w!("BlipClipboardWatcherClass");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(watcher_wnd_proc),
            lpszClassName: class_name,
            ..Default::default()
        };
        RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class_name,
            w!("BlipClipboardWatcher"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            None,
            None,
            None,
        );
        if hwnd.0 == 0 {
            return;
        }

        if AddClipboardFormatListener(hwnd).is_err() {
            let _ = DestroyWindow(hwnd);
            return;
        }

        let fmt_exclude =
            RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
        let fmt_can_include = RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory"));

        let mut msg = MSG::default();
        loop {
            let ret = GetMessageW(&mut msg, HWND(0), 0, 0).0;
            if ret <= 0 {
                break;
            }
            if msg.message == WM_CLIPBOARDUPDATE {
                handle_clipboard_update(hwnd, fmt_exclude, fmt_can_include, ingestor);
            } else {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        let _ = RemoveClipboardFormatListener(hwnd);
        let _ = DestroyWindow(hwnd);
    }
}

fn open_clipboard_with_retry(hwnd: HWND) -> Option<ClipboardLockGuard> {
    for attempt in 0..OPEN_CLIPBOARD_RETRIES {
        // SAFETY: Standard Win32 `OpenClipboard` call.
        if unsafe { OpenClipboard(hwnd) }.is_ok() {
            return Some(ClipboardLockGuard);
        }
        if attempt + 1 < OPEN_CLIPBOARD_RETRIES {
            thread::sleep(OPEN_CLIPBOARD_RETRY_DELAY);
        }
    }
    None
}

unsafe fn with_locked_clipboard_bytes<T>(
    format: u32,
    min_bytes: usize,
    max_bytes: usize,
    f: impl FnOnce(&[u8]) -> T,
) -> Option<T> {
    if IsClipboardFormatAvailable(format).is_err() {
        return None;
    }
    let handle = GetClipboardData(format).ok()?;
    let hmem = HGLOBAL(handle.0 as *mut core::ffi::c_void);
    if hmem.0.is_null() {
        return None;
    }
    let byte_size = GlobalSize(hmem);
    if byte_size < min_bytes || byte_size > max_bytes {
        return None;
    }
    let ptr = GlobalLock(hmem);
    if ptr.is_null() {
        return None;
    }
    let _lock = GlobalLockGuard(hmem);
    let bytes = std::slice::from_raw_parts(ptr as *const u8, byte_size);
    Some(f(bytes))
}

fn read_can_include_history_flag(fmt_can_include: u32) -> Option<u32> {
    if fmt_can_include == 0 {
        return None;
    }
    // SAFETY: Caller holds `OpenClipboard`.
    unsafe {
        if IsClipboardFormatAvailable(fmt_can_include).is_err() {
            return None;
        }
        // Fail-closed (`Some(0)`) if format is present but unreadable or < 4 bytes.
        with_locked_clipboard_bytes(fmt_can_include, std::mem::size_of::<u32>(), 64, |bytes| {
            u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
        })
        .or(Some(0))
    }
}

fn handle_clipboard_update(
    hwnd: HWND,
    fmt_exclude: u32,
    fmt_can_include: u32,
    ingestor: &ClipboardIngestor,
) {
    if ingestor.should_ignore_event() {
        return;
    }
    let Some(_clipboard_guard) = open_clipboard_with_retry(hwnd) else {
        return;
    };

    // SAFETY: `_clipboard_guard` holds the Win32 clipboard open for the duration of this scope.
    unsafe {
        let exclude = fmt_exclude != 0 && IsClipboardFormatAvailable(fmt_exclude).is_ok();
        let can_include = read_can_include_history_flag(fmt_can_include);
        if should_skip_windows_clipboard(exclude, can_include) {
            return;
        }

        with_locked_clipboard_bytes(CF_UNICODETEXT_U32, 2, (MAX_ENTRY_BYTES + 1) * 2, |bytes| {
            let unit_count = bytes.len() / 2;
            let mut units = Vec::with_capacity(unit_count);
            for chunk in bytes.as_chunks::<2>().0 {
                let u = u16::from_ne_bytes([chunk[0], chunk[1]]);
                if u == 0 {
                    break;
                }
                units.push(u);
            }
            if let Some(text) = decode_bounded_utf16(&units) {
                drop(units);
                let _ = ingestor.ingest_text(&text);
                drop(text);
            }
        });
    }
}
