//! Native macOS system pasteboard (`NSPasteboard`) integration for files and
//! clipboard images, plus pure helpers for file-URL parsing and screenshot naming.
//!
//! Keeping URL parsing and filename generation pure allows full unit-test
//! coverage without touching AppKit, while the `#[cfg(target_os = "macos")]`
//! bridge lets `⌘C`/`⌘V` interoperate seamlessly with Finder, Slack, WeChat,
//! browsers and macOS screenshots.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};

/// What the OS pasteboard currently holds for file-manager pasting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SystemPasteboard {
    /// One or more local files copied in Finder or another app.
    Files(Vec<PathBuf>),
    /// Raw PNG image bytes (e.g. from a screenshot or "Copy Image" in a browser).
    ImagePng(Vec<u8>),
    /// Nothing file-pasteable is on the system pasteboard.
    Empty,
}

/// Format a safe, sortable filename for a pasted clipboard image.
/// Uses dots instead of colons so it is valid on macOS, Windows, S3 and SFTP.
pub fn screenshot_filename(now: DateTime<Local>) -> String {
    format!("Screenshot {}.png", now.format("%Y-%m-%d %H.%M.%S"))
}

/// Return a non-colliding path inside `dir` for `filename`.
pub fn unique_path_in_dir(dir: &Path, filename: &str) -> PathBuf {
    let candidate = dir.join(filename);
    if !candidate.exists() {
        return candidate;
    }
    let path = Path::new(filename);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Screenshot");
    let ext = path.extension().and_then(|s| s.to_str());
    for n in 2..=10_000u32 {
        let name = match ext {
            Some(ext) if !ext.is_empty() => format!("{stem} {n}.{ext}"),
            _ => format!("{stem} {n}"),
        };
        let next = dir.join(name);
        if !next.exists() {
            return next;
        }
    }
    candidate
}

/// Parse a `file://` URL (including percent-encoded UTF-8 bytes) into a local
/// filesystem path. Returns `None` for non-file URLs or invalid encodings.
pub fn parse_file_url(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    let rest = trimmed.strip_prefix("file://")?;
    let path_part = if let Some(after_host) = rest.strip_prefix("localhost") {
        after_host
    } else if rest.starts_with('/') {
        rest
    } else {
        return None;
    };
    if path_part.is_empty() {
        return None;
    }
    let decoded = percent_decode(path_part)?;
    Some(PathBuf::from(decoded))
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = hex_val(bytes[i + 1])?;
            let lo = hex_val(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Current monotonic change count of the OS general pasteboard.
/// Comparing this against the count captured right after an in-app copy lets
/// Veloce tell whether the user copied something outside Veloce since then.
#[cfg(target_os = "macos")]
pub fn change_count() -> isize {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};

    let Some(pb_cls) = AnyClass::get(c"NSPasteboard") else {
        return 0;
    };
    unsafe {
        let pb: *mut AnyObject = msg_send![pb_cls, generalPasteboard];
        if pb.is_null() {
            return 0;
        }
        msg_send![pb, changeCount]
    }
}

#[cfg(not(target_os = "macos"))]
pub fn change_count() -> isize {
    0
}

/// Write local file URLs to the macOS general pasteboard so Finder, Slack,
/// WeChat, browsers and other native apps accept `⌘V` directly.
///
/// Also writes newline-separated file paths as plain text for terminal/editor
/// consumers, and returns the new pasteboard `changeCount`.
#[cfg(target_os = "macos")]
pub fn write_file_urls(paths: &[PathBuf]) -> isize {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};
    use std::ffi::CString;

    if paths.is_empty() {
        return change_count();
    }

    let (Some(pb_cls), Some(url_cls), Some(str_cls), Some(arr_cls)) = (
        AnyClass::get(c"NSPasteboard"),
        AnyClass::get(c"NSURL"),
        AnyClass::get(c"NSString"),
        AnyClass::get(c"NSMutableArray"),
    ) else {
        return change_count();
    };

    unsafe {
        let pb: *mut AnyObject = msg_send![pb_cls, generalPasteboard];
        if pb.is_null() {
            return 0;
        }
        let array: *mut AnyObject = msg_send![arr_cls, arrayWithCapacity: paths.len()];
        if array.is_null() {
            return change_count();
        }
        for path in paths {
            let Some(cstr) = CString::new(path.to_string_lossy().as_bytes()).ok() else {
                continue;
            };
            let ns_str: *mut AnyObject =
                msg_send![str_cls, stringWithUTF8String: cstr.as_ptr()];
            if ns_str.is_null() {
                continue;
            }
            let url: *mut AnyObject = msg_send![url_cls, fileURLWithPath: ns_str];
            if !url.is_null() {
                let _: () = msg_send![array, addObject: url];
            }
        }
        let count: usize = msg_send![array, count];
        if count == 0 {
            return change_count();
        }
        let _: isize = msg_send![pb, clearContents];
        let _: bool = msg_send![pb, writeObjects: array];
        msg_send![pb, changeCount]
    }
}

