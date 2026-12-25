//! The Settings window: a second OS window with a module list on the left and the
//! selected module's controls on the right.
//!
//! Controls edit the global settings through [`settings_apply::commit`], so a change
//! is live in the main window at once. Connection management (SSH, S3, WebDAV) also
//! lives here: new kinds of remote just add a module section and a form.

use crate::i18n::{LanguagePref, tr, trf};
use std::sync::Arc;

use gpui::{
    AnyElement, AnyWindowHandle, App, Context, Div, Entity, FontWeight, Global, Hsla, MouseButton,
    Render, Window, WindowBounds, WindowOptions, div, hsla, prelude::*, px, relative, rgb, size,
    svg, transparent_black,
};
use veloce_store::{SavedConnection, Store};

use crate::{
    connections::{self, Draft, Field, Kind},
    icons,
    keymap::{self, Overrides},
    persist::Persist,
    platform, remote, secrets,
    settings::{
        AppSettings, CACHE_CHOICES_MB, DEFAULT_WINDOW_OPACITY, Density, KeymapPreset,
        OPACITY_CHOICES, OnConflict, Startup, ThemePref, UpdateMirrorPref,
    },
    settings_apply, terminals,
    text_input::TextInput,
    theme,
    ui_kit::{
        ButtonTone, action_button, input_frame, inset_note, inset_row, inset_section, key_badge,
        pill_badge, segmented, toggle_switch,
    },
    updater,
    updates::{UpdateService, UpdateState},
    view::ViewMode,
};

/// The open Settings window, so a second request focuses it instead of opening
/// another.
struct SettingsWindow {
    window: AnyWindowHandle,
    view: Entity<SettingsView>,
}

impl Global for SettingsWindow {}

/// Open Settings, or bring the open one to the front.
pub fn open(cx: &mut App) {
    open_module(None, cx);
}

/// Open Settings directly on the Software Updates page, triggering an initial
/// check if none has run yet.
pub fn open_updates(cx: &mut App) {
    open_module(Some(Module::Updates), cx);
    if let Some(service) = cx.try_global::<UpdateService>().map(|s| s.0.clone())
        && matches!(service.read(cx).state, UpdateState::Idle)
    {
        service.update(cx, |center, cx| center.check_updates(cx));
    }
}

fn open_module(initial: Option<Module>, cx: &mut App) {
    if let Some((window, view)) = cx
        .try_global::<SettingsWindow>()
        .map(|existing| (existing.window, existing.view.clone()))
        && window
            .update(cx, |_, window, cx| {
                if let Some(module) = initial {
                    view.update(cx, |settings, cx| {
                        settings.module = module;
                        settings.form = None;
                        cx.notify();
                    });
                }
                window.activate_window();
            })
            .is_ok()
    {
        return;
    }
    let persist = cx
        .try_global::<Persist>()
        .cloned()
        .unwrap_or_else(Persist::disabled);
    let current = cx.global::<AppSettings>().clone();
    let vibrancy = current.vibrancy;
    let opacity = current.window_opacity;
    let forced_dark = platform::forced_dark_for_pref(current.theme);
    let bounds = gpui::Bounds::centered(None, size(px(860.0), px(620.0)), cx);
    let start_module = initial.unwrap_or(Module::General);
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(680.0), px(460.0))),
            window_background: platform::window_background_appearance(vibrancy, opacity),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some(tr("Settings").into()),
                appears_transparent: true,
                traffic_light_position: Some(gpui::point(px(20.0), px(18.0))),
            }),
            ..Default::default()
        },
        move |window, cx| {
            theme::set_appearance(window.appearance());
            platform::apply_window_surface(window, vibrancy, opacity, forced_dark);
            // Follow the OS light/dark switch like the main window does.
            window
                .observe_window_appearance(|window, _| {
                    if theme::set_appearance(window.appearance()) {
                        window.refresh();
                    }
                })
                .detach();
            cx.new(|cx| SettingsView::new(persist, start_module, cx))
        },
    );
    if let Ok(handle) = opened {
        let view = handle.entity(cx).expect("settings view entity");
        cx.set_global(SettingsWindow {
            window: handle.into(),
            view,
        });
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Module {
    General,
    Appearance,
    Files,
    Preview,
    Search,
    Shortcuts,
    Connections,
    Updates,
    Storage,
    About,
}

impl Module {
    fn label(self) -> &'static str {
        match self {
            Module::General => tr("General"),
            Module::Appearance => tr("Appearance"),
            Module::Files => tr("Files"),
            Module::Preview => tr("Preview"),
            Module::Search => tr("Search"),
            Module::Shortcuts => tr("Shortcuts"),
            Module::Connections => tr("Connections"),
            Module::Updates => tr("Software Updates"),
            Module::Storage => tr("Storage"),
            Module::About => tr("About"),
        }
    }

    fn description(self) -> &'static str {
        match self {
            Module::General => tr("Configure startup, language, and default folder layout."),
            Module::Appearance => tr("Customize theme, Liquid Glass translucency, and list density."),
            Module::Files => tr("Manage file conflicts, terminal launcher, and deletion policy."),
            Module::Preview => tr("Control Quick Look thumbnails and cache budget."),
            Module::Search => tr("Configure recursive fuzzy file search behavior."),
            Module::Shortcuts => tr("Customize keyboard shortcuts for navigation and actions."),
            Module::Connections => tr("Manage SFTP, S3, and WebDAV remote servers."),
            Module::Updates => tr("Check for new versions with automatic mirror selection."),
            Module::Storage => tr("Inspect database location, thumbnail cache, and defaults."),
            Module::About => tr("Version information and open-source attributions."),
        }
    }

    fn icon_and_color(self) -> (&'static str, Hsla) {
        match self {
            Module::General => (icons::SETTINGS, theme::accent()),
            Module::Appearance => (icons::PALETTE, theme::purple()),
            Module::Files => (icons::FOLDER, theme::accent()),
            Module::Preview => (icons::EYE, theme::green()),
            Module::Search => (icons::SEARCH, theme::accent()),
            Module::Shortcuts => (icons::KEYBOARD, theme::amber()),
            Module::Connections => (icons::GLOBE, theme::green()),
            Module::Updates => (icons::DOWNLOAD, theme::accent()),
            Module::Storage => (icons::DISK, theme::text_muted()),
            Module::About => (icons::INFO, theme::accent()),
        }
    }
}

/// An "add connection" form in progress.
struct ConnectionForm {
    /// The saved connection being edited; `None` when adding a new one.
    editing: Option<i64>,
    kind: Kind,
    name: Entity<TextInput>,
    fields: Vec<(Field, Entity<TextInput>)>,
    /// Also mount it as a local folder through FUSE.
    mount: bool,
    /// Allow writes (write-back staging) on the FUSE mount.
    mount_writable: bool,
    error: Option<String>,
}

/// An installed terminal application, with its icon once that has loaded.
struct TerminalChoice {
    name: String,
    icon: Option<Arc<gpui::Image>>,
}

struct SettingsView {
    module: Module,
    persist: Persist,
    connections: Vec<SavedConnection>,
    connection_notice: Option<String>,
    form: Option<ConnectionForm>,
    terminal_menu_open: bool,
    thumbnail_bytes: Option<u64>,
    terminals: Vec<TerminalChoice>,
    /// The command whose new shortcut is being recorded.
    recording: Option<&'static str>,
    shortcut_error: Option<String>,
    _subscriptions: Vec<gpui::Subscription>,
}

impl SettingsView {
    fn new(persist: Persist, initial_module: Module, cx: &mut Context<Self>) -> Self {
        // Registered once and gated on `recording`: removing an interceptor from
        // inside its own callback is not safe.
        let this = cx.entity().downgrade();
        let record_keys = cx.intercept_keystrokes(move |event, window, cx| {
            let is_settings = cx
                .try_global::<SettingsWindow>()
                .is_some_and(|w| w.window == window.window_handle());
            if !is_settings {
                return;
            }
            let keystroke = event.keystroke.clone();
            this.update(cx, |view, cx| view.record(&keystroke, cx)).ok();
        });
        let mut subscriptions = vec![record_keys];
        if let Some(update_center) = cx.try_global::<UpdateService>().map(|s| s.0.clone()) {
            subscriptions.push(cx.observe(&update_center, |_, _, cx| cx.notify()));
        }
        let mut view = Self {
            module: initial_module,
            persist,
            connections: Vec::new(),
            connection_notice: None,
            form: None,
            terminal_menu_open: false,
            thumbnail_bytes: None,
            terminals: Vec::new(),
            recording: None,
            shortcut_error: None,
            _subscriptions: subscriptions,
        };
        view.load_terminals(cx);
        view.reload_connections(cx);
        view.reload_cache_size(cx);
        view
    }

