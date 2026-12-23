//! Native macOS window integration: behind-window Gaussian glass blur via
//! SkyLight, live `NSAppearance` synchronization, and native titlebar drag/zoom.

use gpui::{App, MouseDownEvent, Window, WindowBackgroundAppearance};

use crate::settings::ThemePref;

/// Effective window opacity when Liquid Glass vibrancy is enabled vs disabled.
pub fn effective_opacity(vibrancy: bool, opacity: u8) -> u8 {
    if vibrancy {
        opacity.clamp(50, 100)
    } else {
        100
    }
}

/// Maps the user's theme preference to a forced macOS `NSAppearance` override:
/// `None` lets the window follow the OS live, while `Some(true/false)` pins
/// DarkAqua / Aqua so native traffic lights and shadows match the chosen palette.
pub fn forced_dark_for_pref(pref: ThemePref) -> Option<bool> {
    match pref {
        ThemePref::System => None,
        ThemePref::Light => Some(false),
        ThemePref::Dark => Some(true),
    }
}

/// Smoothly ramps behind-window Gaussian blur radius as opacity drops from 100%,
/// matching VeloDB and Portus so subtle translucency never pops harshly.
pub fn blur_radius_for_opacity(opacity: u8) -> i32 {
    if opacity >= 100 {
        0
    } else {
        let delta = i32::from(100u8.saturating_sub(opacity.clamp(50, 100)));
        ((delta * 38) / 16).clamp(1, 44)
    }
}

pub fn window_background_appearance(vibrancy: bool, opacity: u8) -> WindowBackgroundAppearance {
    if effective_opacity(vibrancy, opacity) < 100 {
        // Keep the Metal surface alpha-composited without GPUI's legacy
        // BlurredView so native macOS WindowServer Gaussian blur shows cleanly.
        WindowBackgroundAppearance::Transparent
    } else {
        WindowBackgroundAppearance::Opaque
    }
}

/// Standard macOS titlebar pointer behaviour: single-click drags the window,
/// double-click zooms/restores it.
pub fn drag_window(event: &MouseDownEvent, window: &mut Window, _: &mut App) {
    if event.click_count == 2 {
        window.zoom_window();
    } else {
        window.start_window_move();
    }
}

#[cfg(target_os = "macos")]
fn set_macos_window_blur_radius(window_number: isize, radius: i32) {
    use std::ffi::c_void;
    use std::sync::OnceLock;

    type CgsMainConnectionIdFn = unsafe extern "C" fn() -> u32;
    type CgsSetWindowBlurFn = unsafe extern "C" fn(u32, u32, i32) -> i32;

    unsafe extern "C" {
        fn dlopen(path: *const std::ffi::c_char, mode: i32) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const std::ffi::c_char) -> *mut c_void;
    }

    const RTLD_LAZY: i32 = 0x1;

    static SYMBOLS: OnceLock<Option<(CgsMainConnectionIdFn, CgsSetWindowBlurFn)>> = OnceLock::new();
    let syms = SYMBOLS.get_or_init(|| unsafe {
        let handle = dlopen(
            c"/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight".as_ptr(),
            RTLD_LAZY,
        );
        if handle.is_null() {
            return None;
        }
        let cid_ptr = dlsym(handle, c"CGSMainConnectionID".as_ptr());
        let blur_ptr = dlsym(handle, c"CGSSetWindowBackgroundBlurRadius".as_ptr());
        if cid_ptr.is_null() || blur_ptr.is_null() {
            return None;
        }
        Some((
            std::mem::transmute::<*mut c_void, CgsMainConnectionIdFn>(cid_ptr),
            std::mem::transmute::<*mut c_void, CgsSetWindowBlurFn>(blur_ptr),
        ))
    });

    if let Some((get_cid, set_blur)) = syms
        && window_number > 0
    {
        unsafe {
            let cid = get_cid();
            let _ = set_blur(cid, window_number as u32, radius);
        }
    }
}

#[cfg(target_os = "macos")]
fn sync_macos_window_vibrancy(window: &Window, opacity: u8, forced_dark: Option<bool>) {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_app_kit::NSView;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return;
    };
    let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    let Some(native) = view.window() else {
        return;
    };

    unsafe {
        let win_obj: &AnyObject = &native;
        match forced_dark {
            Some(dark) => {
                if let (Some(ns_string_cls), Some(ns_appearance_cls)) = (
                    AnyClass::get(c"NSString"),
                    AnyClass::get(c"NSAppearance"),
                ) {
                    let name_cstr = if dark {
                        c"NSAppearanceNameDarkAqua"
                    } else {
                        c"NSAppearanceNameAqua"
                    };
                    let name: *mut AnyObject =
                        msg_send![ns_string_cls, stringWithUTF8String: name_cstr.as_ptr()];
                    let appearance: *mut AnyObject = if !name.is_null() {
                        msg_send![ns_appearance_cls, appearanceNamed: name]
                    } else {
                        std::ptr::null_mut()
                    };
                    if !appearance.is_null() {
                        let _: () = msg_send![win_obj, setAppearance: appearance];
                    }
                }
            }
            None => {
                let nil: *mut AnyObject = std::ptr::null_mut();
                let _: () = msg_send![win_obj, setAppearance: nil];
            }
        }
    }

    let win_obj: &AnyObject = &native;
    let window_number: isize = unsafe { msg_send![win_obj, windowNumber] };
    set_macos_window_blur_radius(window_number, blur_radius_for_opacity(opacity));
}

