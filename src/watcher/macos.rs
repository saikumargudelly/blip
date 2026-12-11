use std::ffi::c_void;
use std::ptr;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::thread;
use std::time::Duration;

use objc2::rc::autoreleasepool;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send_id};
use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString};
use objc2_foundation::{ns_string, NSData, NSDictionary};

use crate::db::{hash_bytes, MAX_ENTRY_BYTES, MAX_IMAGE_BYTES};

use super::{is_concealed_macos_types, ClipboardIngestor, WatcherGuard};

const MACOS_POLL_ACTIVE: Duration = Duration::from_millis(250);
const MACOS_POLL_IDLE: Duration = Duration::from_millis(750);
const MACOS_IDLE_THRESHOLD: u32 = 40;
const MAX_RAW_TIFF_BYTES: usize = 25 * 1024 * 1024;
const THUMB_MAX_PIXEL: i64 = 200;

#[link(name = "ImageIO", kind = "framework")]
extern "C" {
    fn CGImageSourceCreateWithData(data: *const c_void, options: *const c_void) -> *const c_void;
    fn CGImageSourceCreateThumbnailAtIndex(
        isrc: *const c_void,
        index: usize,
        options: *const c_void,
    ) -> *const c_void;
    static kCGImageSourceCreateThumbnailFromImageAlways: *const c_void;
    static kCGImageSourceThumbnailMaxPixelSize: *const c_void;
    static kCGImageSourceCreateThumbnailWithTransform: *const c_void;
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGImageGetWidth(image: *const c_void) -> usize;
    fn CGImageGetHeight(image: *const c_void) -> usize;
    fn CGImageRelease(image: *const c_void);
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFDataCreate(allocator: *const c_void, bytes: *const u8, length: isize) -> *const c_void;
    fn CFDictionaryCreate(
        allocator: *const c_void,
        keys: *const *const c_void,
        values: *const *const c_void,
        num_values: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> *const c_void;
    fn CFNumberCreate(
        allocator: *const c_void,
        the_type: isize,
        value_ptr: *const c_void,
    ) -> *const c_void;
    fn CFRelease(cf: *const c_void);
    static kCFBooleanTrue: *const c_void;
    static kCFTypeDictionaryKeyCallBacks: u8;
    static kCFTypeDictionaryValueCallBacks: u8;
}

pub fn start_watcher(ingestor: ClipboardIngestor) -> Result<WatcherGuard, String> {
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
        ignored_keywords: std::sync::Arc::default(),
        join_handle: Some(join_handle),
    })
}

fn run_macos_watcher_loop(ingestor: &ClipboardIngestor, stop_flag: &AtomicBool) {
    let mut last_seen_change_count = autoreleasepool(|_| unsafe {
        let pb = NSPasteboard::generalPasteboard();
        pb.changeCount()
    });
    let mut unchanged_polls: u32 = 0;

    while !stop_flag.load(Ordering::Acquire) {
        let sleep_dur = if unchanged_polls >= MACOS_IDLE_THRESHOLD {
            MACOS_POLL_IDLE
        } else {
            MACOS_POLL_ACTIVE
        };
        thread::sleep(sleep_dur);
        if stop_flag.load(Ordering::Acquire) {
            break;
        }

        let mutated = autoreleasepool(|_| unsafe {
            let pb = NSPasteboard::generalPasteboard();
            let current_count = pb.changeCount();
            if current_count == last_seen_change_count {
                return false;
            }
            if ingestor.is_change_count_suppressed(current_count) {
                last_seen_change_count = current_count;
                return true;
            }

            // Read types FIRST; skip concealed/transient/1Password and empty clearContents() states.
            let Some(types) = pb.types() else {
                last_seen_change_count = current_count;
                return true;
            };
            if types.is_empty() {
                last_seen_change_count = current_count;
                return true;
            }

            let mut has_png = false;
            let mut has_tiff = false;
            let mut has_file_url = false;
            let mut type_strs: Vec<String> = Vec::with_capacity(types.len());
            for ty in types.iter() {
                let s = ty.to_string();
                if s == "public.png" {
                    has_png = true;
                } else if s == "public.tiff" {
                    has_tiff = true;
                } else if s == "public.file-url" {
                    has_file_url = true;
                }
                type_strs.push(s);
            }
            let type_refs: Vec<&str> = type_strs.iter().map(String::as_str).collect();
            if is_concealed_macos_types(&type_refs) {
                last_seen_change_count = current_count;
                return true;
            }

            let maybe_ns_str = pb
                .stringForType(NSPasteboardTypeString)
                .or_else(|| pb.stringForType(ns_string!("public.url")))
                .or_else(|| pb.stringForType(ns_string!("NSStringPboardType")));
            // TOCTOU guard: if pasteboard mutated mid-read, abort without persisting stale/mixed state.
            if pb.changeCount() != current_count {
                return true;
            }
            last_seen_change_count = current_count;

            // Known Priority Rule: Text takes priority over images (e.g. browser image copies
            // that place both a URL string and image data on the clipboard).
            if let Some(ns_str) = maybe_ns_str {
                if !ns_str.is_empty() {
                    if ns_str.len() <= MAX_ENTRY_BYTES {
                        let text = ns_str.to_string();
                        let _ = ingestor.ingest_text(&text);
                    }
                    return true;
                }
            }

            if has_file_url || (!has_png && !has_tiff) {
                return true;
            }

            let (raw_data, is_tiff) = if has_png {
                (pb.dataForType(ns_string!("public.png")), false)
            } else {
                (pb.dataForType(ns_string!("public.tiff")), true)
            };
            let Some(raw_data) = raw_data else {
                return true;
            };
            let raw_bytes = raw_data.bytes();
            if raw_bytes.is_empty() || (is_tiff && raw_bytes.len() > MAX_RAW_TIFF_BYTES) {
                return true;
            }

            // Hash raw pasteboard bytes before conversion to skip duplicate conversions early.
            let raw_hash = hash_bytes(raw_bytes);
            if ingestor.is_hash_suppressed_or_known(&raw_hash) {
                return true;
            }

            let png_bytes: Vec<u8> = if is_tiff {
                let converted = autoreleasepool(|_| {
                    let rep: Option<objc2::rc::Retained<AnyObject>> =
                        msg_send_id![class!(NSBitmapImageRep), imageRepWithData: &*raw_data];
                    let rep = rep?;
                    let empty_props = NSDictionary::<objc2_foundation::NSString, AnyObject>::new();
                    // NSBitmapImageFileType::PNG = 4
                    let png_data: Option<objc2::rc::Retained<NSData>> = msg_send_id![
                        &rep,
                        representationUsingType: 4_usize,
                        properties: &*empty_props
                    ];
                    png_data.map(|d| d.bytes().to_vec())
                });
                let Some(v) = converted else {
                    return true;
                };
                v
            } else {
                raw_bytes.to_vec()
            };

            if png_bytes.is_empty() || png_bytes.len() > MAX_IMAGE_BYTES {
                return true;
            }
            let final_hash = hash_bytes(&png_bytes);
            if ingestor.is_hash_suppressed_or_known(&final_hash) {
                return true;
            }

            let Some((thumb_bytes, width, height)) = make_png_thumbnail_and_dims(&png_bytes) else {
                return true;
            };
            let _ = ingestor.ingest_image(&final_hash, &png_bytes, &thumb_bytes, width, height);
            true
        });
        if mutated {
            unchanged_polls = 0;
        } else {
            unchanged_polls = unchanged_polls.saturating_add(1);
        }
    }
}