#[cfg(not(target_os = "macos"))]
pub fn write_file_urls(_paths: &[PathBuf]) -> isize {
    0
}

/// Cheap check used by context menus to enable the Paste item when the OS
/// pasteboard contains files or an image.
#[cfg(target_os = "macos")]
pub fn has_pasteable_content() -> bool {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};

    let (Some(pb_cls), Some(str_cls)) = (
        AnyClass::get(c"NSPasteboard"),
        AnyClass::get(c"NSString"),
    ) else {
        return false;
    };

    unsafe {
        let pb: *mut AnyObject = msg_send![pb_cls, generalPasteboard];
        if pb.is_null() {
            return false;
        }
        let types: *mut AnyObject = msg_send![pb, types];
        if types.is_null() {
            return false;
        }
        for uti in [
            c"NSFilenamesPboardType",
            c"public.file-url",
            c"public.png",
            c"public.tiff",
        ] {
            let ns_type: *mut AnyObject = msg_send![str_cls, stringWithUTF8String: uti.as_ptr()];
            if !ns_type.is_null() {
                let contains: bool = msg_send![types, containsObject: ns_type];
                if contains {
                    return true;
                }
            }
        }
        false
    }
}

#[cfg(not(target_os = "macos"))]
pub fn has_pasteable_content() -> bool {
    false
}

/// Read files or an image from the macOS general pasteboard.
#[cfg(target_os = "macos")]
pub fn read_system_pasteboard() -> SystemPasteboard {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};
    use std::ffi::CStr;

    let (Some(pb_cls), Some(str_cls)) = (
        AnyClass::get(c"NSPasteboard"),
        AnyClass::get(c"NSString"),
    ) else {
        return SystemPasteboard::Empty;
    };

    unsafe {
        let pb: *mut AnyObject = msg_send![pb_cls, generalPasteboard];
        if pb.is_null() {
            return SystemPasteboard::Empty;
        }

        // 1. Classic NSFilenamesPboardType: returns NSArray<NSString> of POSIX paths.
        let filenames_type: *mut AnyObject =
            msg_send![str_cls, stringWithUTF8String: c"NSFilenamesPboardType".as_ptr()];
        if !filenames_type.is_null() {
            let plist: *mut AnyObject = msg_send![pb, propertyListForType: filenames_type];
            if !plist.is_null() {
                let count: usize = msg_send![plist, count];
                let mut paths = Vec::with_capacity(count);
                for i in 0..count {
                    let item: *mut AnyObject = msg_send![plist, objectAtIndex: i];
                    if item.is_null() {
                        continue;
                    }
                    let utf8: *const std::ffi::c_char = msg_send![item, UTF8String];
                    if !utf8.is_null()
                        && let Ok(s) = CStr::from_ptr(utf8).to_str()
                        && !s.is_empty()
                    {
                        paths.push(PathBuf::from(s));
                    }
                }
                if !paths.is_empty() {
                    return SystemPasteboard::Files(paths);
                }
            }
        }

        // 2. Fallback: public.file-url (single file URL string).
        let file_url_type: *mut AnyObject =
            msg_send![str_cls, stringWithUTF8String: c"public.file-url".as_ptr()];
        if !file_url_type.is_null() {
            let url_str: *mut AnyObject = msg_send![pb, stringForType: file_url_type];
            if !url_str.is_null() {
                let utf8: *const std::ffi::c_char = msg_send![url_str, UTF8String];
                if !utf8.is_null()
                    && let Ok(raw) = CStr::from_ptr(utf8).to_str()
                    && let Some(path) = parse_file_url(raw)
                {
                    return SystemPasteboard::Files(vec![path]);
                }
            }
        }

        // 3. Raw PNG data on the pasteboard.
        let png_type: *mut AnyObject =
            msg_send![str_cls, stringWithUTF8String: c"public.png".as_ptr()];
        if !png_type.is_null() {
            let data: *mut AnyObject = msg_send![pb, dataForType: png_type];
            if let Some(bytes) = ns_data_to_vec(data) {
                return SystemPasteboard::ImagePng(bytes);
            }
        }

        // 4. TIFF image (macOS screenshots / Preview copy) converted to PNG via NSBitmapImageRep.
        let tiff_type: *mut AnyObject =
            msg_send![str_cls, stringWithUTF8String: c"public.tiff".as_ptr()];
        if !tiff_type.is_null() {
            let tiff_data: *mut AnyObject = msg_send![pb, dataForType: tiff_type];
            if !tiff_data.is_null()
                && let Some(rep_cls) = AnyClass::get(c"NSBitmapImageRep")
                && let Some(dict_cls) = AnyClass::get(c"NSDictionary")
            {
                let rep: *mut AnyObject = msg_send![rep_cls, imageRepWithData: tiff_data];
                if !rep.is_null() {
                    // NSBitmapImageFileTypePNG == 4
                    let empty_props: *mut AnyObject = msg_send![dict_cls, dictionary];
                    let png_data: *mut AnyObject = msg_send![
                        rep,
                        representationUsingType: 4usize,
                        properties: empty_props
                    ];
                    if let Some(bytes) = ns_data_to_vec(png_data) {
                        return SystemPasteboard::ImagePng(bytes);
                    }
                }
            }
        }

        SystemPasteboard::Empty
    }
}

