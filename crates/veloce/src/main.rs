//! Veloce — a GPU-accelerated, keyboard-first unified file manager.
//!
//! Architecture (see `docs/research.md`):
//!
//! - `vfs-core` owns everything that is not pixels: URIs, providers, streaming
//!   listings, fuzzy search, background transfers. It has no GUI dependency and is
//!   fully unit-tested.
//! - this crate is the GPUI front-end. It never touches the filesystem directly
//!   except through `vfs-core`, which keeps the UI honest about what a backend can do.

mod actions;
mod clipboard;
mod conflict;
mod connections;
mod context_menu;
mod drag;
mod editors;
mod file_icons;
#[rustfmt::skip]
mod file_icons_data;
mod history;
mod i18n;
mod icons;
mod info;
mod keymap;
mod listing;
mod macos_icons;
mod mounts;
mod open_with;
mod palette;
mod pane;
mod pasteboard;
mod path_query;
mod persist;
mod platform;
mod prefs;
mod preview;
mod ql_panel;
mod remote;
mod secrets;
mod settings;
mod settings_apply;
mod settings_window;
mod tasks_panel;
mod terminals;
mod text_input;
mod theme;
mod thumbs;
mod typeahead;
mod ui_kit;
mod undo;
mod updater;
mod updates;
mod view;
mod volumes;
mod workspace;

use gpui::{App, Application, Bounds, WindowBounds, WindowOptions, px, size};

use crate::{icons::EmbeddedAssets, settings::AppSettings, workspace::new_workspace};

/// Open a new independent Veloce workspace window (for startup and `⌘N`).
pub fn open_workspace_window(cx: &mut App, persist: persist::Persist, startup: persist::Startup) {
    let settings = cx.try_global::<AppSettings>().cloned().unwrap_or_else(|| startup.settings.clone());
    let vibrancy = settings.vibrancy;
    let opacity = settings.window_opacity;
    let forced_dark = platform::forced_dark_for_pref(settings.theme);
    let bounds = Bounds::centered(None, size(px(1280.0), px(800.0)), cx);
    let Ok(window) = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(720.0), px(460.0))),
            window_background: platform::window_background_appearance(vibrancy, opacity),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some("Veloce".into()),
                appears_transparent: true,
                traffic_light_position: Some(gpui::point(px(20.0), px(18.0))),
            }),
            ..Default::default()
        },
        |_, cx| new_workspace(persist, startup, cx),
    ) else {
        return;
    };

    window
        .update(cx, |workspace, window, cx| {
            platform::apply_window_surface(window, vibrancy, opacity, forced_dark);
            workspace.start(window, cx);
        })
        .ok();
}

fn main() {
    let app = Application::new().with_assets(EmbeddedAssets);

    app.run(|cx: &mut App| {
        // Load everything saved before the window exists, so the first frame is
        // already the restored layout.
        let (persist, startup) = persist::Persist::open();
        actions::install_keymap(cx, &startup.settings.shortcuts, startup.settings.keymap_preset);
        settings_apply::init(cx, startup.settings.clone());
        updates::UpdateCenter::init(cx);
        cx.set_global(persist.clone());
        open_workspace_window(cx, persist.clone(), startup);

        // App-level actions work across all workspace windows and Settings.
        cx.on_action(|_: &actions::NewWindow, cx| {
            let persist = cx.global::<persist::Persist>().clone();
            let startup = persist.snapshot_for_new_window(cx.global::<AppSettings>().clone());
            open_workspace_window(cx, persist, startup);
        });
        cx.on_action(|_: &actions::OpenSettings, cx| settings_window::open(cx));
        cx.on_action(|_: &actions::CheckForUpdates, cx| settings_window::open_updates(cx));
        cx.on_action(|_: &actions::Quit, cx| cx.quit());
        settings_apply::install_menus(cx);
        // Closing the last window ends the app.
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        platform::apply_app_icon();
        cx.activate(true);
    });
}
