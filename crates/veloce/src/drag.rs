//! Drag-and-drop planning, visual drag badge, and native macOS outbound file
//! dragging (`NSDraggingSession`) so files can be dragged between panes, into
//! folders/sidebar targets, dropped from Finder/browsers, and dragged out into
//! Slack, WeChat, browsers or Finder.
//!
//! All decision logic (copy vs. move, descendant guards, badge formatting,
//! window-edge detection) lives in pure functions covered by unit tests.

use std::path::PathBuf;

use gpui::{Context, Render, Window, div, prelude::*, px, svg};
use vfs_core::VfsUri;

use crate::{
    clipboard::{PasteOp, is_same_or_descendant},
    i18n::trf,
    icons, theme,
};

/// Payload carried by an in-app drag gesture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DragPayload {
    pub uris: Vec<VfsUri>,
    pub label: String,
    pub is_dir: bool,
}

impl DragPayload {
    pub fn new(uris: Vec<VfsUri>, is_dir: bool) -> Self {
        let label = drag_badge_label(&uris);
        Self {
            uris,
            label,
            is_dir,
        }
    }

    pub fn local_paths(&self) -> Option<Vec<PathBuf>> {
        let paths: Vec<PathBuf> = self
            .uris
            .iter()
            .filter_map(VfsUri::as_local_path)
            .collect();
        if !paths.is_empty() && paths.len() == self.uris.len() {
            Some(paths)
        } else {
            None
        }
    }
}

/// Whether a drop copies or moves the dragged item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropAction {
    Copy,
    Move,
}

/// Decide Copy vs. Move for a single item dropped into `target_dir`:
/// - Holding Option/Alt always copies (Finder convention).
/// - Same backend (both local, or same remote scheme + connection) moves by default.
/// - Cross-protocol / cross-connection always copies by default so a drag never
///   accidentally deletes remote originals.
pub fn decide_drop_action(source: &VfsUri, target_dir: &VfsUri, alt_held: bool) -> DropAction {
    if alt_held {
        return DropAction::Copy;
    }
    if source.scheme == target_dir.scheme && source.connection_id == target_dir.connection_id {
        DropAction::Move
    } else {
        DropAction::Copy
    }
}

/// Plan filesystem/transfer operations for dropping `uris` into `target_dir`.
///
/// Guards against dropping a folder into itself or its descendants, and skips
/// no-op moves into the source's own parent folder.
pub fn plan_drop(uris: &[VfsUri], target_dir: &VfsUri, alt_held: bool) -> Vec<PasteOp> {
    let mut ops = Vec::new();
    for from in uris {
        let name = from.file_name();
        if name.is_empty() || name == "/" {
            continue;
        }
        if is_same_or_descendant(target_dir, from) {
            continue;
        }
        let action = decide_drop_action(from, target_dir, alt_held);
        let same_folder = from.parent().as_ref() == Some(target_dir);
        match (action, same_folder) {
            (DropAction::Move, true) => {}
            (DropAction::Move, false) => ops.push(PasteOp::Move {
                from: from.clone(),
                to: target_dir.join(name),
            }),
            (DropAction::Copy, true) => ops.push(PasteOp::Copy {
                from: from.clone(),
                to: crate::clipboard::copy_uri_target(from),
            }),
            (DropAction::Copy, false) => ops.push(PasteOp::Copy {
                from: from.clone(),
                to: target_dir.join(name),
            }),
        }
    }
    ops
}

/// Short label displayed on the floating drag pill.
pub fn drag_badge_label(uris: &[VfsUri]) -> String {
    match uris {
        [] => String::new(),
        [only] => only.file_name().to_string(),
        many => trf("{} items", &[&many.len().to_string()]),
    }
}

/// Whether a window-relative pointer coordinate has reached the outer rim of
/// the window, indicating the user is dragging files out to another app.
pub fn is_near_window_edge(x: f32, y: f32, width: f32, height: f32, margin: f32) -> bool {
    if width <= 0.0 || height <= 0.0 {
        return false;
    }
    x <= margin || y <= margin || x >= width - margin || y >= height - margin
}

/// Floating Liquid Glass pill rendered under the cursor during an in-app drag.
pub struct DragBadge {
    payload: DragPayload,
}

impl DragBadge {
    pub fn new(payload: DragPayload) -> Self {
        Self { payload }
    }
}

impl Render for DragBadge {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.payload.uris.len();
        let icon = if self.payload.is_dir && count == 1 {
            icons::FOLDER
        } else {
            icons::FILE
        };
        div()
            .px(px(10.0))
            .py(px(6.0))
            .rounded(px(10.0))
            .bg(theme::popover_bg())
            .border_1()
            .border_color(theme::accent())
            .shadow(theme::glass_shadow())
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .text_size(px(12.0))
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(theme::text())
            .child(
                svg()
                    .path(icon)
                    .w(px(14.0))
                    .h(px(14.0))
                    .text_color(theme::accent()),
            )
            .child(self.payload.label.clone())
            .when(count > 1, |this| {
                this.child(
                    div()
                        .px(px(5.0))
                        .py(px(1.0))
                        .rounded_full()
                        .bg(theme::accent())
                        .text_size(px(10.5))
                        .text_color(gpui::white())
                        .child(count.to_string()),
                )
            })
    }
}