#[cfg(target_os = "macos")]
unsafe fn ns_data_to_vec(data: *mut objc2::runtime::AnyObject) -> Option<Vec<u8>> {
    use objc2::msg_send;

    if data.is_null() {
        return None;
    }
    let len: usize = unsafe { msg_send![data, length] };
    if len == 0 {
        return None;
    }
    let ptr: *const u8 = unsafe { msg_send![data, bytes] };
    if ptr.is_null() {
        return None;
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
    Some(slice.to_vec())
}

#[cfg(not(target_os = "macos"))]
pub fn read_system_pasteboard() -> SystemPasteboard {
    SystemPasteboard::Empty
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn parses_plain_and_percent_encoded_file_urls() {
        assert_eq!(
            parse_file_url("file:///Users/demo/hello%20world.txt"),
            Some(PathBuf::from("/Users/demo/hello world.txt"))
        );
        assert_eq!(
            parse_file_url("file://localhost/Users/demo/%E6%B5%8B%E8%AF%95.png"),
            Some(PathBuf::from("/Users/demo/测试.png"))
        );
        assert_eq!(parse_file_url("https://example.com/a.png"), None);
        assert_eq!(parse_file_url("file://"), None);
        assert_eq!(parse_file_url("file:///bad%2"), None);
    }

    #[test]
    fn screenshot_filename_has_no_colons_and_ends_with_png() {
        let dt = Local.with_ymd_and_hms(2026, 12, 25, 11, 5, 9).unwrap();
        let name = screenshot_filename(dt);
        assert_eq!(name, "Screenshot 2026-12-25 11.05.09.png");
        assert!(!name.contains(':'));
    }

    #[test]
    fn unique_path_in_dir_appends_counter_on_collision() {
        let dir = tempfile::tempdir().unwrap();
        let first = unique_path_in_dir(dir.path(), "Screenshot.png");
        assert_eq!(first, dir.path().join("Screenshot.png"));
        std::fs::write(&first, b"png").unwrap();

        let second = unique_path_in_dir(dir.path(), "Screenshot.png");
        assert_eq!(second, dir.path().join("Screenshot 2.png"));
        std::fs::write(&second, b"png").unwrap();

        let third = unique_path_in_dir(dir.path(), "Screenshot.png");
        assert_eq!(third, dir.path().join("Screenshot 3.png"));
    }
}