#[cfg(not(target_os = "macos"))]
fn sync_macos_window_vibrancy(_window: &Window, _opacity: u8, _forced_dark: Option<bool>) {}

/// Synchronizes GPUI's `WindowBackgroundAppearance`, macOS `NSAppearance`, and
/// behind-window Gaussian glass blur on a window.
pub fn apply_window_surface(
    window: &Window,
    vibrancy: bool,
    opacity: u8,
    forced_dark: Option<bool>,
) {
    let eff = effective_opacity(vibrancy, opacity);
    window.set_background_appearance(window_background_appearance(vibrancy, eff));
    sync_macos_window_vibrancy(window, eff, forced_dark);
}

/// Returns whether the process is running outside a `.app` bundle and should
/// set its Dock icon at runtime instead of relying on `CFBundleIconFile`.
pub fn should_override_dock_icon(exe_path: &std::path::Path) -> bool {
    let components: Vec<&str> = exe_path
        .components()
        .filter_map(|c| c.as_os_str().to_str())
        .collect();
    !components
        .windows(3)
        .any(|w| w[0].ends_with(".app") && w[1] == "Contents" && w[2] == "MacOS")
}

#[cfg(target_os = "macos")]
const APP_ICON_PNG: &[u8] = include_bytes!("../assets/app-icon.png");

/// Sets the macOS Dock icon when running unbundled (`cargo run`). Bundled
/// `.app` launches use `Contents/Resources/AppIcon.icns` directly.
#[cfg(target_os = "macos")]
pub fn apply_app_icon() {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};

    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    if !should_override_dock_icon(&exe) {
        return;
    }
    let Some(ns_app_cls) = AnyClass::get(c"NSApplication") else {
        return;
    };
    let Some(ns_data_cls) = AnyClass::get(c"NSData") else {
        return;
    };
    let Some(ns_image_cls) = AnyClass::get(c"NSImage") else {
        return;
    };

    unsafe {
        let app: *mut AnyObject = msg_send![ns_app_cls, sharedApplication];
        if app.is_null() {
            return;
        }
        let data: *mut AnyObject = msg_send![
            ns_data_cls,
            dataWithBytes: APP_ICON_PNG.as_ptr().cast::<std::ffi::c_void>(),
            length: APP_ICON_PNG.len()
        ];
        if data.is_null() {
            return;
        }
        let alloc: *mut AnyObject = msg_send![ns_image_cls, alloc];
        if alloc.is_null() {
            return;
        }
        let image: *mut AnyObject = msg_send![alloc, initWithData: data];
        if image.is_null() {
            return;
        }
        let _: () = msg_send![app, setApplicationIconImage: image];
        let _: () = msg_send![image, release];
    }
}

#[cfg(not(target_os = "macos"))]
pub fn apply_app_icon() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effective_opacity_clamps_when_vibrant_and_locks_to_opaque_when_disabled() {
        assert_eq!(effective_opacity(false, 70), 100);
        assert_eq!(effective_opacity(true, 10), 50);
        assert_eq!(effective_opacity(true, 86), 86);
        assert_eq!(effective_opacity(true, 120), 100);
    }

    #[test]
    fn blur_radius_is_zero_when_opaque_and_grows_monotonically_with_translucency() {
        assert_eq!(blur_radius_for_opacity(100), 0);
        assert!(blur_radius_for_opacity(99) >= 1);
        assert!(blur_radius_for_opacity(86) > blur_radius_for_opacity(95));
        assert!(blur_radius_for_opacity(50) <= 44);
    }

    #[test]
    fn theme_pref_maps_to_expected_native_appearance_override() {
        assert_eq!(forced_dark_for_pref(ThemePref::System), None);
        assert_eq!(forced_dark_for_pref(ThemePref::Light), Some(false));
        assert_eq!(forced_dark_for_pref(ThemePref::Dark), Some(true));
    }

    #[test]
    fn background_appearance_switches_at_full_opacity() {
        assert_eq!(
            window_background_appearance(true, 86),
            WindowBackgroundAppearance::Transparent
        );
        assert_eq!(
            window_background_appearance(true, 100),
            WindowBackgroundAppearance::Opaque
        );
        assert_eq!(
            window_background_appearance(false, 70),
            WindowBackgroundAppearance::Opaque
        );
    }

    #[test]
    fn dock_icon_override_applies_only_to_unbundled_binaries() {
        use std::path::Path;
        assert!(should_override_dock_icon(Path::new(
            "/Users/dev/veloce/target/debug/veloce"
        )));
        assert!(should_override_dock_icon(Path::new(
            "/Users/dev/veloce/target/release/veloce"
        )));
        assert!(!should_override_dock_icon(Path::new(
            "/Applications/Veloce.app/Contents/MacOS/veloce"
        )));
        assert!(!should_override_dock_icon(Path::new(
            "/Users/dev/veloce/target/Veloce.app/Contents/MacOS/veloce"
        )));
    }
}