#[cfg(target_os = "macos")]
mod macos_drag {
    use std::cell::RefCell;

    use objc2::rc::Retained;
    use objc2::runtime::NSObject;
    use objc2::{MainThreadOnly, define_class, msg_send};
    use objc2_app_kit::{NSDragOperation, NSDraggingContext, NSDraggingSession, NSDraggingSource};
    use objc2_foundation::{MainThreadMarker, NSObjectProtocol};

    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "VeloceNativeDragSource"]
        pub(super) struct VeloceDragSource;

        unsafe impl NSObjectProtocol for VeloceDragSource {}

        unsafe impl NSDraggingSource for VeloceDragSource {
            #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
            fn dragging_session_source_operation_mask(
                &self,
                _session: &NSDraggingSession,
                context: NSDraggingContext,
            ) -> NSDragOperation {
                if context == NSDraggingContext::OutsideApplication {
                    NSDragOperation::Copy | NSDragOperation::Link
                } else {
                    NSDragOperation::Copy | NSDragOperation::Move
                }
            }
        }
    );

    thread_local! {
        // Singleton main-thread delegate reused across drags (zero leaked ObjC objects).
        static SOURCE: RefCell<Option<Retained<VeloceDragSource>>> = const { RefCell::new(None) };
    }

    pub(super) fn shared_source(mtm: MainThreadMarker) -> Retained<VeloceDragSource> {
        SOURCE.with(|slot| {
            let mut borrow = slot.borrow_mut();
            if let Some(existing) = borrow.as_ref() {
                return existing.clone();
            }
            let alloc = mtm.alloc::<VeloceDragSource>();
            let created: Retained<VeloceDragSource> = unsafe { msg_send![alloc, init] };
            *borrow = Some(created.clone());
            created
        })
    }
}

/// Hand off an active local-file drag to macOS AppKit (`NSDraggingSession`) so
/// the user can drop files straight into Slack, WeChat, Finder, or a browser.
#[cfg(target_os = "macos")]
pub fn start_native_file_drag(window: &Window, paths: &[PathBuf]) -> bool {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject, ProtocolObject};
    use objc2_app_kit::{NSDraggingSource, NSView};
    use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::ffi::CString;

    if paths.is_empty() {
        return false;
    }

    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return false;
    };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return false;
    };
    let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };

    let (
        Some(app_cls),
        Some(url_cls),
        Some(str_cls),
        Some(item_cls),
        Some(arr_cls),
        Some(ws_cls),
    ) = (
        AnyClass::get(c"NSApplication"),
        AnyClass::get(c"NSURL"),
        AnyClass::get(c"NSString"),
        AnyClass::get(c"NSDraggingItem"),
        AnyClass::get(c"NSMutableArray"),
        AnyClass::get(c"NSWorkspace"),
    )
    else {
        return false;
    };

    unsafe {
        let app: *mut AnyObject = msg_send![app_cls, sharedApplication];
        if app.is_null() {
            return false;
        }
        let event: *mut AnyObject = msg_send![app, currentEvent];
        if event.is_null() {
            return false;
        }
        let loc_in_win: NSPoint = msg_send![event, locationInWindow];
        let loc_in_view: NSPoint = msg_send![view, convertPoint: loc_in_win, fromView: std::ptr::null::<AnyObject>()];

        let ws: *mut AnyObject = msg_send![ws_cls, sharedWorkspace];
        let items: *mut AnyObject = msg_send![arr_cls, arrayWithCapacity: paths.len()];
        if items.is_null() {
            return false;
        }

        for (idx, path) in paths.iter().enumerate() {
            let Ok(cstr) = CString::new(path.to_string_lossy().as_bytes()) else {
                continue;
            };
            let ns_path: *mut AnyObject =
                msg_send![str_cls, stringWithUTF8String: cstr.as_ptr()];
            if ns_path.is_null() {
                continue;
            }
            let url: *mut AnyObject = msg_send![url_cls, fileURLWithPath: ns_path];
            if url.is_null() {
                continue;
            }
            let alloc: *mut AnyObject = msg_send![item_cls, alloc];
            let drag_item: *mut AnyObject = msg_send![alloc, initWithPasteboardWriter: url];
            if drag_item.is_null() {
                continue;
            }
            let icon: *mut AnyObject = if !ws.is_null() {
                msg_send![ws, iconForFile: ns_path]
            } else {
                std::ptr::null_mut()
            };
            let offset = (idx.min(3) as f64) * 4.0;
            let frame = NSRect::new(
                NSPoint::new(loc_in_view.x - 16.0 + offset, loc_in_view.y - 16.0 - offset),
                NSSize::new(32.0, 32.0),
            );
            let _: () = msg_send![drag_item, setDraggingFrame: frame, contents: icon];
            let _: () = msg_send![items, addObject: drag_item];
            // Balance `alloc/init`: `items` now owns the retain count.
            let _: () = msg_send![drag_item, release];
        }

        let count: usize = msg_send![items, count];
        if count == 0 {
            return false;
        }

        let source = macos_drag::shared_source(mtm);
        let proto: &ProtocolObject<dyn NSDraggingSource> = ProtocolObject::from_ref(&*source);
        let session: *mut AnyObject = msg_send![
            view,
            beginDraggingSessionWithItems: items,
            event: event,
            source: proto
        ];
        !session.is_null()
    }
}