    /// Find installed terminals and load their icons, off the UI thread.
    fn load_terminals(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async move {
                    terminals::find_installed(&terminals::default_roots())
                        .into_iter()
                        .map(|terminal| {
                            let icon = terminals::icon_png(&terminal.bundle, 64);
                            (terminal.name, icon)
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            this.update(cx, |view, cx| {
                view.terminals = found
                    .into_iter()
                    .map(|(name, png)| TerminalChoice {
                        name,
                        icon: png.map(|bytes| {
                            Arc::new(gpui::Image::from_bytes(gpui::ImageFormat::Png, bytes))
                        }),
                    })
                    .collect();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn pick_terminal(&mut self, name: &str, cx: &mut Context<Self>) {
        let name = name.to_string();
        self.terminal_menu_open = false;
        settings_apply::commit(cx, |settings| settings.terminal_app = name);
        cx.notify();
    }

    /// A key arrived while the window is open. Only acts while recording.
    fn record(&mut self, keystroke: &gpui::Keystroke, cx: &mut Context<Self>) {
        let Some(action) = self.recording else {
            return;
        };
        if keymap::is_modifier_only(&keystroke.key) {
            return;
        }
        cx.stop_propagation();
        self.recording = None;
        if keystroke.key == "escape" && !keystroke.modifiers.modified() {
            self.shortcut_error = None;
            cx.notify();
            return;
        }
        let binding = keystroke.unparse();
        let current = cx.global::<AppSettings>().shortcuts.clone();
        match keymap::add_binding(&current, action, &binding) {
            Ok(next) => {
                self.shortcut_error = None;
                settings_apply::commit(cx, |settings| settings.shortcuts = next);
            }
            Err(refusal) => {
                self.shortcut_error = Some(refusal.message(&keymap::display(&binding)));
            }
        }
        cx.notify();
    }

    fn change_shortcuts(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&Overrides) -> Overrides,
    ) {
        self.recording = None;
        self.shortcut_error = None;
        let next = change(&cx.global::<AppSettings>().shortcuts);
        settings_apply::commit(cx, |settings| settings.shortcuts = next);
        cx.notify();
    }

    fn store(&self) -> Option<Arc<Store>> {
        self.persist.store()
    }

    fn reload_connections(&mut self, cx: &mut Context<Self>) {
        let Some(store) = self.store() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let list = cx
                .background_executor()
                .spawn(async move { store.list_connections().unwrap_or_default() })
                .await;
            this.update(cx, |view, cx| {
                view.connections = list;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn reload_cache_size(&mut self, cx: &mut Context<Self>) {
        let Some(store) = self.store() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let bytes = cx
                .background_executor()
                .spawn(async move { store.thumbnail_bytes().ok() })
                .await;
            this.update(cx, |view, cx| {
                view.thumbnail_bytes = bytes;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn open_form(&mut self, kind: Kind, cx: &mut Context<Self>) {
        self.open_form_for(kind, None, cx);
    }

    fn edit_connection(&mut self, id: i64, cx: &mut Context<Self>) {
        let Some(connection) = self.connections.iter().find(|c| c.id == id).cloned() else {
            return;
        };
        let Some(kind) = Kind::from_key(&connection.kind) else {
            return;
        };
        self.open_form_for(kind, Some(connection), cx);
    }

    fn open_form_for(
        &mut self,
        kind: Kind,
        existing: Option<SavedConnection>,
        cx: &mut Context<Self>,
    ) {
        let editing = existing.as_ref().map(|connection| connection.id);
        let stored = existing
            .as_ref()
            .map(|connection| connections::stored_values(&connection.config))
            .unwrap_or_default();
        let name = cx.new(|cx| {
            let mut input = TextInput::new(tr("Name, e.g. Production server"), cx);
            if let Some(connection) = &existing {
                input.set_content(connection.name.clone(), cx);
            }
            input
        });
        let fields = connections::fields_for(kind)
            .iter()
            .map(|field| {
                let value = stored
                    .iter()
                    .find(|(key, _)| key == field.key)
                    .map(|(_, value)| value.clone());
                let input = cx.new(|cx| {
                    // A saved secret is not shown again; blank means "keep it".
                    let placeholder = if editing.is_some() && field.secret {
                        tr("Leave blank to keep the saved one")
                    } else {
                        field.placeholder
                    };
                    let mut input = TextInput::new(placeholder, cx);
                    input.set_masked(field.secret);
                    if let Some(value) = value {
                        input.set_content(value, cx);
                    }
                    input
                });
                (*field, input)
            })
            .collect();
        let mount = existing
            .as_ref()
            .is_some_and(|connection| connections::wants_mount(&connection.config));
        let mount_writable = existing
            .as_ref()
            .is_some_and(|connection| connections::wants_writable_mount(&connection.config));
        self.form = Some(ConnectionForm {
            editing,
            mount,
            mount_writable,
            kind,
            name,
            fields,
            error: None,
        });
        cx.notify();
    }

    fn save_form(&mut self, cx: &mut Context<Self>) {
        let store = self.store();
        let Some(form) = self.form.as_mut() else {
            return;
        };
        let draft = Draft {
            mount: form.mount,
            kind: form.kind,
            name: form.name.read(cx).content().to_string(),
            values: form
                .fields
                .iter()
                .map(|(field, input)| (field.key.to_string(), input.read(cx).content().to_string()))
                .collect(),
        };
        let editing = form.editing;
        let mount_writable = form.mount && form.mount_writable;
        let config = match connections::validate_with(&draft, editing.is_some()) {
            Ok(config) => connections::with_mount_writable(&config, mount_writable),
            Err(message) => {
                form.error = Some(message);
                cx.notify();
                return;
            }
        };
        let Some(store) = store else {
            form.error =
                Some(tr("Saving is unavailable: the state database could not be opened").into());
            cx.notify();
            return;
        };
        let kind = draft.kind.key();
        let name = draft.name.trim().to_string();
        let secret = connections::secret_of(&draft);
        cx.spawn(async move |this, cx| {
            // Row first, then the keychain; if the keychain refuses on a new
            // connection the row is removed again, so one never exists without
            // its secret.
            let result = cx
                .background_executor()
                .spawn(async move {
                    let duplicate = || tr("A connection with this name already exists").to_string();
                    let id = match editing {
                        Some(id) => {
                            store
                                .update_connection(id, &name, &config)
                                .map_err(|_| duplicate())?;
                            id
                        }
                        None => store
                            .add_connection(kind, &name, &config)
                            .map_err(|_| duplicate())?,
                    };
                    if let Some(secret) = secret
                        && let Err(error) = secrets::save(id, &secret)
                    {
                        if editing.is_none() {
                            let _ = store.delete_connection(id);
                        }
                        return Err(trf("Cannot save to the keychain: {}", &[&error]));
                    }
                    Ok(id)
                })
                .await;
            this.update(cx, |view, cx| {
                match result {
                    Ok(id) => {
                        view.form = None;
                        view.reload_connections(cx);
                        remote::notify_changed(cx, editing.map(|_| id));
                    }
                    Err(message) => {
                        if let Some(form) = view.form.as_mut() {
                            form.error = Some(message);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Import concrete hosts from `~/.ssh/config` into saved connections,
    /// skipping any names that already exist.
    fn import_ssh_config(&mut self, cx: &mut Context<Self>) {
        let Some(store) = self.persist.store() else {
            return;
        };
        let default_user = std::env::var("USER").unwrap_or_else(|_| "root".to_string());
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let hosts = vfs_core::ssh_config::discover_default_ssh_hosts();
                    let mut imported = 0usize;
                    for host in hosts {
                        let mut map = serde_json::Map::new();
                        map.insert("host".into(), serde_json::Value::String(host.hostname));
                        map.insert(
                            "user".into(),
                            serde_json::Value::String(
                                host.user.unwrap_or_else(|| default_user.clone()),
                            ),
                        );
                        if let Some(port) = host.port {
                            map.insert("port".into(), serde_json::Value::from(port));
                        }
                        if let Some(key) = host.identity_file {
                            map.insert("key".into(), serde_json::Value::String(key));
                        }
                        let json = serde_json::Value::Object(map).to_string();
                        if store.add_connection("ssh", &host.alias, &json).is_ok() {
                            imported += 1;
                        }
                    }
                    let list = store.list_connections().unwrap_or_default();
                    (imported, list)
                })
                .await;
            this.update(cx, |view, cx| {
                let (imported, list) = result;
                view.connections = list;
                view.connection_notice = Some(if imported > 0 {
                    trf("Imported {} SSH host(s) from ~/.ssh/config", &[&imported.to_string()])
                } else {
                    tr("No new SSH hosts found in ~/.ssh/config").to_string()
                });
                remote::notify_changed(cx, None);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Import S3-compatible profiles from `~/.aws/config` & `~/.aws/credentials`,
    /// storing secrets in the macOS Keychain rather than SQLite.
    fn import_aws_profiles(&mut self, cx: &mut Context<Self>) {
        let Some(store) = self.persist.store() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let profiles = vfs_core::aws_config::discover_default_aws_profiles();
                    let mut imported = 0usize;
                    for profile in profiles {
                        let Some(access_key) = profile.access_key_id else {
                            continue;
                        };
                        let mut map = serde_json::Map::new();
                        map.insert("bucket".into(), serde_json::Value::String(profile.name.clone()));
                        map.insert("access_key".into(), serde_json::Value::String(access_key));
                        if let Some(region) = profile.region {
                            map.insert("region".into(), serde_json::Value::String(region));
                        }
                        if let Some(endpoint) = profile.endpoint_url {
                            map.insert("endpoint".into(), serde_json::Value::String(endpoint));
                        }
                        let json = serde_json::Value::Object(map).to_string();
                        if let Ok(id) = store.add_connection("s3", &profile.name, &json) {
                            if let Some(secret) = profile.secret_access_key {
                                let _ = crate::secrets::save(id, &secret);
                            }
                            imported += 1;
                        }
                    }
                    let list = store.list_connections().unwrap_or_default();
                    (imported, list)
                })
                .await;
            this.update(cx, |view, cx| {
                let (imported, list) = result;
                view.connections = list;
                view.connection_notice = Some(if imported > 0 {
                    trf("Imported {} AWS profile(s) (edit bucket name if needed)", &[&imported.to_string()])
                } else {
                    tr("No new AWS profiles found in ~/.aws/credentials").to_string()
                });
                remote::notify_changed(cx, None);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn delete_connection(&mut self, id: i64, cx: &mut Context<Self>) {
        let Some(store) = self.store() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .spawn(async move {
                    if store.delete_connection(id).is_ok() {
                        secrets::delete(id);
                    }
                })
                .await;
            this.update(cx, |view, cx| {
                view.reload_connections(cx);
                remote::notify_changed(cx, Some(id));
            })
            .ok();
        })
        .detach();
    }
}

// ---- small building blocks ---------------------------------------------------

fn eid(name: String) -> gpui::ElementId {
    gpui::ElementId::Name(name.into())
}

fn page(_title: &str, children: Vec<AnyElement>) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(px(20.0))
        .children(children)
        .into_any_element()
}

fn section(title: &str, rows: Vec<AnyElement>) -> AnyElement {
    inset_section(title, rows)
}

fn row(label: &str, hint: Option<&str>, control: AnyElement) -> AnyElement {
    inset_row(label, hint, control)
}

fn note(text: &str) -> AnyElement {
    inset_note(text)
}

fn toggle(
    id: impl Into<gpui::ElementId>,
    on: bool,
    change: impl Fn(bool, &mut App) + 'static,
) -> AnyElement {
    toggle_switch(id, on, change)
}

fn labels<T: Copy>(items: &[T], label: impl Fn(T) -> &'static str) -> Vec<(T, String)> {
    items
        .iter()
        .map(|item| (*item, label(*item).to_string()))
        .collect()
}

fn button(
    id: impl Into<gpui::ElementId>,
    text: &str,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    action_button(id, text.to_string(), ButtonTone::Secondary, on_click)
}

fn primary_button(
    id: impl Into<gpui::ElementId>,
    text: &str,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    action_button(id, text.to_string(), ButtonTone::Primary, on_click)
}

fn danger_button(
    id: impl Into<gpui::ElementId>,
    text: &str,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    action_button(id, text.to_string(), ButtonTone::Danger, on_click)
}

fn field_box(input: &Entity<TextInput>, width: f32) -> AnyElement {
    input_frame(input.clone(), Some(width), false).into_any_element()
}

fn human_bytes(bytes: u64) -> String {
    vfs_core::entry::format_size(bytes)
}

/// Miniature macOS window preview tile for the Appearance theme cards
/// (modeled directly on VeloDB & macOS System Settings).
fn mini_theme_window(dark: bool, accent: Hsla, round_left: bool, round_right: bool) -> Div {
    let chrome_bg = if dark { rgb(0x161a24) } else { rgb(0xf1f4f9) };
    let side_bg = if dark { rgb(0x11151e) } else { rgb(0xe8edf5) };
    let body_bg = if dark { rgb(0x1b202d) } else { rgb(0xffffff) };
    let line_1 = if dark {
        hsla(0.0, 0.0, 1.0, 0.16)
    } else {
        hsla(222.0 / 360.0, 0.47, 0.11, 0.14)
    };
    let line_2 = if dark {
        hsla(0.0, 0.0, 1.0, 0.08)
    } else {
        hsla(222.0 / 360.0, 0.47, 0.11, 0.07)
    };
    let border = if dark {
        hsla(0.0, 0.0, 1.0, 0.08)
    } else {
        hsla(222.0 / 360.0, 0.47, 0.11, 0.08)
    };

    div()
        .size_full()
        .when(round_left, |d| d.rounded_l(px(6.5)))
        .when(round_right, |d| d.rounded_r(px(6.5)))
        .bg(body_bg)
        .flex()
        .flex_col()
        .child(
            div()
                .h(px(15.0))
                .px(px(7.0))
                .when(round_left, |d| d.rounded_tl(px(6.5)))
                .when(round_right, |d| d.rounded_tr(px(6.5)))
                .bg(chrome_bg)
                .border_b_1()
                .border_color(border)
                .flex()
                .items_center()
                .gap(px(3.5))
                .child(div().size(px(4.5)).rounded_full().bg(rgb(0xff5f57)))
                .child(div().size(px(4.5)).rounded_full().bg(rgb(0xfebc2e)))
                .child(div().size(px(4.5)).rounded_full().bg(rgb(0x28c840))),
        )
        .child(
            div()
                .flex_1()
                .flex()
                .child(
                    div()
                        .w(px(36.0))
                        .h_full()
                        .when(round_left, |d| d.rounded_bl(px(6.5)))
                        .bg(side_bg)
                        .border_r_1()
                        .border_color(border)
                        .p(px(5.0))
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(div().h(px(5.0)).w_full().rounded(px(2.5)).bg(accent))
                        .child(div().h(px(4.0)).w(px(22.0)).rounded(px(2.0)).bg(line_1))
                        .child(div().h(px(4.0)).w(px(18.0)).rounded(px(2.0)).bg(line_2)),
                )
                .child(
                    div()
                        .flex_1()
                        .h_full()
                        .p(px(7.0))
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .child(div().h(px(5.0)).w(px(56.0)).rounded(px(2.5)).bg(line_1))
                        .child(div().h(px(4.5)).w_full().rounded(px(2.0)).bg(line_2))
                        .child(div().h(px(4.5)).w(px(64.0)).rounded(px(2.0)).bg(line_2))
                        .child(
                            div()
                                .h(px(4.5))
                                .w(px(44.0))
                                .rounded(px(2.0))
                                .bg(theme::with_alpha(accent, 0.35)),
                        ),
                ),
        )
}

// ---- the modules ---------------------------------------------------------------

impl SettingsView {
    fn render_module(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let settings = cx.global::<AppSettings>().clone();
        match self.module {
            Module::General => self.general(&settings),
            Module::Appearance => appearance(&settings),
            Module::Files => self.files(&settings, cx),
            Module::Preview => preview(&settings),
            Module::Search => search(&settings),
            Module::Shortcuts => self.shortcuts_page(&settings, cx),
            Module::Connections => self.connections_page(cx),
            Module::Updates => self.updates_page(&settings, cx),
            Module::Storage => self.storage(cx),
            Module::About => about(),
        }
    }

    fn general(&self, s: &AppSettings) -> AnyElement {
        let sort_options: Vec<(vfs_core::SortKey, String)> = vfs_core::SortKey::ALL
            .iter()
            .map(|key| {
                (
                    *key,
                    match key {
                        vfs_core::SortKey::Modified => tr("Modified"),
                        vfs_core::SortKey::Created => tr("Created"),
                        other => crate::context_menu::sort_key_label(*other),
                    }
                    .to_string(),
                )
            })
            .collect();
        page(
            tr("General"),
            vec![
                section(
                    tr("Language"),
                    vec![row(
                        tr("Interface language"),
                        Some(tr("System follows the macOS language setting.")),
                        segmented(
                            "language",
                            &labels(&LanguagePref::ALL, LanguagePref::label),
                            s.language,
                            |value, cx| settings_apply::commit(cx, |s| s.language = value),
                        ),
                    )],
                ),
                section(
                    tr("Startup"),
                    vec![row(
                        tr("When Veloce starts"),
                        Some(tr("The command-line folder, if you pass one, always wins.")),
                        segmented(
                            "startup",
                            &labels(&Startup::ALL, Startup::label),
                            s.startup,
                            |value, cx| settings_apply::commit(cx, |s| s.startup = value),
                        ),
                    )],
                ),
                section(
                    tr("New folders"),
                    vec![
                        row(
                            tr("Default view"),
                            Some(tr("For folders you have not customised, as in Finder.")),
                            segmented(
                                "view",
                                &[
                                    (ViewMode::Icons, tr("Icons").to_string()),
                                    (ViewMode::List, tr("List").to_string()),
                                    (ViewMode::Columns, tr("Columns").to_string()),
                                ],
                                s.default_view,
                                |value, cx| settings_apply::commit(cx, |s| s.default_view = value),
                            ),
                        ),
                        row(
                            tr("Sort by"),
                            None,
                            segmented(
                                "sort-key",
                                &sort_options,
                                s.default_sort.key,
                                |value, cx| {
                                    settings_apply::commit(cx, |s| s.default_sort.key = value)
                                },
                            ),
                        ),
                        row(
                            tr("Order"),
                            None,
                            segmented(
                                "sort-order",
                                &[
                                    (false, tr("Ascending").to_string()),
                                    (true, tr("Descending").to_string()),
                                ],
                                s.default_sort.descending,
                                |value, cx| {
                                    settings_apply::commit(cx, |s| {
                                        s.default_sort.descending = value
                                    })
                                },
                            ),
                        ),
                        row(
                            tr("Keep folders on top"),
                            None,
                            toggle("folders-first", s.default_sort.dirs_first, |on, cx| {
                                settings_apply::commit(cx, |s| s.default_sort.dirs_first = on)
                            }),
                        ),
                        row(
                            tr("Show hidden files"),
                            Some(tr("Files whose names start with a dot. Also ⇧⌘.")),
                            toggle("show-hidden", s.show_hidden, |on, cx| {
                                settings_apply::commit(cx, |s| s.show_hidden = on)
                            }),
                        ),
                    ],
                ),
            ],
        )
    }

    fn files(&self, s: &AppSettings, cx: &mut Context<Self>) -> AnyElement {
        let entity = cx.entity();
        let icon_of = |icon: &Option<Arc<gpui::Image>>| match icon {
            Some(icon) => gpui::img(icon.clone())
                .w(px(18.))
                .h(px(18.))
                .into_any_element(),
            None => div()
                .w(px(18.))
                .h(px(18.))
                .rounded_md()
                .bg(theme::bg_hover())
                .into_any_element(),
        };
        // The saved app may not be installed (or the scan may still be running);
        // it still has to show up as the current value.
        let current = self
            .terminals
            .iter()
            .find(|terminal| terminal.name == s.terminal_app)
            .map(|terminal| terminal.icon.clone())
            .unwrap_or(None);
        let menu_open = self.terminal_menu_open;
        let toggle_entity = entity.clone();
        let trigger = div()
            .id("terminal-select")
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .h(px(28.))
            .px(px(10.0))
            .min_w(px(190.))
            .rounded(px(9.0))
            .bg(theme::glass_capsule_bg())
            .border_1()
            .border_color(if menu_open {
                theme::accent()
            } else {
                theme::glass_rim()
            })
            .cursor_pointer()
            .hover(|this| {
                this.bg(theme::glass_hover_pill())
                    .border_color(theme::glass_rim_strong())
            })
            .on_click(move |_, _, cx| {
                toggle_entity.update(cx, |view, cx| {
                    view.terminal_menu_open = !view.terminal_menu_open;
                    cx.notify();
                });
            })
            .child(icon_of(&current))
            .child(
                div()
                    .flex_1()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::text())
                    .child(s.terminal_app.clone()),
            )
            .child(
                svg()
                    .path(icons::CHEVRON_DOWN)
                    .w(px(11.0))
                    .h(px(11.0))
                    .text_color(theme::text_faint()),
            );
        let options: Vec<AnyElement> = self
            .terminals
            .iter()
            .map(|terminal| {
                let name = terminal.name.clone();
                let selected = s.terminal_app == terminal.name;
                let entity = entity.clone();
                let pick = name.clone();
                div()
                    .id(eid(format!("terminal-{name}")))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .px(px(9.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .cursor_pointer()
                    .when(selected, |d| d.bg(theme::accent_soft()))
                    .hover(|this| this.bg(theme::glass_hover_pill()))
                    .on_click(move |_, _, cx| {
                        entity.update(cx, |view, cx| view.pick_terminal(&pick, cx));
                    })
                    .child(icon_of(&terminal.icon))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(12.5))
                            .text_color(theme::text())
                            .child(name),
                    )
                    .child(
                        div()
                            .w(px(14.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(selected, |d| {
                                d.child(
                                    svg()
                                        .path(icons::CHECK)
                                        .w(px(12.0))
                                        .h(px(12.0))
                                        .text_color(theme::accent()),
                                )
                            }),
                    )
                    .into_any_element()
            })
            .collect();
        let control = div()
            .relative()
            .child(trigger)
            .when(menu_open && !options.is_empty(), |this| {
                this.child(gpui::deferred(
                    div()
                        .absolute()
                        .top(px(34.))
                        .right_0()
                        .min_w(px(228.))
                        .p(px(5.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .rounded(px(13.0))
                        .border_1()
                        .border_color(theme::glass_rim_strong())
                        .bg(theme::popover_bg())
                        .shadow(theme::glass_shadow())
                        .occlude()
                        .children(options),
                ))
            })
            .into_any_element();
        page(
            tr("Files"),
            vec![
                section(
                    tr("Copy and move"),
                    vec![row(
                        tr("When a file with the same name exists"),
                        Some(tr("Applies to paste, F5 and F6.")),
                        segmented(
                            "conflict",
                            &labels(&OnConflict::ALL, OnConflict::label),
                            s.on_conflict,
                            |value, cx| settings_apply::commit(cx, |s| s.on_conflict = value),
                        ),
                    )],
                ),
                section(
                    tr("Terminal"),
                    vec![row(
                        tr("Default terminal"),
                        Some(tr("Used by Open in Terminal.")),
                        control,
                    )],
                ),
                section(
                    tr("Deleting"),
                    vec![note(tr(
                        "Delete always moves items to the Trash. Veloce has no way to delete permanently.",
                    ))],
                ),
            ],
        )
    }

    fn connections_page(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let entity = cx.entity();
        let has_store = self.store().is_some();
        let list: Vec<AnyElement> = if self.connections.is_empty() {
            vec![note(if has_store {
                tr("No connections yet. Add one to reach a server from the file list.")
            } else {
                tr("Connections cannot be saved: the state database could not be opened.")
            })]
        } else {
            self.connections
                .iter()
                .map(|connection| {
                    let kind = Kind::from_key(&connection.kind);
                    let id = connection.id;
                    let entity = entity.clone();
                    let edit_entity = entity.clone();
                    row(
                        &connection.name,
                        Some(&format!(
                            "{} · {}",
                            kind.map(Kind::label).unwrap_or(tr("Unknown")),
                            kind.map(|k| connections::summary(k, &connection.config))
                                .unwrap_or_default()
                        )),
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
                            .child(button(
                                eid(format!("edit-{id}")),
                                tr("Edit"),
                                move |_, cx| {
                                    edit_entity.update(cx, |view, cx| view.edit_connection(id, cx));
                                },
                            ))
                            .child(danger_button(
                                eid(format!("del-{id}")),
                                tr("Remove"),
                                move |_, cx| {
                                    entity
                                        .update(cx, |view, cx| view.delete_connection(id, cx));
                                },
                            ))
                            .into_any_element(),
                    )
                })
                .collect()
        };

        let mut children = vec![section(tr("Saved connections"), list)];
        match &self.form {
            None => {
                let adders: Vec<AnyElement> = Kind::ALL
                    .iter()
                    .map(|kind| {
                        let kind = *kind;
                        let entity = entity.clone();
                        button(
                            eid(format!("add-{}", kind.key())),
                            &trf("Add {}", &[kind.label()]),
                            move |_, cx| {
                                entity.update(cx, |view, cx| view.open_form(kind, cx));
                            },
                        )
                    })
                    .collect();
                let import_ssh_entity = entity.clone();
                let import_aws_entity = entity.clone();
                children.push(
                    div()
                        .flex()
                        .flex_row()
                        .gap_2()
                        .flex_wrap()
                        .children(adders)
                        .child(button(
                            eid("import-ssh-config".to_string()),
                            tr("Import ~/.ssh/config"),
                            move |_, cx| {
                                import_ssh_entity.update(cx, |view, cx| view.import_ssh_config(cx));
                            },
                        ))
                        .child(button(
                            eid("import-aws-profiles".to_string()),
                            tr("Import ~/.aws/credentials"),
                            move |_, cx| {
                                import_aws_entity
                                    .update(cx, |view, cx| view.import_aws_profiles(cx));
                            },
                        ))
                        .into_any_element(),
                );
                if let Some(notice) = &self.connection_notice {
                    children.push(
                        div()
                            .text_xs()
                            .text_color(theme::accent())
                            .child(notice.clone())
                            .into_any_element(),
                    );
                }
                children.push(
                    div()
                        .text_xs()
                        .text_color(theme::text_faint())
                        .child(tr("Passwords and secret keys are never saved here; they are kept in the system keychain."))
                        .into_any_element(),
                );
            }
            Some(form) => children.push(self.connection_form(form, &entity)),
        }
        page(tr("Connections"), children)
    }

    fn connection_form(&self, form: &ConnectionForm, entity: &Entity<SettingsView>) -> AnyElement {
        let mut rows = vec![row(tr("Name"), None, field_box(&form.name, 260.0))];
        for (field, input) in &form.fields {
            rows.push(row(
                &format!(
                    "{}{}",
                    tr(field.label),
                    if field.required { " *" } else { "" }
                ),
                None,
                field_box(input, 260.0),
            ));
        }
        let mount_entity = entity.clone();
        rows.push(row(
            tr("Mount as a local folder"),
            Some(tr("Mount under ~/Veloce. Needs FUSE-T or macFUSE.")),
            toggle("form-mount", form.mount, move |on, cx| {
                mount_entity.update(cx, |view, cx| {
                    if let Some(form) = view.form.as_mut() {
                        form.mount = on;
                    }
                    cx.notify();
                });
            }),
        ));
        if form.mount {
            let rw_entity = entity.clone();
            rows.push(row(
                tr("Allow writing (read-write mount)"),
                Some(tr("Stage edits locally and flush atomically back to the server on close.")),
                toggle("form-mount-rw", form.mount_writable, move |on, cx| {
                    rw_entity.update(cx, |view, cx| {
                        if let Some(form) = view.form.as_mut() {
                            form.mount_writable = on;
                        }
                        cx.notify();
                    });
                }),
            ));
        }
        if let Some(error) = &form.error {
            rows.push(
                div()
                    .px_4()
                    .py_2()
                    .text_xs()
                    .text_color(theme::red())
                    .child(error.clone())
                    .into_any_element(),
            );
        }
        let save = entity.clone();
        let cancel = entity.clone();
        rows.push(
            div()
                .flex()
                .flex_row()
                .justify_end()
                .gap_2()
                .px_4()
                .py_3()
                .child(button("form-cancel", tr("Cancel"), move |_, cx| {
                    cancel.update(cx, |view, cx| {
                        view.form = None;
                        cx.notify();
                    });
                }))
                .child(primary_button("form-save", tr("Save connection"), move |_, cx| {
                    save.update(cx, |view, cx| view.save_form(cx));
                }))
                .into_any_element(),
        );
        let title = if form.editing.is_some() {
            trf("Edit {} connection", &[form.kind.label()])
        } else {
            trf("New {} connection", &[form.kind.label()])
        };
        section(&title, rows)
    }

    fn storage(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let entity = cx.entity();
        let path = veloce_store::Store::default_path();
        let path_text = path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| tr("Unavailable").to_string());
        let reveal = path.and_then(|p| p.parent().map(|dir| dir.to_path_buf()));
        let persist = self.persist.clone();
        let clear_entity = entity.clone();
        page(
            tr("Storage"),
            vec![
                section(
                    tr("Saved state"),
                    vec![
                        row(
                            tr("Database"),
                            Some(&path_text),
                            button("reveal-db", tr("Show in Finder"), move |_, _| {
                                if let Some(dir) = &reveal {
                                    let _ = open::that_detached(dir);
                                }
                            }),
                        ),
                        note(tr(
                            "Holds your settings, folder views, tabs, recent folders, connections and the thumbnail cache.",
                        )),
                    ],
                ),
                section(
                    tr("Thumbnail cache"),
                    vec![row(
                        tr("Cached thumbnails"),
                        Some(&match self.thumbnail_bytes {
                            Some(bytes) => trf("Using {}", &[&human_bytes(bytes)]),
                            None => tr("Size unknown").to_string(),
                        }),
                        button("clear-cache", tr("Clear cache"), move |_, cx| {
                            persist.clear_thumbnails(cx);
                            // The delete runs in the background; show the empty state now.
                            clear_entity.update(cx, |view, cx| {
                                view.thumbnail_bytes = Some(0);
                                cx.notify();
                            });
                        }),
                    )],
                ),
                section(
                    tr("Reset"),
                    vec![row(
                        tr("Restore default settings"),
                        Some(tr("Connections, folder views and tabs are kept.")),
                        danger_button("reset-settings", tr("Reset settings"), |_, cx| {
                            settings_apply::commit(cx, |s| *s = AppSettings::default());
                        }),
                    )],
                ),
            ],
        )
    }
}

fn appearance(s: &AppSettings) -> AnyElement {
    let accent = theme::accent();
    let eff_opacity = s.effective_window_opacity();

    // 3 visual macOS theme preview cards (System / Light / Dark)
    let theme_cards = div()
        .px(px(16.0))
        .py(px(14.0))
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.5))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::text())
                        .child(tr("Theme")),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(theme::text_faint())
                        .child(tr("Choose Light, Dark, or follow your macOS appearance.")),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .gap(px(12.0))
                .children(ThemePref::ALL.iter().enumerate().map(|(idx, &pref)| {
                    let active = s.theme == pref;
                    let preview: AnyElement = match pref {
                        ThemePref::Light => {
                            mini_theme_window(false, accent, true, true).into_any_element()
                        }
                        ThemePref::Dark => {
                            mini_theme_window(true, accent, true, true).into_any_element()
                        }
                        ThemePref::System => div()
                            .size_full()
                            .flex()
                            .child(
                                div()
                                    .flex_1()
                                    .h_full()
                                    .overflow_hidden()
                                    .child(mini_theme_window(false, accent, true, false)),
                            )
                            .child(
                                div()
                                    .w(px(1.0))
                                    .h_full()
                                    .bg(theme::with_alpha(accent, 0.45)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .h_full()
                                    .overflow_hidden()
                                    .child(mini_theme_window(true, accent, false, true)),
                            )
                            .into_any_element(),
                    };
                    div()
                        .id(("theme-card", idx))
                        .flex_1()
                        .rounded(px(12.0))
                        .p(px(5.0))
                        .bg(if active {
                            theme::accent_soft()
                        } else {
                            theme::surface_1()
                        })
                        .border_1()
                        .border_color(if active {
                            accent
                        } else {
                            theme::glass_rim()
                        })
                        .flex()
                        .flex_col()
                        .gap(px(7.0))
                        .cursor_pointer()
                        .when(!active, |d| {
                            d.hover(|s| s.border_color(theme::glass_rim_strong()))
                        })
                        .on_click(move |_, _, cx| {
                            settings_apply::commit(cx, |s| s.theme = pref);
                        })
                        .child(
                            div()
                                .w_full()
                                .h(px(76.0))
                                .rounded(px(7.5))
                                .border_1()
                                .border_color(theme::glass_rim())
                                .overflow_hidden()
                                .child(preview),
                        )
                        .child(
                            div()
                                .px(px(6.0))
                                .pb(px(3.0))
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .font_weight(if active {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::MEDIUM
                                        })
                                        .text_color(if active {
                                            accent
                                        } else {
                                            theme::text_muted()
                                        })
                                        .child(pref.label()),
                                )
                                .child(
                                    div()
                                        .size(px(15.0))
                                        .rounded_full()
                                        .border_1()
                                        .border_color(if active {
                                            accent
                                        } else {
                                            theme::hairline_strong()
                                        })
                                        .bg(if active {
                                            accent
                                        } else {
                                            transparent_black()
                                        })
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .when(active, |d| {
                                            d.child(
                                                svg()
                                                    .path(icons::CHECK)
                                                    .w(px(9.5))
                                                    .h(px(9.5))
                                                    .text_color(gpui::white()),
                                            )
                                        }),
                                ),
                        )
                })),
        )
        .into_any_element();

    let opacity_row = div()
        .px(px(16.0))
        .py(px(13.0))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.5))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme::text())
                                .child(tr("Window opacity")),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(theme::text_faint())
                                .child(tr(
                                    "Lower values reveal more desktop blur behind glass surfaces.",
                                )),
                        ),
                )
                .child(pill_badge(
                    format!("{eff_opacity}%"),
                    theme::accent_soft(),
                    theme::accent(),
                )),
        )
        .child(segmented(
            "window-opacity",
            &OPACITY_CHOICES
                .iter()
                .map(|pct| (*pct, format!("{pct}%")))
                .collect::<Vec<_>>(),
            eff_opacity,
            |value, cx| {
                settings_apply::commit(cx, |s| {
                    s.window_opacity = value;
                    s.vibrancy = value < 100;
                })
            },
        ))
        .into_any_element();

    page(
        tr("Appearance"),
        vec![
            section(
                tr("Appearance & Material"),
                vec![
                    theme_cards,
                    row(
                        tr("macOS Liquid Glass"),
                        Some(tr(
                            "Enable native macOS behind-window Gaussian blur and translucent surfaces.",
                        )),
                        toggle("vibrancy", s.vibrancy, |on, cx| {
                            settings_apply::commit(cx, |s| {
                                s.vibrancy = on;
                                if on && s.window_opacity >= 100 {
                                    s.window_opacity = DEFAULT_WINDOW_OPACITY;
                                }
                            })
                        }),
                    ),
                    opacity_row,
                ],
            ),
            section(
                tr("Look"),
                vec![row(
                    tr("Row density"),
                    Some(tr("Height of rows in the list view.")),
                    segmented(
                        "density",
                        &labels(&Density::ALL, Density::label),
                        s.density,
                        |value, cx| settings_apply::commit(cx, |s| s.density = value),
                    ),
                )],
            ),
        ],
    )
}

fn preview(s: &AppSettings) -> AnyElement {
    page(
        tr("Preview"),
        vec![section(
            tr("Thumbnails"),
            vec![
                row(
                    tr("Show thumbnails in the icon view"),
                    Some(tr(
                        "Pictures, PDFs, videos and documents show a preview instead of a type icon.",
                    )),
                    toggle("thumbnails", s.thumbnails, |on, cx| {
                        settings_apply::commit(cx, |s| s.thumbnails = on)
                    }),
                ),
                row(
                    tr("Cache size limit"),
                    Some(tr("Least recently used thumbnails are removed past this.")),
                    segmented(
                        "cache",
                        &CACHE_CHOICES_MB
                            .iter()
                            .map(|mb| {
                                (
                                    *mb,
                                    if *mb >= 1024 {
                                        format!("{} GB", mb / 1024)
                                    } else {
                                        format!("{mb} MB")
                                    },
                                )
                            })
                            .collect::<Vec<_>>(),
                        s.thumbnail_cache_mb,
                        |value, cx| settings_apply::commit(cx, |s| s.thumbnail_cache_mb = value),
                    ),
                ),
            ],
        )],
    )
}

fn search(s: &AppSettings) -> AnyElement {
    page(
        tr("Search"),
        vec![section(
            tr("Searching folders (⌘P)"),
            vec![
                row(
                    tr("Include hidden files"),
                    None,
                    toggle("search-hidden", s.search_hidden, |on, cx| {
                        settings_apply::commit(cx, |s| s.search_hidden = on)
                    }),
                ),
                row(
                    tr("Skip files ignored by .gitignore"),
                    Some(tr(
                        "Keeps build output and dependencies out of the results.",
                    )),
                    toggle("search-git", s.search_respects_gitignore, |on, cx| {
                        settings_apply::commit(cx, |s| s.search_respects_gitignore = on)
                    }),
                ),
            ],
        )],
    )
}

impl SettingsView {
    fn shortcuts_page(&mut self, s: &AppSettings, cx: &mut Context<Self>) -> AnyElement {
        let entity = cx.entity();
        let mut children: Vec<AnyElement> = Vec::new();

        children.push(section(
            tr("Keyboard style"),
            vec![row(
                tr("Navigation preset"),
                Some(tr("Vim keeps j/k/h/l single-key navigation; Finder frees letters for type-ahead jumping.")),
                segmented(
                    "keymap-preset",
                    &labels(&KeymapPreset::ALL, KeymapPreset::label),
                    s.keymap_preset,
                    |choice, cx| {
                        settings_apply::commit(cx, |s| s.keymap_preset = choice);
                    },
                ),
            )],
        ));

        let reset_all = entity.clone();
        children.push(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .text_xs()
                        .text_color(theme::text_faint())
                        .child(tr("Click + to add a key, ✕ to remove one. Esc cancels.")),
                )
                .child(button(
                    "shortcuts-reset-all",
                    tr("Reset all"),
                    move |_, cx| {
                        reset_all.update(cx, |view, cx| {
                            view.change_shortcuts(cx, |_| Overrides::new());
                        });
                    },
                ))
                .into_any_element(),
        );
        if let Some(message) = &self.shortcut_error {
            children.push(
                div()
                    .text_xs()
                    .text_color(theme::red())
                    .child(message.clone())
                    .into_any_element(),
            );
        }

        for group in keymap::groups() {
            let rows = keymap::COMMANDS
                .iter()
                .filter(|command| command.group == group)
                .map(|command| self.shortcut_row(command, s, &entity))
                .collect();
            children.push(section(tr(group), rows));
        }

        children.push(section(
            tr("Fixed"),
            keymap::RESERVED
                .iter()
                .map(|(binding, what)| row(tr(what), None, key_chip(&keymap::display(binding))))
                .collect(),
        ));
        page(tr("Shortcuts"), children)
    }

    fn shortcut_row(
        &self,
        command: &'static keymap::Command,
        s: &AppSettings,
        entity: &Entity<SettingsView>,
    ) -> AnyElement {
        let bindings = keymap::effective(command, &s.shortcuts);
        let recording = self.recording == Some(command.action);
        let mut chips: Vec<AnyElement> = Vec::new();
        for (index, binding) in bindings.iter().enumerate() {
            let remove = entity.clone();
            let target = binding.clone();
            chips.push(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .child(key_chip(&keymap::display(binding)))
                    .child(
                        div()
                            .id(eid(format!("rm-{}-{index}", command.action)))
                            .px_1()
                            .text_xs()
                            .text_color(theme::text_faint())
                            .cursor_pointer()
                            .hover(|this| this.text_color(theme::red()))
                            .on_click(move |_, _, cx| {
                                let target = target.clone();
                                remove.update(cx, |view, cx| {
                                    view.change_shortcuts(cx, |current| {
                                        keymap::remove_binding(current, command.action, &target)
                                    });
                                });
                            })
                            .child("✕"),
                    )
                    .into_any_element(),
            );
        }
        let add = entity.clone();
        chips.push(
            div()
                .id(eid(format!("add-{}", command.action)))
                .px(px(8.0))
                .h(px(22.))
                .flex()
                .items_center()
                .rounded_full()
                .border_1()
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .when(recording, |this| {
                    this.bg(theme::accent())
                        .border_color(theme::accent())
                        .text_color(gpui::white())
                })
                .when(!recording, |this| {
                    this.bg(theme::glass_capsule_bg())
                        .border_color(theme::glass_rim())
                        .text_color(theme::text_muted())
                        .hover(|this| {
                            this.bg(theme::glass_hover_pill())
                                .border_color(theme::glass_rim_strong())
                                .text_color(theme::text())
                        })
                })
                .on_click(move |_, _, cx| {
                    add.update(cx, |view, cx| {
                        view.shortcut_error = None;
                        view.recording = if view.recording == Some(command.action) {
                            None
                        } else {
                            Some(command.action)
                        };
                        cx.notify();
                    });
                })
                .child(if recording { tr("Press keys…") } else { "+" })
                .into_any_element(),
        );
        if keymap::is_customised(command.action, &s.shortcuts) {
            let reset = entity.clone();
            chips.push(
                div()
                    .id(eid(format!("reset-{}", command.action)))
                    .px_1()
                    .text_xs()
                    .text_color(theme::text_faint())
                    .cursor_pointer()
                    .hover(|this| this.text_color(theme::text()))
                    .on_click(move |_, _, cx| {
                        reset.update(cx, |view, cx| {
                            view.change_shortcuts(cx, |current| {
                                keymap::reset_action(current, command.action)
                            });
                        });
                    })
                    .child(tr("Reset"))
                    .into_any_element(),
            );
        }
        row(
            tr(command.label),
            None,
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .justify_end()
                .items_center()
                .gap_2()
                .max_w(px(300.))
                .children(chips)
                .into_any_element(),
        )
    }

    fn updates_page(&self, s: &AppSettings, cx: &mut Context<Self>) -> AnyElement {
        let is_dark = theme::is_dark();
        let green_soft = theme::with_alpha(theme::green(), if is_dark { 0.17 } else { 0.12 });
        let service = cx.try_global::<UpdateService>().map(|svc| svc.0.clone());

        let (badge, message, progress, can_recheck, checking, primary_label, primary_tone, primary_enabled) =
            if let Some(svc) = &service {
                let center = svc.read(cx);
                let checking = center.checking;
                match &center.state {
                    UpdateState::Idle => (
                        None,
                        tr("Check GitHub Releases for stable versions.").to_string(),
                        None,
                        false,
                        checking,
                        tr("Check for Updates"),
                        ButtonTone::Primary,
                        true,
                    ),
                    UpdateState::Checking => (
                        None,
                        tr("Checking for updates…").to_string(),
                        None,
                        false,
                        true,
                        tr("Checking…"),
                        ButtonTone::Secondary,
                        false,
                    ),
                    UpdateState::Current => (
                        Some((tr("Up to Date"), green_soft, theme::green())),
                        tr("You're up to date").to_string(),
                        None,
                        false,
                        checking,
                        tr("Check for Updates"),
                        ButtonTone::Secondary,
                        true,
                    ),
                    UpdateState::Failed(err) => (
                        Some((tr("Failed"), theme::red_soft(), theme::red())),
                        trf("Update check failed: {}", &[err]),
                        None,
                        false,
                        checking,
                        tr("Check for Updates"),
                        ButtonTone::Primary,
                        true,
                    ),
                    UpdateState::Available {
                        release,
                        target,
                        error,
                    } => {
                        let ver = release.version.to_string();
                        let msg = if let Some(err) = error {
                            trf("Failed to download v{}: {}", &[&ver, err])
                        } else if target.is_some() {
                            trf("v{} is available", &[&ver])
                        } else {
                            trf(
                                "v{} is available. Download the installer from the release page.",
                                &[&ver],
                            )
                        };
                        let action_label = if target.is_none() {
                            tr("Open Release Page")
                        } else if error.is_some() {
                            tr("Retry Download")
                        } else {
                            tr("Download Update")
                        };
                        (
                            Some((
                                tr("Update Available"),
                                theme::accent_soft(),
                                theme::accent(),
                            )),
                            msg,
                            None,
                            true,
                            checking,
                            action_label,
                            ButtonTone::Primary,
                            true,
                        )
                    }
                    UpdateState::Downloading { percent, cancel } => (
                        Some((tr("Updating"), theme::accent_soft(), theme::accent())),
                        trf("Downloading update · {}%", &[&percent.to_string()]),
                        Some(*percent),
                        false,
                        false,
                        tr("Cancel Download"),
                        ButtonTone::Secondary,
                        cancel.is_some(),
                    ),
                    UpdateState::Preparing => (
                        Some((tr("Updating"), theme::accent_soft(), theme::accent())),
                        tr("Verifying and preparing update…").to_string(),
                        Some(100),
                        false,
                        false,
                        tr("Updating"),
                        ButtonTone::Secondary,
                        false,
                    ),
                    UpdateState::Ready { version, .. } => (
                        Some((tr("Ready"), green_soft, theme::green())),
                        trf(
                            "v{} is ready. Click Restart & Install to finish updating.",
                            &[version],
                        ),
                        None,
                        true,
                        checking,
                        tr("Restart & Install"),
                        ButtonTone::Primary,
                        true,
                    ),
                    UpdateState::Restarting => (
                        Some((tr("Updating"), theme::accent_soft(), theme::accent())),
                        tr("Restarting…").to_string(),
                        None,
                        false,
                        false,
                        tr("Restarting…"),
                        ButtonTone::Secondary,
                        false,
                    ),
                }
            } else {
                (
                    None,
                    tr("Check GitHub Releases for stable versions.").to_string(),
                    None,
                    false,
                    false,
                    tr("Check for Updates"),
                    ButtonTone::Secondary,
                    false,
                )
            };

        let recheck_btn = can_recheck.then(|| {
            let svc = service.clone();
            let label = if checking {
                tr("Checking…")
            } else {
                tr("Check Again")
            };
            div()
                .when(checking, |d| d.opacity(0.55))
                .child(button("updates-recheck", label, move |_, cx| {
                    if !checking
                        && let Some(svc) = &svc
                    {
                        svc.update(cx, |center, cx| center.check_updates(cx));
                    }
                }))
                .into_any_element()
        });

        let primary_btn = {
            let svc = service.clone();
            div()
                .when(!primary_enabled, |d| d.opacity(0.55))
                .child(action_button(
                    "updates-primary-action",
                    primary_label.to_string(),
                    primary_tone,
                    move |_, cx| {
                        if primary_enabled
                            && let Some(svc) = &svc
                        {
                            svc.update(cx, |center, cx| center.trigger_action(cx));
                        }
                    },
                ))
                .into_any_element()
        };

        let status_card = div()
            .rounded(px(14.0))
            .bg(theme::glass_capsule_bg())
            .border_1()
            .border_color(theme::glass_rim())
            .p(px(18.0))
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(14.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text())
                                    .child("Veloce"),
                            )
                            .child(pill_badge(
                                format!("v{}", updater::CURRENT),
                                theme::surface_2(),
                                theme::text_muted(),
                            )),
                    )
                    .when_some(badge, |row, (label, bg, fg)| {
                        row.child(pill_badge(label, bg, fg))
                    }),
            )
            .child(
                div()
                    .text_size(px(12.5))
                    .line_height(px(18.0))
                    .text_color(theme::text_muted())
                    .child(message),
            )
            .when_some(progress, |card, pct| {
                let pct_f = f32::from(pct.min(100)) / 100.0;
                card.child(
                    div()
                        .h(px(6.0))
                        .w_full()
                        .rounded_full()
                        .bg(theme::surface_2())
                        .child(
                            div()
                                .h_full()
                                .w(relative(pct_f))
                                .rounded_full()
                                .bg(theme::accent()),
                        ),
                )
            })
            .child(
                div()
                    .pt(px(2.0))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.0))
                    .children(recheck_btn)
                    .child(primary_btn),
            )
            .into_any_element();

        page(
            tr("Software Updates"),
            vec![
                status_card,
                section(
                    tr("Update preferences"),
                    vec![
                        row(
                            tr("Check for updates on launch"),
                            Some(tr(
                                "Show a subtle notice in the toolbar when a new version is available.",
                            )),
                            toggle("auto-check-updates", s.auto_check_updates, |on, cx| {
                                settings_apply::commit(cx, |s| s.auto_check_updates = on)
                            }),
                        ),
                        row(
                            tr("Download source"),
                            Some(tr(
                                "Automatically prefers fast mirrors and falls back to direct GitHub.",
                            )),
                            segmented(
                                "update-mirror",
                                &labels(&UpdateMirrorPref::ALL, UpdateMirrorPref::label),
                                s.update_mirror,
                                |value, cx| settings_apply::commit(cx, |s| s.update_mirror = value),
                            ),
                        ),
                    ],
                ),
            ],
        )
    }
}

/// A key combination drawn as a native glass keycap.
fn key_chip(text: &str) -> AnyElement {
    key_badge(text.to_string()).into_any_element()
}

fn about() -> AnyElement {
    page(
        tr("About"),
        vec![section(
            "Veloce",
            vec![
                row(
                    tr("Version"),
                    None,
                    pill_badge(
                        format!("v{}", env!("CARGO_PKG_VERSION")),
                        theme::accent_soft(),
                        theme::accent(),
                    )
                    .into_any_element(),
                ),
                note(tr("A keyboard-first file manager built on Rust and GPUI.")),
                note(tr(
                    "Icons: Lucide (ISC) and Material Icon Theme (MIT). Highlighting: tree-sitter and syntect. Storage: SQLite.",
                )),
            ],
        )],
    )
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        let is_dark = theme::is_dark();
        let top_safe = if cfg!(target_os = "macos") && !window.is_fullscreen() {
            px(38.0)
        } else {
            px(10.0)
        };

        let nav_groups: [(&'static str, &[Module]); 2] = [
            (
                tr("Workspace"),
                &[
                    Module::General,
                    Module::Appearance,
                    Module::Files,
                    Module::Preview,
                    Module::Search,
                    Module::Shortcuts,
                    Module::Connections,
                ],
            ),
            (
                tr("System & Info"),
                &[Module::Updates, Module::Storage, Module::About],
            ),
        ];
        let has_update_badge = cx
            .try_global::<UpdateService>()
            .and_then(|s| s.0.read(cx).state.badge())
            .is_some();

        let sidebar_island = div()
            .size_full()
            .rounded(px(16.0))
            .bg(theme::glass_island_bg())
            .border_1()
            .border_color(theme::glass_rim())
            .shadow(theme::island_shadow())
            .overflow_hidden()
            .flex()
            .flex_col()
            .justify_between()
            // Draggable safe area clearing macOS traffic lights
            .child(
                div()
                    .h(top_safe)
                    .w_full()
                    .flex_shrink_0()
                    .on_mouse_down(MouseButton::Left, platform::drag_window),
            )
            // Brand + navigation
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .px(px(14.0))
                            .pt(px(2.0))
                            .pb(px(12.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .on_mouse_down(MouseButton::Left, platform::drag_window)
                            .child(
                                div()
                                    .text_size(px(14.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text())
                                    .child(tr("Settings")),
                            )
                            .child(key_badge("⌘,")),
                    )
                    .child(
                        div()
                            .id("settings-nav-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .px(px(10.0))
                            .pb(px(10.0))
                            .flex()
                            .flex_col()
                            .gap(px(14.0))
                            .children(nav_groups.into_iter().map(|(group_title, modules)| {
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .px(px(9.0))
                                            .pb(px(3.0))
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme::text_faint())
                                            .child(group_title.to_uppercase()),
                                    )
                                    .children(modules.iter().map(|&module| {
                                        let entity = entity.clone();
                                        let active = self.module == module;
                                        let (icon, item_accent) = module.icon_and_color();
                                        div()
                                            .id(gpui::ElementId::Name(
                                                format!("module-{}", module.label()).into(),
                                            ))
                                            .relative()
                                            .px(px(10.0))
                                            .h(px(31.0))
                                            .rounded(px(9.0))
                                            .flex()
                                            .items_center()
                                            .gap(px(9.0))
                                            .text_size(px(12.5))
                                            .cursor_pointer()
                                            .border_1()
                                            .when(active, |this| {
                                                this.bg(theme::glass_active_pill())
                                                    .border_color(theme::glass_rim())
                                                    .text_color(theme::text())
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .when(!is_dark, |d| {
                                                        d.shadow(theme::control_shadow())
                                                    })
                                            })
                                            .when(!active, |this| {
                                                this.border_color(transparent_black())
                                                    .text_color(theme::text_muted())
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .hover(|this| {
                                                        this.bg(theme::glass_hover_pill())
                                                            .text_color(theme::text())
                                                    })
                                            })
                                            .on_click(move |_, _, cx| {
                                                entity.update(cx, |view, cx| {
                                                    view.module = module;
                                                    view.form = None;
                                                    if module == Module::Storage {
                                                        view.reload_cache_size(cx);
                                                    } else if module == Module::Updates
                                                        && let Some(svc) = cx
                                                            .try_global::<UpdateService>()
                                                            .map(|s| s.0.clone())
                                                        && matches!(
                                                            svc.read(cx).state,
                                                            UpdateState::Idle
                                                        )
                                                    {
                                                        svc.update(cx, |center, cx| {
                                                            center.check_updates(cx)
                                                        });
                                                    }
                                                    cx.notify();
                                                });
                                            })
                                            .when(active, |d| {
                                                d.child(
                                                    div()
                                                        .absolute()
                                                        .left(px(2.0))
                                                        .top(px(7.5))
                                                        .bottom(px(7.5))
                                                        .w(px(2.5))
                                                        .rounded_full()
                                                        .bg(theme::accent()),
                                                )
                                            })
                                            .child(
                                                svg()
                                                    .path(icon)
                                                    .w(px(14.5))
                                                    .h(px(14.5))
                                                    .flex_shrink_0()
                                                    .text_color(if active {
                                                        item_accent
                                                    } else {
                                                        theme::text_faint()
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .child(module.label()),
                                            )
                                            .when(
                                                module == Module::Updates && has_update_badge,
                                                |item| {
                                                    item.child(
                                                        div()
                                                            .size(px(6.5))
                                                            .rounded_full()
                                                            .flex_shrink_0()
                                                            .bg(theme::accent()),
                                                    )
                                                },
                                            )
                                    }))
                            })),
                    ),
            )
            // Quiet footer
            .child(
                div()
                    .px(px(14.0))
                    .py(px(10.0))
                    .border_t_1()
                    .border_color(theme::hairline())
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::text_faint())
                            .child(format!("Veloce v{}", env!("CARGO_PKG_VERSION"))),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(theme::text_faint())
                            .child(tr("Auto-saved")),
                    ),
            );

        let sidebar = div()
            .w(px(220.0))
            .h_full()
            .flex_shrink_0()
            .p(px(8.0))
            .pr_0()
            .flex()
            .child(sidebar_island);

        let (cat_icon, cat_color) = self.module.icon_and_color();
        let body = self.render_module(cx);

        let content_pane = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            // Editorial Category Header (acts as window drag bar)
            .child(
                div()
                    .px(px(28.0))
                    .pt(px(20.0))
                    .pb(px(16.0))
                    .border_b_1()
                    .border_color(theme::hairline())
                    .flex()
                    .items_center()
                    .gap(px(14.0))
                    .on_mouse_down(MouseButton::Left, platform::drag_window)
                    .child(
                        div()
                            .size(px(36.0))
                            .rounded(px(10.0))
                            .bg(theme::with_alpha(
                                cat_color,
                                if is_dark { 0.15 } else { 0.10 },
                            ))
                            .border_1()
                            .border_color(theme::with_alpha(
                                cat_color,
                                if is_dark { 0.25 } else { 0.18 },
                            ))
                            .flex()
                            .items_center()
                            .justify_center()
                            .flex_shrink_0()
                            .child(svg().path(cat_icon).w(px(17.0)).h(px(17.0)).text_color(cat_color)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(16.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text())
                                    .child(self.module.label()),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(theme::text_muted())
                                    .child(self.module.description()),
                            ),
                    ),
            )
            // Scrollable Settings Body
            .child(
                div()
                    .id("settings-body")
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(28.0))
                    .py(px(20.0))
                    // Clicking blank space must not leave a text field focused
                    // and swallowing the next shortcut.
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.blur())
                    .child(div().max_w(px(580.0)).child(body)),
            );

        div()
            .size_full()
            .bg(theme::root_bg())
            .text_color(theme::text())
            .child(
                div()
                    .size_full()
                    .bg(theme::settings_canvas_bg())
                    .flex()
                    .flex_row()
                    .overflow_hidden()
                    .child(sidebar)
                    .child(content_pane),
            )
    }
}
