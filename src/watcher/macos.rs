use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::thread;
use std::time::Duration;

use objc2::rc::autoreleasepool;
use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString};

use crate::db::{ClipboardStore, MAX_ENTRY_BYTES};

use super::{is_concealed_macos_types, ClipboardIngestor, SuppressionRegistry, WatcherGuard};

const MACOS_POLL_INTERVAL: Duration = Duration::from_millis(250);

pub fn start_watcher(
    db_path: PathBuf,
    suppression: Arc<SuppressionRegistry>,
    on_change: Option<Arc<dyn Fn() + Send + Sync>>,
) -> Result<WatcherGuard, String> {
    let store = ClipboardStore::open(&db_path)?;
    let ingestor = ClipboardIngestor::new(store, suppression, on_change);
    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_worker = Arc::clone(&stop_flag);

    let join_handle = thread::Builder::new()
        .name("blip-watcher-macos".to_owned())
        .spawn(move || {
            run_macos_watcher_loop(&ingestor, &stop_worker);
        })
        .map_err(|e| format!("failed to spawn macOS clipboard watcher: {e}"))?;

    Ok(WatcherGuard {
        stop_flag,
        join_handle: Some(join_handle),
    })
}

fn run_macos_watcher_loop(ingestor: &ClipboardIngestor, stop_flag: &AtomicBool) {
    let mut last_seen_change_count = autoreleasepool(|_| unsafe {
        let pb = NSPasteboard::generalPasteboard();
        pb.changeCount()
    });

    while !stop_flag.load(Ordering::Acquire) {
        thread::sleep(MACOS_POLL_INTERVAL);
        if stop_flag.load(Ordering::Acquire) {
            break;
        }

        autoreleasepool(|_| unsafe {
            let pb = NSPasteboard::generalPasteboard();
            let current_count = pb.changeCount();
            if current_count == last_seen_change_count {
                return;
            }

            // Read types FIRST; if concealed/transient/1Password, advance changeCount and skip reading string.
            if let Some(types) = pb.types() {
                let mut type_strs: Vec<String> = Vec::with_capacity(types.len());
                for ty in types.iter() {
                    type_strs.push(ty.to_string());
                }
                let type_refs: Vec<&str> = type_strs.iter().map(String::as_str).collect();
                if is_concealed_macos_types(&type_refs) {
                    last_seen_change_count = current_count;
                    return;
                }
            }

            let maybe_ns_str = pb.stringForType(NSPasteboardTypeString);
            // TOCTOU guard: if pasteboard mutated mid-read, abort without persisting stale/mixed state.
            if pb.changeCount() != current_count {
                return;
            }
            last_seen_change_count = current_count;

            if let Some(ns_str) = maybe_ns_str {
                // Check length before allocating a Rust String to protect < 40 MB RSS.
                if ns_str.is_empty() || ns_str.len() > MAX_ENTRY_BYTES {
                    return;
                }
                let text = ns_str.to_string();
                let _ = ingestor.ingest_text(&text);
            }
        });
    }
}
