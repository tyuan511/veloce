//! Changing settings at run time: update the global value, push the parts other
//! code caches (theme, vibrancy, row height, folder defaults), save, and repaint.
//!
//! Every window edits through [`commit`], so the main window and the Settings
//! window can never disagree about what is set.

use gpui::App;

use crate::{i18n::tr, persist::Persist, platform, settings::AppSettings, theme};

/// Make the visual parts of `settings` take effect.
fn apply_visuals(settings: &AppSettings) {
    crate::i18n::set_lang(settings.language.resolve(crate::i18n::system_lang()));
    theme::set_preference(settings.theme);
    theme::set_vibrancy(settings.vibrancy);
    theme::set_window_opacity(settings.window_opacity);
    theme::set_row_height(settings.density.row_height());
}

/// Sync native macOS window vibrancy & appearance across every open window.
pub fn sync_all_window_surfaces(cx: &mut App, settings: &AppSettings) {
    let forced_dark = platform::forced_dark_for_pref(settings.theme);
    let vibrancy = settings.vibrancy;
    let opacity = settings.window_opacity;
    for handle in cx.windows() {
        let _ = handle.update(cx, |_, window, _| {
            platform::apply_window_surface(window, vibrancy, opacity, forced_dark);
        });
    }
}

/// The macOS menu bar. Rebuilt when the language changes, since its labels are
/// fixed text handed to the OS rather than something we render each frame.
pub fn install_menus(cx: &mut App) {
    cx.set_menus(vec![
        gpui::Menu {
            name: "Veloce".into(),
            items: vec![
                gpui::MenuItem::action(tr("Check for Updates…"), crate::actions::CheckForUpdates),
                gpui::MenuItem::separator(),
                gpui::MenuItem::action(tr("Settings…"), crate::actions::OpenSettings),
                gpui::MenuItem::separator(),
                gpui::MenuItem::action(tr("Quit Veloce"), crate::actions::Quit),
            ],
        },
        gpui::Menu {
            name: tr("File").into(),
            items: vec![
                gpui::MenuItem::action(tr("New Window"), crate::actions::NewWindow),
                gpui::MenuItem::action(tr("New Tab"), crate::actions::NewTab),
                gpui::MenuItem::action(tr("New folder"), crate::actions::NewFolder),
                gpui::MenuItem::separator(),
                gpui::MenuItem::action(tr("Close Tab"), crate::actions::CloseTab),
            ],
        },
        gpui::Menu {
            name: tr("Edit").into(),
            items: vec![
                gpui::MenuItem::action(tr("Undo"), crate::actions::UndoAction),
                gpui::MenuItem::separator(),
                gpui::MenuItem::action(tr("Cut"), crate::actions::CutItems),
                gpui::MenuItem::action(tr("Copy"), crate::actions::CopyItems),
                gpui::MenuItem::action(tr("Paste"), crate::actions::PasteItems),
                gpui::MenuItem::action(tr("Select All"), crate::actions::SelectAll),
            ],
        },
    ]);
}

/// Install the settings loaded at start-up as the global value.
pub fn init(cx: &mut App, settings: AppSettings) {
    apply_visuals(&settings);
    cx.set_global(settings);
}

/// Apply `change` to the settings, then apply, save and repaint.
pub fn commit(cx: &mut App, change: impl FnOnce(&mut AppSettings)) {
    let before = cx.global::<AppSettings>().clone();
    let mut after = before.clone();
    change(&mut after);
    if after == before {
        return;
    }
    apply_visuals(&after);
    if after.shortcuts != before.shortcuts || after.keymap_preset != before.keymap_preset {
        crate::actions::install_keymap(cx, &after.shortcuts, after.keymap_preset);
    }
    if let Some(persist) = cx.try_global::<Persist>().cloned() {
        persist.set_defaults(after.default_view, after.default_sort);
        persist.save_settings(cx, &after);
        // A smaller cache limit takes effect now, not at the next launch.
        if after.thumbnail_cache_mb < before.thumbnail_cache_mb {
            persist.prune_thumbnails(cx, after.cache_limit_bytes());
        }
    }
    let language_changed = after.language != before.language;
    let surface_changed = after.theme != before.theme
        || after.vibrancy != before.vibrancy
        || after.window_opacity != before.window_opacity;
    let snapshot = after.clone();
    cx.set_global(after);
    if language_changed {
        install_menus(cx);
    }
    if surface_changed {
        sync_all_window_surfaces(cx, &snapshot);
    }
    cx.refresh_windows();
}