unsafe fn make_png_thumbnail_and_dims(png_bytes: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    let cf_data = CFDataCreate(ptr::null(), png_bytes.as_ptr(), png_bytes.len() as isize);
    if cf_data.is_null() {
        return None;
    }
    let isrc = CGImageSourceCreateWithData(cf_data, ptr::null());
    CFRelease(cf_data);
    if isrc.is_null() {
        return None;
    }

    // Read full image dimensions from CGImageSourceCreateThumbnailAtIndex? No, create a
    // lightweight thumbnail (<= 200 px) and also read original dimensions via full image
    // properties or CGImageSourceCopyPropertiesAtIndex? We can read width/height from PNG IHDR
    // in 24 bytes without decoding the full bitmap!
    let (orig_w, orig_h) = parse_png_dimensions(png_bytes)?;

    // kCFNumberSInt64Type = 4
    let max_px = THUMB_MAX_PIXEL;
    let cf_num = CFNumberCreate(ptr::null(), 4, (&max_px as *const i64).cast::<c_void>());
    let keys = [
        kCGImageSourceCreateThumbnailFromImageAlways,
        kCGImageSourceThumbnailMaxPixelSize,
        kCGImageSourceCreateThumbnailWithTransform,
    ];
    let vals = [kCFBooleanTrue, cf_num, kCFBooleanTrue];
    let opts = CFDictionaryCreate(
        ptr::null(),
        keys.as_ptr(),
        vals.as_ptr(),
        keys.len() as isize,
        (&kCFTypeDictionaryKeyCallBacks as *const u8).cast::<c_void>(),
        (&kCFTypeDictionaryValueCallBacks as *const u8).cast::<c_void>(),
    );
    let cg_thumb = CGImageSourceCreateThumbnailAtIndex(isrc, 0, opts);
    CFRelease(opts);
    CFRelease(cf_num);
    CFRelease(isrc);
    if cg_thumb.is_null() {
        return None;
    }
    let tw = CGImageGetWidth(cg_thumb);
    let th = CGImageGetHeight(cg_thumb);
    if tw == 0 || th == 0 {
        CGImageRelease(cg_thumb);
        return None;
    }

    let thumb_png = autoreleasepool(|_| {
        let rep: objc2::rc::Retained<AnyObject> = msg_send_id![
            msg_send_id![class!(NSBitmapImageRep), alloc],
            initWithCGImage: cg_thumb
        ];
        let empty_props = NSDictionary::<objc2_foundation::NSString, AnyObject>::new();
        let data: Option<objc2::rc::Retained<NSData>> = msg_send_id![
            &rep,
            representationUsingType: 4_usize,
            properties: &*empty_props
        ];
        data.map(|d| d.bytes().to_vec())
    });
    CGImageRelease(cg_thumb);

    thumb_png.map(|t| (t, orig_w, orig_h))
}

fn parse_png_dimensions(png: &[u8]) -> Option<(u32, u32)> {
    // PNG signature (8 bytes) + IHDR length (4) + "IHDR" (4) + width (4) + height (4) = 24 bytes.
    if png.len() < 24 || &png[0..8] != b"\x89PNG\r\n\x1a\n" || &png[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
    let h = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
    Some((w, h))
}