#[cfg(not(target_os = "macos"))]
pub fn start_native_file_drag(_window: &Window, _paths: &[PathBuf]) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use vfs_core::ProtocolScheme;

    #[test]
    fn same_backend_defaults_to_move_and_alt_forces_copy() {
        let a = VfsUri::local("/tmp/src/a.txt");
        let dst = VfsUri::local("/tmp/dst");
        assert_eq!(decide_drop_action(&a, &dst, false), DropAction::Move);
        assert_eq!(decide_drop_action(&a, &dst, true), DropAction::Copy);

        let r1 = VfsUri::remote(ProtocolScheme::S3, "1", "/a/x.png");
        let r_dst = VfsUri::remote(ProtocolScheme::S3, "1", "/b");
        assert_eq!(decide_drop_action(&r1, &r_dst, false), DropAction::Move);
        assert_eq!(decide_drop_action(&r1, &r_dst, true), DropAction::Copy);
    }

    #[test]
    fn cross_protocol_or_cross_connection_always_defaults_to_copy() {
        let local = VfsUri::local("/tmp/a.txt");
        let s3 = VfsUri::remote(ProtocolScheme::S3, "1", "/uploads");
        let sftp = VfsUri::remote(ProtocolScheme::Sftp, "2", "/var/www");
        let s3_other = VfsUri::remote(ProtocolScheme::S3, "3", "/uploads");

        assert_eq!(decide_drop_action(&local, &s3, false), DropAction::Copy);
        assert_eq!(decide_drop_action(&s3, &sftp, false), DropAction::Copy);
        assert_eq!(decide_drop_action(&s3, &s3_other, false), DropAction::Copy);
    }

    #[test]
    fn plan_drop_skips_same_parent_move_and_descendant_loops() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        let file = dir.path().join("a.txt");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(&file, b"hi").unwrap();

        let dir_uri = VfsUri::local(dir.path());
        let sub_uri = VfsUri::local(&sub);
        let file_uri = VfsUri::local(&file);

        // Moving into same folder is a no-op.
        assert!(plan_drop(std::slice::from_ref(&file_uri), &dir_uri, false).is_empty());
        // Alt-dropping into same folder makes a copy.
        assert_eq!(
            plan_drop(std::slice::from_ref(&file_uri), &dir_uri, true),
            [PasteOp::Copy {
                from: file_uri.clone(),
                to: VfsUri::local(dir.path().join("a - Copy.txt")),
            }]
        );
        // Dropping folder into itself or child is ignored.
        assert!(plan_drop(std::slice::from_ref(&dir_uri), &dir_uri, false).is_empty());
        assert!(plan_drop(std::slice::from_ref(&dir_uri), &sub_uri, false).is_empty());
        // Moving file into child folder succeeds.
        assert_eq!(
            plan_drop(std::slice::from_ref(&file_uri), &sub_uri, false),
            [PasteOp::Move {
                from: file_uri,
                to: sub_uri.join("a.txt"),
            }]
        );
    }

    #[test]
    fn drag_badge_label_handles_empty_single_and_multiple() {
        assert_eq!(drag_badge_label(&[]), "");
        assert_eq!(
            drag_badge_label(&[VfsUri::local("/tmp/report.pdf")]),
            "report.pdf"
        );
        let label = drag_badge_label(&[VfsUri::local("/tmp/a"), VfsUri::local("/tmp/b")]);
        assert!(label.contains('2'));
    }

    #[test]
    fn near_window_edge_detects_all_four_borders() {
        assert!(is_near_window_edge(2.0, 200.0, 1000.0, 700.0, 6.0));
        assert!(is_near_window_edge(996.0, 200.0, 1000.0, 700.0, 6.0));
        assert!(is_near_window_edge(400.0, 4.0, 1000.0, 700.0, 6.0));
        assert!(is_near_window_edge(400.0, 695.0, 1000.0, 700.0, 6.0));
        assert!(!is_near_window_edge(400.0, 300.0, 1000.0, 700.0, 6.0));
        assert!(!is_near_window_edge(0.0, 0.0, 0.0, 0.0, 6.0));
    }
}
