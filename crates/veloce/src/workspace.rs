//! The workspace: two panes, the inspector, the task panel, the palette and the
//! status bar, plus every keyboard action that ties them together.
//!
//! All actions arrive here and are forwarded to the focused pane. That single
//! choke point is what keeps the keymap honest: the keymap binds actions, and this
//! file is the only place that decides what each one means.

use crate::i18n::{tr, trf};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyDownEvent,
    MouseButton, MouseMoveEvent, MouseUpEvent, Render, Subscription, Window, div, prelude::*, px,
    svg,
};
mod menu_view;
mod overlays;

use veloce_store::SavedConnection;
use vfs_core::{FsWatcher, ProtocolScheme, VfsUri, WatchEvent};

use crate::{
    actions::*,
    clipboard::FileClipboard,
    connections::{self, Kind},
    context_menu::{
        ActionItem, AppEntry, MENU_PADDING, MENU_WIDTH, MenuAction, MenuContext, MenuItem,
        MenuTarget, MoreState, OpenWith, build_menu, clamp_origin, favorite_menu, menu_height,
        more_menu, open_with_menu, sort_menu,
    },
    icons,
    info::info_rows,
    listing::{
        Favorite, Place, expand_home, favorite_places, favorite_rows, is_favorite, location_places,
        place_is_current, toggle_favorite,
    },
    open_with::{self, AppInfo},
    palette::{Palette, PaletteChoice, PaletteEvent, PaletteMode},
    pane::{Pane, PaneEvent, PaneSide, Services, is_app},
    persist::{Persist, Startup as SavedStartup},
    platform,
    prefs::LayoutPrefs,
    preview::{PreviewEvent, PreviewView},
    mounts::{self, Mounts},
    remote::{self, ConnectionsRevision},
    settings::{AppSettings, Startup},
    settings_apply,
    tasks_panel::TaskPanel,
    text_input::{TextInput, TextInputEvent},
    theme,
    ui_kit::{
        self, ButtonTone, action_button, capsule_divider, glass_capsule, input_frame, key_badge,
        pill_badge, pill_dropdown_button, pill_icon_button,
    },
    updates::UpdateService,
    view::{
        Divider, HANDLE_WIDTH, ViewMode, inspector_from_pointer, pane_widths, panes_area,
        ratio_from_pointer, sidebar_from_pointer,
    },
};

/// Files created by the inline "new folder / rename" prompt.
pub(crate) enum InlinePrompt {
    NewFolder,
    NewFile,
    Rename,
}

/// An open right-click menu. The origin is the raw cursor position; it is
/// clamped to the window at render time, when the window size is known.
pub(crate) struct OpenMenu {
    /// Distinguishes this menu from a later one when async results arrive.
    id: u64,
    origin: (f32, f32),
    items: Vec<MenuItem>,
    /// Index of the top-level submenu row whose flyout is showing.
    open_sub: Option<usize>,
    /// The row under the cursor, as (in flyout, index). Tracked here because
    /// text colour baked in at layout can't follow a style-level `:hover`.
    hovered: Option<(bool, usize)>,
    target: MenuTarget,
    ctx: MenuContext,
    /// Applications behind the Open With rows, in menu order.
    apps: Vec<AppInfo>,
    /// The menu is just the Open With list (the inspector's Open button).
    open_with_only: bool,
}

/// Ask LaunchServices (and the icon cache) about `path`. `None` when the file is
/// gone or the lookup failed, so callers can keep what they had.
fn query_apps(
    path: &std::path::Path,
    home: &std::path::Path,
) -> Option<(Vec<AppInfo>, Vec<Option<PathBuf>>)> {
    // A placeholder for a remote file does not exist yet; make it. Only those live
    // under the scratch folder, so a real file that vanished still yields `None`.
    if !path.exists() && path.starts_with(std::env::temp_dir().join("veloce-open-with")) {
        open_with::ensure_placeholder(path).ok()?;
    }
    if !path.exists() {
        return None;
    }
    let apps = open_with::list_apps(path, home).ok()?;
    let cache = home.join("Library/Caches/veloce/app-icons");
    let icons = open_with::app_icons(&apps, &cache, open_with::MENU_ICON_PIXELS);
    Some((apps, icons))
}

/// One file type's cached Open With answer.
#[derive(Clone)]
struct AppsEntry {
    at: Instant,
    /// A real file of this type, to re-ask LaunchServices with.
    sample: PathBuf,
    apps: Vec<AppInfo>,
    icons: Vec<Option<PathBuf>>,
}

/// How often the known file types are re-queried in the background.
const APPS_REFRESH_EVERY: Duration = Duration::from_secs(300);

/// The Get Info window's subject plus its slowly computed folder size.
pub(crate) struct InfoState {
    entry: vfs_core::FileEntry,
    folder_bytes: Option<u64>,
}

/// The application root view.
pub struct Workspace {
    pub left: Entity<Pane>,
    pub right: Entity<Pane>,
    pub focused: PaneSide,
    pub preview: Entity<PreviewView>,
    pub tasks: Entity<TaskPanel>,
    pub palette: Entity<Palette>,
    pub tasks_open: bool,
    /// Second pane visible. Off by default, like Finder; ⌘\ turns it on.
    pub split: bool,
    persist: Persist,
    /// Recently visited folders, newest first.
    /// Files and folders the user starred; shown after the built-in favorites.
    favorites: Vec<Favorite>,
    /// The starred item whose menu is (or was last) open.
    favorite_target: Option<(PathBuf, bool)>,
    /// User-resizable layout: sidebar and inspector widths, and the left pane's
    /// share when split.
    sidebar_width: f32,
    inspector_width: f32,
    split_ratio: f32,
    /// The divider being dragged, if any.
    drag: Option<Divider>,
    /// Prevents starting multiple native macOS drag sessions for one gesture.
    native_drag_handed_off: bool,
    /// URIs copied with Copy / "Copy Item", pasted by Paste Item.
    clipboard: FileClipboard,
    /// OS pasteboard change count captured on the last in-app copy/cut, so an
    /// external copy (Finder, screenshot) takes precedence over the in-app clipboard.
    pasteboard_change_count: isize,
    menu: Option<OpenMenu>,
    menu_counter: u64,
    /// Open With applications of the menu that was just closed by a click.
    menu_apps: Vec<AppInfo>,
    /// Applications that can open each file type, so the menu does not wait on
    /// LaunchServices every time. Keyed by `open_with::app_cache_key`.
    open_with_cache: HashMap<String, AppsEntry>,
    home: PathBuf,
    info: Option<InfoState>,
    /// Finder-style shortcuts down the left edge.
    places: Vec<Place>,
    /// Inline name prompt shown over the list (new folder / rename).
    pub(crate) prompt: Option<(InlinePrompt, Entity<TextInput>)>,
    focus_handle: FocusHandle,
    watcher: Option<Arc<Mutex<FsWatcher>>>,
    watched_dir: Option<PathBuf>,
    subscriptions: Vec<Subscription>,
    /// Saved remote connections, for the sidebar.
    connections: Vec<SavedConnection>,
    /// Zero-config SSH hosts auto-discovered from `~/.ssh/config`.
    ssh_hosts: Vec<vfs_core::ssh_config::SshHostEntry>,
    /// FUSE mounts of the connections that asked for one.
    mounts: Arc<Mutex<Mounts>>,
    services: Services,
    /// Last error or toast surfaced to the user (transient banner).
    banner: Option<(String, std::time::Instant)>,
    /// Whether the active toast banner should offer a quick Undo ⌘Z button.
    banner_undoable: bool,
    /// Bounded stack of reversible filesystem operations (`⌘Z`).
    undo: crate::undo::UndoStack,
    /// Pending local file conflicts when `OnConflict::Ask` is enabled.
    pub(crate) conflicts: crate::conflict::ConflictQueue,
    /// Open Multi-Rename dialog (`⇧F2` / `⌥⌘R`).
    pub(crate) multi_rename: Option<overlays::MultiRenameModal>,
    /// Open Dual-Pane Compare & Sync dialog (`⌘⇧D`).
    pub(crate) compare_sync: Option<overlays::CompareSyncModal>,
    /// Finder-style type-ahead quick-jump buffer.
    typeahead: crate::typeahead::TypeAhead,
    /// Mounted external volumes discovered under `/Volumes`.
    volumes: Vec<crate::volumes::VolumeInfo>,
}

impl EventEmitter<()> for Workspace {}

impl Focusable for Workspace {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Workspace {
    pub fn new(persist: Persist, startup: SavedStartup, cx: &mut Context<Self>) -> Self {
        let services = Services::new(persist.clone());

        let home_dir = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        let home = home_dir.clone();
        // A folder on the command line wins over the saved session for the left
        // pane; otherwise the last session comes back.
        let cli_start = std::env::args()
            .nth(1)
            .map(|arg| expand_home(&arg))
            .filter(|path| path.is_dir());
        let start = cli_start.clone().unwrap_or_else(|| home.clone());
        let settings = startup.settings.clone();
        let [(left_saved, left_active), (right_saved, right_active)] = startup.tabs;
        let restore = |saved: Vec<String>, active: usize| {
            (saved.iter().map(VfsUri::local).collect::<Vec<_>>(), active)
        };
        let restore_session = settings.startup == Startup::RestoreSession;
        let (left_tabs, left_active) = if cli_start.is_some() || !restore_session {
            (Vec::new(), 0)
        } else {
            restore(left_saved, left_active)
        };
        let (right_tabs, right_active) = if restore_session {
            restore(right_saved, right_active)
        } else {
            (Vec::new(), 0)
        };
        let layout = startup.layout;

        let left = cx.new(|cx| {
            let mut pane = Pane::new(PaneSide::Left, VfsUri::local(&start), services.clone(), cx);
            pane.restore_tabs(left_tabs, left_active);
            pane.preview_open = layout.preview_open;
            pane.listing.show_hidden = settings.show_hidden;
            pane
        });
        let right = cx.new(|cx| {
            let mut pane = Pane::new(PaneSide::Right, VfsUri::local(&start), services.clone(), cx);
            pane.restore_tabs(right_tabs, right_active);
            pane.preview_open = layout.preview_open;
            pane.listing.show_hidden = settings.show_hidden;
            pane
        });

        let preview_store = services.persist.store();
        let preview = cx.new(|cx| PreviewView::new(preview_store, services.registry.clone(), cx));
        let tasks = cx.new(|cx| TaskPanel::new(services.tasks.clone(), cx));
        if layout.tasks_open {
            tasks.update(cx, |panel, cx| panel.toggle(cx));
        }
        let palette = cx.new(Palette::new);

        let mut workspace = Self {
            left: left.clone(),
            right: right.clone(),
            focused: PaneSide::Left,
            preview,
            tasks,
            palette: palette.clone(),
            tasks_open: layout.tasks_open,
            split: layout.split,
            sidebar_width: layout.sidebar_width,
            inspector_width: layout.inspector_width,
            split_ratio: layout.split_ratio,
            persist,
            favorites: startup.favorites.clone(),
            favorite_target: None,
            drag: None,
            native_drag_handed_off: false,
            clipboard: FileClipboard::default(),
            pasteboard_change_count: crate::pasteboard::change_count(),
            menu: None,
            menu_counter: 0,
            menu_apps: Vec::new(),
            open_with_cache: HashMap::new(),
            home: home_dir.clone(),
            info: None,
            places: favorite_places(&home_dir),
            prompt: None,
            focus_handle: cx.focus_handle(),
            watcher: None,
            watched_dir: None,
            subscriptions: Vec::new(),
            banner: None,
            banner_undoable: false,
            undo: crate::undo::UndoStack::default(),
            conflicts: crate::conflict::ConflictQueue::default(),
            multi_rename: None,
            compare_sync: None,
            typeahead: crate::typeahead::TypeAhead::default(),
            volumes: Vec::new(),
            connections: Vec::new(),
            ssh_hosts: Vec::new(),
            mounts: Arc::new(Mutex::new(Mounts::default())),
            services,
        };

        workspace.subscriptions = workspace.wire(cx);
        workspace.reload_connections(cx);
        workspace.refresh_ssh_hosts(cx);
        workspace.refresh_volumes(cx);
        workspace.spawn_apps_refresher(cx);
        workspace
    }

    /// Keep the Open With cache warm so the menu never has to wait: every few
    /// minutes, re-ask LaunchServices about each file type seen so far, one at a
    /// time so it never spikes the machine.
    fn spawn_apps_refresher(&self, cx: &mut Context<Self>) {
        let home = self.home.clone();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(APPS_REFRESH_EVERY).await;
                let Ok(samples) = this.update(cx, |workspace, _| {
                    workspace
                        .open_with_cache
                        .iter()
                        .map(|(key, entry)| (key.clone(), entry.sample.clone()))
                        .collect::<Vec<_>>()
                }) else {
                    return;
                };
                for (key, sample) in samples {
                    let home = home.clone();
                    let fresh = cx
                        .background_executor()
                        .spawn(async move { query_apps(&sample, &home).map(|r| (sample, r)) })
                        .await;
                    // The sample may be gone or the query may fail: keep the old answer.
                    let Some((sample, (apps, icons))) = fresh else {
                        continue;
                    };
                    let stored = this.update(cx, |workspace, _| {
                        workspace.open_with_cache.insert(
                            key,
                            AppsEntry {
                                at: Instant::now(),
                                sample,
                                apps,
                                icons,
                            },
                        );
                    });
                    if stored.is_err() {
                        return;
                    }
                }
            }
        })
        .detach();
    }

    /// Load both panes and start watching the focused one.
    pub fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Unmount on the way out, so quitting never leaves a dead folder behind.
        self.subscriptions.push(cx.on_app_quit(|workspace, _| {
            let all = workspace
                .mounts
                .lock()
                .map(|mut mounts| mounts.take_all())
                .unwrap_or_default();
            async move { drop(all) }
        }));
        // Palette → workspace: run the chosen row. Subscribed with the window,
        // since some commands (a confirmation prompt) need to take focus.
        let palette = self.palette.clone();
        self.subscriptions.push(cx.subscribe_in(
            &palette,
            window,
            |workspace, _, event: &PaletteEvent, window, cx| {
                let PaletteEvent::Chosen(choice) = event;
                workspace.run_palette_choice(choice.clone(), window, cx);
            },
        ));
        // Follow the OS light/dark setting, now and whenever it flips.
        theme::set_appearance(window.appearance());
        self.subscriptions
            .push(window.observe_window_appearance(|window, _cx| {
                if theme::set_appearance(window.appearance()) {
                    window.refresh();
                }
            }));
        self.left.update(cx, |pane, cx| pane.reload(cx));
        self.right.update(cx, |pane, cx| pane.reload(cx));
        self.sync_preview(cx);
        self.retarget_watcher(cx);
        // Silent background update check after launch so it never competes with initial disk I/O.
        if cx.global::<AppSettings>().auto_check_updates
            && let Some(update_center) = cx.try_global::<UpdateService>().map(|s| s.0.clone())
        {
            cx.spawn(async move |_, cx| {
                cx.background_executor()
                    .timer(Duration::from_secs(2))
                    .await;
                let _ = update_center.update(cx, |center, cx| center.check_updates(cx));
            })
            .detach();
        }
        let handle = self.focus_handle.clone();
        window.focus(&handle);
        self.focus_pane(PaneSide::Left, window, cx);
    }

    fn wire(&mut self, cx: &mut Context<Self>) -> Vec<Subscription> {
        let mut subscriptions = Vec::new();

        // Pane → workspace: status, preview, watcher.
        for pane in [self.left.clone(), self.right.clone()] {
            subscriptions.push(
                cx.subscribe(&pane, |workspace, pane, event: &PaneEvent, cx| {
                    match event {
                        PaneEvent::ListingChanged => {
                            workspace.sync_preview(cx);
                            workspace.retarget_watcher(cx);
                        }
                        PaneEvent::OpenExternally(uri) => match uri.as_local_path() {
                            Some(path) => {
                                let _ = open::that_detached(path);
                            }
                            None => workspace.open_remote_file(uri.clone(), cx),
                        },
                        PaneEvent::OpenTerminal(dir) => {
                            let _ = open::that_detached(dir);
                        }
                        PaneEvent::ContextMenu { position, on_entry } => {
                            workspace.open_context_menu(&pane, *position, *on_entry, cx);
                        }
                        PaneEvent::TabsChanged => workspace.save_tabs(cx),
                        PaneEvent::SelectionChanged => {
                            // Clicking in the other pane makes it the active one,
                            // so the preview follows what the user just selected.
                            let side = pane.read(cx).side;
                            if workspace.split && workspace.focused != side {
                                workspace.focused = side;
                                workspace.retarget_watcher(cx);
                            }
                            workspace.sync_preview(cx);
                        }
                        PaneEvent::Notice(message) => {
                            workspace.banner = Some((message.clone(), std::time::Instant::now()));
                        }
                        PaneEvent::DropOps(ops) => {
                            workspace.dispatch_paste_ops(ops.clone(), cx);
                        }
                    }
                    cx.notify();
                }),
            );
        }

        // Settings → workspace: react when the Settings window changes something.
        subscriptions.push(cx.observe_global::<AppSettings>(|workspace, cx| {
            workspace.on_settings_changed(cx);
        }));
        subscriptions.push(cx.observe_global::<ConnectionsRevision>(|workspace, cx| {
            if let Some(id) = cx.global::<ConnectionsRevision>().edited {
                let id_str = id.to_string();
                workspace.services.remote_cache.invalidate_connection(&id_str);
                if let Ok(mut registry) = workspace.services.registry.write() {
                    // Reconnect with the new settings the next time it is opened.
                    registry.retain_connections(|_, key| key != id_str);
                }
                // A mount made with the old settings is replaced by the sync below.
                let old = workspace.mounts.lock().ok().and_then(|mut mounts| mounts.take(id));
                if let Some(old) = old {
                    cx.background_executor().spawn(async move { drop(old) }).detach();
                }
            }
            workspace.reload_connections(cx);
        }));

        // Inspector → workspace: its Open button and application list.
        subscriptions.push(cx.subscribe(
            &self.preview,
            |workspace, _, event: &PreviewEvent, cx| match event {
                PreviewEvent::Open => {
                    let pane = workspace.focused_pane();
                    pane.update(cx, |pane, cx| pane.open_selection(cx));
                }
                PreviewEvent::OpenWith(at) => workspace.open_apps_menu(*at, cx),
                PreviewEvent::NativeQuickLook => workspace.open_native_quick_look(cx),
            },
        ));

        // Update service → workspace: refresh toolbar badge and surface notices.
        if let Some(update_center) = cx.try_global::<UpdateService>().map(|s| s.0.clone()) {
            subscriptions.push(cx.observe(&update_center, |workspace, center, cx| {
                if let Some(notice) = center.update(cx, |c, _| c.notice.take()) {
                    workspace.banner = Some((notice, std::time::Instant::now()));
                }
                cx.notify();
            }));
        }

        subscriptions
    }

    /// Settings changed (in any window): bring the panes in line.
    fn on_settings_changed(&mut self, cx: &mut Context<Self>) {
        let show_hidden = cx.global::<AppSettings>().show_hidden;
        for pane in [self.left.clone(), self.right.clone()] {
            pane.update(cx, |pane, cx| pane.set_show_hidden(show_hidden, cx));
        }
        cx.notify();
    }

    // ---- remote connections --------------------------------------------------

    /// Re-read the saved connections and unmount any that no longer exist.
    fn reload_connections(&mut self, cx: &mut Context<Self>) {
        let Some(store) = self.persist.store() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let list = cx
                .background_executor()
                .spawn(async move { store.list_connections().unwrap_or_default() })
                .await;
            this.update(cx, |workspace, cx| {
                if let Ok(mut registry) = workspace.services.registry.write() {
                    registry.retain_connections(|scheme, id| {
                        // Never evict zero-config `~/.ssh/config` sessions when saved
                        // connections are added or edited.
                        id.starts_with("sshcfg-")
                            || list.iter().any(|connection| {
                                remote::uri_id(connection) == id
                                    && Kind::from_key(&connection.kind)
                                        .is_some_and(|kind| kind.scheme() == scheme)
                            })
                    });
                }
                workspace.connections = list;
                workspace.sync_mounts(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Make the FUSE mounts match the saved connections: mount the ones that ask for it
    /// and are not mounted, unmount the ones that no longer do. Everything slow runs off
    /// the UI thread.
    fn sync_mounts(&mut self, cx: &mut Context<Self>) {
        let (plan, removed) = {
            let Ok(mut mounts) = self.mounts.lock() else {
                return;
            };
            let plan = mounts.plan(&self.connections);
            let removed: Vec<_> = plan.unmount.iter().filter_map(|id| mounts.take(*id)).collect();
            (plan, removed)
        };
        if !removed.is_empty() {
            cx.background_executor().spawn(async move { drop(removed) }).detach();
        }
        for id in plan.mount {
            let Some(connection) = self.connections.iter().find(|c| c.id == id).cloned() else {
                continue;
            };
            let Some(folder) = self
                .mounts
                .lock()
                .ok()
                .map(|mut mounts| mounts.begin(id, &connection.name))
            else {
                continue;
            };
            let point = mounts::mount_root(&self.home).join(folder);
            let mounts = self.mounts.clone();
            cx.spawn(async move |this, cx| {
                let name = connection.name.clone();
                let job_point = point.clone();
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let opened = remote::mount(&connection)?;
                        let root = remote::root_uri(&connection)
                            .ok_or_else(|| tr("Unknown connection type").to_string())?;
                        let provider: Arc<dyn vfs_core::VfsProvider> = opened.provider;
                        let writable = connections::wants_writable_mount(&connection.config);
                        veloce_mount::mount_with_mode(
                            provider,
                            root,
                            &job_point,
                            &connection.name,
                            writable,
                        )
                    })
                    .await;
                this.update(cx, |workspace, cx| {
                    let banner = match result {
                        Ok(mounted) => {
                            if let Ok(mut mounts) = mounts.lock() {
                                mounts.finish(id, Some(mounted));
                            }
                            trf("Mounted {} at {}", &[&name, &point.display().to_string()])
                        }
                        Err(message) => {
                            if let Ok(mut mounts) = mounts.lock() {
                                mounts.finish(id, None);
                            }
                            trf("Cannot mount {}: {}", &[&name, &message])
                        }
                    };
                    workspace.banner = Some((banner, std::time::Instant::now()));
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
    }

    /// Drop in-app URIs onto a sidebar folder target.
    fn drop_into_uri(
        &mut self,
        uris: &[VfsUri],
        target_dir: VfsUri,
        alt_held: bool,
        cx: &mut Context<Self>,
    ) {
        let ops = crate::drag::plan_drop(uris, &target_dir, alt_held);
        self.dispatch_paste_ops(ops, cx);
    }

    /// Drop external OS paths (Finder / desktop / browser) onto a target directory.
    fn drop_external_into_uri(
        &mut self,
        paths: &[PathBuf],
        target_dir: VfsUri,
        cx: &mut Context<Self>,
    ) {
        let uris: Vec<VfsUri> = paths.iter().map(VfsUri::local).collect();
        let ops = crate::drag::plan_drop(&uris, &target_dir, true);
        self.dispatch_paste_ops(ops, cx);
    }

    /// Drop in-app URIs onto a sidebar remote connection (mounts first if needed).
    fn drop_into_connection(
        &mut self,
        id: i64,
        uris: &[VfsUri],
        alt_held: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(connection) = self.connections.iter().find(|c| c.id == id).cloned() else {
            return;
        };
        let Some(root) = remote::root_uri(&connection) else {
            return;
        };
        let mounted = self.services.registry.read().is_ok_and(|registry| {
            registry.has_connection(root.scheme, &remote::uri_id(&connection))
        });
        if mounted {
            self.drop_into_uri(uris, root, alt_held, cx);
            return;
        }
        let uris = uris.to_vec();
        let registry = self.services.registry.clone();
        self.banner = Some((
            trf("Connecting to {}…", &[&connection.name]),
            std::time::Instant::now(),
        ));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let mounted = cx
                .background_executor()
                .spawn(async move { remote::mount(&connection) })
                .await;
            this.update(cx, |workspace, cx| match mounted {
                Ok(mounted) => {
                    if let Ok(mut registry) = registry.write() {
                        registry.register_connection(mounted.id, mounted.provider);
                    }
                    workspace.banner = None;
                    workspace.drop_into_uri(&uris, root, alt_held, cx);
                }
                Err(error) => {
                    workspace.banner = Some((error.to_string(), std::time::Instant::now()));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Drop external OS files onto a sidebar remote connection.
    fn drop_external_into_connection(
        &mut self,
        id: i64,
        paths: &[PathBuf],
        cx: &mut Context<Self>,
    ) {
        let uris: Vec<VfsUri> = paths.iter().map(VfsUri::local).collect();
        self.drop_into_connection(id, &uris, true, cx);
    }

    /// Discover concrete hosts from `~/.ssh/config` off the UI thread so users
    /// can browse their existing servers with zero configuration.
    fn refresh_ssh_hosts(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let hosts = cx
                .background_executor()
                .spawn(async move { vfs_core::ssh_config::discover_default_ssh_hosts() })
                .await;
            this.update(cx, |workspace, cx| {
                workspace.ssh_hosts = hosts;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Connect directly to a zero-config `~/.ssh/config` host in the focused pane.
    fn open_ssh_host(
        &mut self,
        entry: vfs_core::ssh_config::SshHostEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let root = remote::ssh_config_root_uri(&entry.alias);
        let uri_id = remote::ssh_config_uri_id(&entry.alias);
        let side = self.focused;
        let mounted = self
            .services
            .registry
            .read()
            .is_ok_and(|registry| registry.has_connection(root.scheme, &uri_id));
        if mounted {
            self.pane(side)
                .update(cx, |pane, cx| pane.navigate_to(root, cx));
            self.focus_pane(side, window, cx);
            return;
        }
        let alias = entry.alias.clone();
        self.show_toast(trf("Connecting to {}…", &[&alias]), false, cx);
        let registry = self.services.registry.clone();
        cx.spawn_in(window, async move |this, cx| {
            let mounted = cx
                .background_executor()
                .spawn(async move { remote::mount_ssh_host(&entry) })
                .await;
            this.update_in(cx, |workspace, window, cx| match mounted {
                Ok(mounted) => {
                    if let Ok(mut registry) = registry.write() {
                        registry.register_connection(mounted.id, mounted.provider);
                    }
                    workspace.banner = None;
                    workspace
                        .pane(side)
                        .update(cx, |pane, cx| pane.navigate_to(root, cx));
                    workspace.focus_pane(side, window, cx);
                    cx.notify();
                }
                Err(message) => {
                    workspace.show_toast(
                        trf("Cannot connect to {}: {}", &[&alias, &message]),
                        false,
                        cx,
                    );
                }
            })
            .ok();
        })
        .detach();
    }

    /// Browse a saved connection in the focused pane, connecting first if needed.
    fn open_connection(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(connection) = self.connections.iter().find(|c| c.id == id).cloned() else {
            return;
        };
        let Some(root) = remote::root_uri(&connection) else {
            return;
        };
        let side = self.focused;
        let mounted = self.services.registry.read().is_ok_and(|registry| {
            registry.has_connection(root.scheme, &remote::uri_id(&connection))
        });
        if mounted {
            self.pane(side)
                .update(cx, |pane, cx| pane.navigate_to(root, cx));
            self.focus_pane(side, window, cx);
            return;
        }
        self.banner = Some((
            trf("Connecting to {}…", &[&connection.name]),
            std::time::Instant::now(),
        ));
        cx.notify();
        let registry = self.services.registry.clone();
        cx.spawn_in(window, async move |this, cx| {
            let name = connection.name.clone();
            let mounted = cx
                .background_executor()
                .spawn(async move { remote::mount(&connection) })
                .await;
            this.update_in(cx, |workspace, window, cx| match mounted {
                Ok(mounted) => {
                    if let Ok(mut registry) = registry.write() {
                        registry.register_connection(mounted.id, mounted.provider);
                    }
                    workspace.banner = None;
                    workspace
                        .pane(side)
                        .update(cx, |pane, cx| pane.navigate_to(root, cx));
                    workspace.focus_pane(side, window, cx);
                    cx.notify();
                }
                Err(message) => {
                    workspace.banner = Some((
                        trf("Cannot connect to {}: {}", &[&name, &message]),
                        std::time::Instant::now(),
                    ));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Download a remote file to a scratch folder and open it with its default app.
    fn open_remote_file(&mut self, uri: VfsUri, cx: &mut Context<Self>) {
        self.with_local_copies(vec![uri], cx, |_, files, _| {
            for file in files {
                let _ = open::that_detached(&file);
            }
        });
    }

    /// Run `then` with a local path for every uri, in order. Local ones are used as
    /// they are; remote ones are first downloaded to a scratch folder as ordinary
    /// transfer tasks (so progress shows in the task panel). If any download fails
    /// nothing runs and the reason is shown.
    fn with_local_copies(
        &mut self,
        uris: Vec<VfsUri>,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Vec<PathBuf>, &mut Context<Self>) + 'static,
    ) {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let tasks = self.services.tasks.clone();
        let mut files = Vec::new();
        let mut pending = Vec::new();
        for (index, uri) in uris.into_iter().enumerate() {
            match uri.as_local_path() {
                Some(path) => files.push(path),
                None => {
                    // One folder per file, so equal names from different places
                    // cannot overwrite each other.
                    let local = std::env::temp_dir()
                        .join("veloce-remote")
                        .join(format!("{stamp}-{index}"))
                        .join(uri.file_name());
                    let id = tasks.transfer(
                        uri,
                        VfsUri::local(&local),
                        self.services.registry.clone(),
                        vfs_core::ops::ConflictPolicy::Overwrite,
                        false,
                    );
                    pending.push(id);
                    files.push(local);
                }
            }
        }
        cx.spawn(async move |this, cx| {
            let mut failure = None;
            while !pending.is_empty() {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(100))
                    .await;
                let snapshots = tasks.snapshots();
                pending.retain(|id| {
                    let finished = snapshots
                        .iter()
                        .find(|task| task.id == *id)
                        .filter(|task| task.is_terminal());
                    match finished {
                        Some(task) => {
                            match &task.state {
                                vfs_core::TaskState::Done => {}
                                vfs_core::TaskState::Failed(message) => {
                                    failure.get_or_insert(message.clone());
                                }
                                _ => {
                                    failure.get_or_insert_with(String::new);
                                }
                            }
                            false
                        }
                        None => true,
                    }
                });
            }
            this.update(cx, |workspace, cx| {
                match failure {
                    None => then(workspace, files, cx),
                    // Cancelled by the user: nothing to report.
                    Some(message) if message.is_empty() => {}
                    Some(message) => {
                        workspace.banner = Some((message, std::time::Instant::now()));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // ---- persistence -------------------------------------------------------

    /// Right-click on a starred item in the sidebar.
    fn open_favorite_menu(
        &mut self,
        path: PathBuf,
        is_dir: bool,
        removable: bool,
        position: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.favorite_target = Some((path, is_dir));
        self.menu_counter += 1;
        self.menu = Some(OpenMenu {
            id: self.menu_counter,
            origin: (f32::from(position.x), f32::from(position.y)),
            items: favorite_menu(is_dir, removable),
            open_sub: None,
            hovered: None,
            target: MenuTarget::Background,
            ctx: MenuContext::default(),
            apps: Vec::new(),
            open_with_only: false,
        });
        cx.notify();
    }

    /// Run a sidebar-favorite menu row on the item it was opened for.
    fn run_favorite_action(&mut self, action: MenuAction, cx: &mut Context<Self>) {
        let Some((path, is_dir)) = self.favorite_target.clone() else {
            return;
        };
        let pane = self.focused_pane();
        match action {
            MenuAction::FavOpen if is_dir => {
                pane.update(cx, |pane, cx| pane.navigate_to(VfsUri::local(&path), cx));
            }
            MenuAction::FavOpen => {
                let _ = open::that_detached(&path);
            }
            MenuAction::FavOpenInNewTab => {
                pane.update(cx, |pane, cx| {
                    pane.open_in_new_tab(VfsUri::local(&path), cx)
                });
            }
            MenuAction::FavReveal => pane.update(cx, |pane, cx| pane.reveal_file(&path, cx)),
            MenuAction::FavCopyPath => Self::copy_text_to_clipboard(&[path], cx),
            MenuAction::FavOpenInTerminal => {
                let app = cx.global::<AppSettings>().terminal_app.clone();
                Self::open_terminal_at(&path, &app);
            }
            MenuAction::FavRemove => {
                self.favorites.retain(|favorite| favorite.path != path);
                self.persist.save_favorites(cx, &self.favorites);
                self.favorite_target = None;
            }
            _ => {}
        }
        cx.notify();
    }

    /// Star or unstar the single selected local item.
    fn toggle_favorite_of_cursor(&mut self, cx: &mut Context<Self>) {
        let entries = self.focused_pane().read(cx).selection_or_cursor();
        let [entry] = entries.as_slice() else {
            return;
        };
        let Some(path) = entry.uri.as_local_path() else {
            return;
        };
        toggle_favorite(
            &mut self.favorites,
            Favorite {
                path,
                is_dir: entry.is_dir(),
            },
        );
        self.persist.save_favorites(cx, &self.favorites);
        cx.notify();
    }

    fn layout_prefs(&self, cx: &App) -> LayoutPrefs {
        LayoutPrefs {
            sidebar_width: self.sidebar_width,
            inspector_width: self.inspector_width,
            split_ratio: self.split_ratio,
            split: self.split,
            preview_open: self.focused_pane().read(cx).preview_open,
            tasks_open: self.tasks_open,
        }
    }

    fn save_layout(&self, cx: &App) {
        self.persist.save_layout(cx, &self.layout_prefs(cx));
    }

    fn save_tabs(&self, cx: &App) {
        for (index, pane) in [&self.left, &self.right].into_iter().enumerate() {
            let (paths, active) = pane.read(cx).tab_paths();
            self.persist.save_tabs(cx, index as u8, &paths, active);
        }
    }

    // ---- context menu & file-menu commands ----------------------------------

    fn open_context_menu(
        &mut self,
        pane: &Entity<Pane>,
        position: gpui::Point<gpui::Pixels>,
        on_entry: bool,
        cx: &mut Context<Self>,
    ) {
        let (side, selection) = {
            let pane = pane.read(cx);
            (pane.side, pane.selection_or_cursor())
        };
        // Right-clicking the other pane acts there, as in any two-pane manager.
        self.focused = if self.split { side } else { PaneSide::Left };
        let target = match (on_entry, selection.first()) {
            (true, Some(first)) => MenuTarget::Items {
                count: selection.len(),
                is_dir: selection.len() == 1 && first.is_dir() && !is_app(first),
                app_bundle: selection.len() == 1 && is_app(first),
                files_only: selection.iter().all(|entry| !entry.is_dir()),
                archive_stem: (selection.len() == 1 && !first.is_dir())
                    .then(|| vfs_core::archive::ArchiveKind::detect(&first.name))
                    .flatten()
                    .map(|_| vfs_core::archive::archive_stem(&first.name)),
            },
            _ => MenuTarget::Background,
        };
        let (view, show_hidden, sort) = {
            let pane = self.focused_pane().read(cx);
            (pane.view, pane.listing.show_hidden, pane.sort)
        };
        let current_scheme = self.focused_pane().read(cx).current_uri().scheme;
        let remote = !current_scheme.is_local();
        let ssh_or_local =
            current_scheme.is_local() || current_scheme == ProtocolScheme::Sftp;
        let ctx = MenuContext {
            remote,
            ssh_or_local,
            can_paste: !self.clipboard.is_empty() || crate::pasteboard::has_pasteable_content(),
            view,
            show_hidden,
            sort,
            open_with: OpenWith::Loading,
            favorite: match selection.as_slice() {
                [entry] => entry
                    .uri
                    .as_local_path()
                    .map(|path| is_favorite(&self.favorites, &path)),
                _ => None,
            },
        };
        self.menu_counter += 1;
        let id = self.menu_counter;
        let wants_apps = matches!(
            &target,
            MenuTarget::Items {
                files_only: true,
                ..
            }
        );
        self.menu = Some(OpenMenu {
            id,
            origin: (f32::from(position.x), f32::from(position.y)),
            items: build_menu(&target, &ctx),
            open_sub: None,
            hovered: None,
            target,
            ctx,
            apps: Vec::new(),
            open_with_only: false,
        });
        cx.notify();
        if wants_apps {
            let first = selection.first().map(|entry| {
                entry
                    .uri
                    .as_local_path()
                    .unwrap_or_else(|| self.placeholder_for(entry))
            });
            if let Some(path) = first {
                self.load_open_with(id, path, cx);
            }
        }
    }

    /// Fill the Open With submenu of menu `id` (if that menu is still open).
    fn apply_open_with(
        &mut self,
        id: u64,
        apps: Vec<AppInfo>,
        icons: Vec<Option<PathBuf>>,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.menu.as_mut().filter(|menu| menu.id == id) else {
            return;
        };
        menu.ctx.open_with = OpenWith::Apps(
            apps.iter()
                .zip(icons)
                .map(|(app, icon)| AppEntry {
                    name: app.name.clone(),
                    icon,
                })
                .collect(),
        );
        menu.apps = apps;
        menu.items = if menu.open_with_only {
            open_with_menu(&menu.ctx.open_with)
        } else {
            build_menu(&menu.target, &menu.ctx)
        };
        cx.notify();
    }

    /// Fill the Open With submenu: straight from the per-file-type cache when
    /// there is one, otherwise ask LaunchServices off the UI thread. A stale
    /// cache entry is shown at once and refreshed behind the menu's back.
    /// The stand-in local path an application list is asked for when `entry` lives
    /// on a server. The file itself is created in the background by `query_apps`.
    fn placeholder_for(&self, entry: &vfs_core::FileEntry) -> PathBuf {
        open_with::placeholder_path(
            &std::env::temp_dir().join("veloce-open-with"),
            &entry.extension().unwrap_or_default(),
        )
    }

    fn load_open_with(&mut self, id: u64, path: PathBuf, cx: &mut Context<Self>) {
        const FRESH_FOR: std::time::Duration = std::time::Duration::from_secs(600);
        let key = open_with::app_cache_key(&path);
        if let Some(entry) = self.open_with_cache.get(&key).cloned() {
            self.apply_open_with(id, entry.apps, entry.icons, cx);
            if entry.at.elapsed() < FRESH_FOR {
                return;
            }
        }
        let home = self.home.clone();
        cx.spawn(async move |this, cx| {
            let sample = path.clone();
            let (apps, icons) = cx
                .background_executor()
                .spawn(async move { query_apps(&path, &home).unwrap_or_default() })
                .await;
            this.update(cx, |workspace, cx| {
                workspace.open_with_cache.insert(
                    key,
                    AppsEntry {
                        at: Instant::now(),
                        sample,
                        apps: apps.clone(),
                        icons: icons.clone(),
                    },
                );
                workspace.apply_open_with(id, apps, icons, cx);
            })
            .ok();
        })
        .detach();
    }

    /// The inspector's Open button: the same application list as the context menu's
    /// "Open With", dropped under the button.
    fn open_apps_menu(&mut self, at: gpui::Point<gpui::Pixels>, cx: &mut Context<Self>) {
        let Some(entry) = self.focused_pane().read(cx).cursor_entry().cloned() else {
            return;
        };
        let path = entry
            .uri
            .as_local_path()
            .unwrap_or_else(|| self.placeholder_for(&entry));
        let ctx = MenuContext::default();
        self.menu_counter += 1;
        let id = self.menu_counter;
        self.menu = Some(OpenMenu {
            id,
            origin: (f32::from(at.x) - MENU_WIDTH + 24.0, f32::from(at.y) + 14.0),
            items: open_with_menu(&ctx.open_with),
            open_sub: None,
            hovered: None,
            target: MenuTarget::Background,
            ctx,
            apps: Vec::new(),
            open_with_only: true,
        });
        cx.notify();
        // Folders have no "open with": the list simply stays at its placeholder.
        if !entry.is_dir() {
            self.load_open_with(id, path, cx);
        }
    }

    fn set_menu_hover(&mut self, row: (bool, usize), hovered: bool, cx: &mut Context<Self>) {
        if let Some(menu) = self.menu.as_mut() {
            let next = if hovered {
                Some(row)
            } else if menu.hovered == Some(row) {
                None
            } else {
                return;
            };
            if menu.hovered != next {
                menu.hovered = next;
                cx.notify();
            }
        }
    }

    fn set_open_sub(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        if let Some(menu) = self.menu.as_mut()
            && menu.open_sub != index
        {
            menu.open_sub = index;
            cx.notify();
        }
    }

    /// Close the menu but remember its app list: a click on "Open With ▸ Zed"
    /// closes the menu first and then needs to know what "Zed" was.
    fn close_menu_keeping_apps(&mut self) {
        if let Some(menu) = self.menu.take() {
            self.menu_apps = menu.apps;
        }
    }

    /// Open the selected files with `app`.
    fn open_selection_with(&mut self, app: AppInfo, cx: &mut Context<Self>) {
        let files = self.open_with_files(cx);
        self.with_local_copies(files, cx, move |workspace, files, _| {
            if let Err(message) = open_with::open_with(&app.path, &files) {
                workspace.banner = Some((message, std::time::Instant::now()));
            }
        });
    }

    /// The selected files (not folders), wherever they live.
    fn open_with_files(&self, cx: &mut Context<Self>) -> Vec<VfsUri> {
        self.focused_pane()
            .read(cx)
            .selection_or_cursor()
            .iter()
            .filter(|entry| !entry.is_dir())
            .map(|entry| entry.uri.clone())
            .collect()
    }

    /// "Other…": let the user pick any application.
    fn open_selection_with_other(&mut self, cx: &mut Context<Self>) {
        let files = self.open_with_files(cx);
        let chosen = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: true,
            multiple: false,
            prompt: Some("Open".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = chosen.await else {
                return;
            };
            let Some(app) = paths.into_iter().next() else {
                return;
            };
            this.update(cx, |workspace, cx| {
                workspace.with_local_copies(files, cx, move |workspace, files, _| {
                    if let Err(message) = open_with::open_with(&app, &files) {
                        workspace.banner = Some((message, std::time::Instant::now()));
                    }
                });
            })
            .ok();
        })
        .detach();
    }

    fn show_info(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.focused_pane().read(cx).cursor_entry().cloned() else {
            return;
        };
        let path = entry.uri.as_local_path();
        let is_dir = entry.is_dir();
        let id = entry.id();
        self.info = Some(InfoState {
            entry,
            folder_bytes: None,
        });
        cx.notify();
        if let (true, Some(path)) = (is_dir, path) {
            // Folder sizes need a full walk, so they arrive after the window opens.
            cx.spawn(async move |this, cx| {
                let (bytes, _) = cx
                    .background_executor()
                    .spawn(async move { vfs_core::ops::measure_tree(&path) })
                    .await;
                this.update(cx, |workspace, cx| {
                    if let Some(info) = workspace.info.as_mut().filter(|i| i.entry.id() == id) {
                        info.folder_bytes = Some(bytes);
                        cx.notify();
                    }
                })
                .ok();
            })
            .detach();
        }
    }

    fn copy_text_to_clipboard(paths: &[PathBuf], cx: &mut Context<Self>) {
        let text = paths
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("\n");
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
    }

    /// Show a transient Liquid Glass toast, optionally offering a one-click Undo button.
    pub(crate) fn show_toast(&mut self, message: String, undoable: bool, cx: &mut Context<Self>) {
        self.banner = Some((message, Instant::now()));
        self.banner_undoable = undoable;
        cx.notify();
    }

    /// Refresh mounted external volumes (`/Volumes`) off the UI thread.
    fn refresh_volumes(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let volumes = cx
                .background_executor()
                .spawn(async move { crate::volumes::discover_volumes() })
                .await;
            this.update(cx, |workspace, cx| {
                workspace.volumes = volumes;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Eject a mounted external volume via `diskutil eject`, navigating any
    /// pane currently inside that volume back to Home first so the watcher does
    /// not hold the volume busy.
    fn eject_volume(&mut self, path: PathBuf, name: String, cx: &mut Context<Self>) {
        let home_uri = VfsUri::local(&self.home);
        let mut navigated = false;
        for pane in [self.left.clone(), self.right.clone()] {
            let inside = pane
                .read(cx)
                .current_uri()
                .as_local_path()
                .is_some_and(|cur| cur.starts_with(&path));
            if inside {
                let target = home_uri.clone();
                pane.update(cx, |p, cx| p.navigate_to(target, cx));
                navigated = true;
            }
        }
        if navigated {
            self.retarget_watcher(cx);
        }
        self.show_toast(trf("Ejecting {}…", &[&name]), false, cx);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { crate::volumes::eject_volume(&path) })
                .await;
            this.update(cx, |workspace, cx| match result {
                Ok(()) => {
                    workspace.show_toast(trf("Ejected {}", &[&name]), false, cx);
                    workspace.refresh_volumes(cx);
                }
                Err(message) => {
                    workspace.show_toast(message, false, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Dispatch paste/drop operations, honoring `OnConflict::Ask` with the
    /// interactive conflict modal and recording reversible ops onto `self.undo`.
    fn dispatch_paste_ops(&mut self, ops: Vec<crate::clipboard::PasteOp>, cx: &mut Context<Self>) {
        if ops.is_empty() {
            return;
        }
        let any_remote = ops.iter().any(|op| match op {
            crate::clipboard::PasteOp::Copy { from, to }
            | crate::clipboard::PasteOp::Move { from, to } => {
                !from.scheme.is_local() || !to.scheme.is_local()
            }
        });
        if any_remote {
            self.show_tasks(cx);
        }

        let conflict_setting = cx.global::<AppSettings>().on_conflict;
        let ask = conflict_setting == crate::settings::OnConflict::Ask;
        let ready = if ask {
            let (immediate, colliding) = crate::conflict::partition_local_conflicts(ops);
            for item in colliding {
                self.conflicts.push(item);
            }
            immediate
        } else {
            ops
        };

        if !ready.is_empty() {
            let plan = crate::undo::plan_safe_undo_ops(&ready, conflict_setting.policy());
            self.push_undo_records(plan.undo_moves, plan.undo_local_copies);
            if !plan.dispatch.is_empty() {
                self.focused_pane()
                    .update(cx, |pane, cx| pane.apply_paste(plan.dispatch, cx));
            }
        }
        cx.notify();
    }

    fn push_undo_records(
        &mut self,
        moves: Vec<(VfsUri, VfsUri)>,
        local_copies: Vec<VfsUri>,
    ) {
        if !moves.is_empty() {
            let label = trf("Moved {} item(s)", &[&moves.len().to_string()]);
            self.undo.push(label, crate::undo::UndoAction::Moves(moves));
        }
        if !local_copies.is_empty() {
            let label = trf("Copied {} item(s)", &[&local_copies.len().to_string()]);
            self.undo
                .push(label, crate::undo::UndoAction::LocalCopies(local_copies));
        }
    }

    /// Resolve one or all queued conflicts from the interactive conflict modal.
    pub(crate) fn resolve_conflict(
        &mut self,
        decision: crate::conflict::ConflictDecision,
        cx: &mut Context<Self>,
    ) {
        let resolved = self.conflicts.decide(decision);
        if !resolved.is_empty() {
            let mut safe_resolved = Vec::with_capacity(resolved.len());
            let mut undo_moves = Vec::new();
            let mut undo_copies = Vec::new();
            for item in resolved {
                let plan = crate::undo::plan_safe_undo_ops(
                    std::slice::from_ref(&item.op),
                    item.policy,
                );
                undo_moves.extend(plan.undo_moves);
                undo_copies.extend(plan.undo_local_copies);
                for op in plan.dispatch {
                    safe_resolved.push(crate::conflict::ResolvedOp {
                        op,
                        policy: item.policy,
                    });
                }
            }
            self.push_undo_records(undo_moves, undo_copies);
            if !safe_resolved.is_empty() {
                self.focused_pane()
                    .update(cx, |pane, cx| pane.apply_resolved_ops(safe_resolved, cx));
            }
        }
        cx.notify();
    }

    /// Undo the most recent reversible file operation (`⌘Z`).
    /// Never hard-deletes local files: newly created copies/folders go to Trash,
    /// and batch renames replay sequentially through two-phase staging.
    pub(crate) fn perform_undo(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.undo.pop() else {
            self.show_toast(tr("Nothing to undo").to_string(), false, cx);
            return;
        };
        let label = entry.label.clone();
        let is_batch_rename = matches!(entry.action, crate::undo::UndoAction::BatchRename(_));
        let pairs = entry.action.reversed_pairs();
        let trash_targets = entry.action.trash_targets();

        if is_batch_rename && !pairs.is_empty() {
            self.services
                .tasks
                .batch_rename(pairs, self.services.registry.clone());
        } else if !pairs.is_empty() {
            // Never overwrite a newer file that appeared at the original path.
            let ops: Vec<crate::conflict::ResolvedOp> = pairs
                .into_iter()
                .map(|(from, to)| crate::conflict::ResolvedOp {
                    op: crate::clipboard::PasteOp::Move { from, to },
                    policy: vfs_core::ops::ConflictPolicy::Skip,
                })
                .collect();
            self.focused_pane()
                .update(cx, |pane, cx| pane.apply_resolved_ops(ops, cx));
        }
        for uri in trash_targets {
            if let Some(path) = uri.as_local_path()
                && path.exists()
            {
                self.services.tasks.trash(path);
            }
        }
        self.focused_pane()
            .update(cx, |pane, cx| pane.reload_when_idle(cx));
        self.show_toast(trf("Undid: {}", &[&label]), false, cx);
    }

    /// Ensure the transfer task panel is visible (used when starting remote transfers).
    fn show_tasks(&mut self, cx: &mut Context<Self>) {
        if !self.tasks_open {
            self.tasks_open = true;
            self.tasks.update(cx, |panel, cx| {
                if !panel.open {
                    panel.toggle(cx);
                }
            });
            self.save_layout(cx);
            cx.notify();
        }
    }

    /// Replace the file clipboard and dim whatever was cut, in both panes.
    fn set_clipboard(&mut self, clipboard: FileClipboard, cx: &mut Context<Self>) {
        self.clipboard = clipboard;
        let cut = self.clipboard.cut_uris().to_vec();
        for pane in [self.left.clone(), self.right.clone()] {
            pane.update(cx, |pane, cx| pane.set_cut_uris(cut.clone(), cx));
        }
        cx.notify();
    }

    /// Copy or cut selected URIs (local or remote). Local paths are also written
    /// to the macOS `NSPasteboard` as native file URLs so Finder, Slack, WeChat
    /// and browsers accept `⌘V` directly.
    fn yank_selection(&mut self, cut: bool, cx: &mut Context<Self>) {
        let entries = self.focused_pane().read(cx).selection_or_cursor();
        if entries.is_empty() {
            return;
        }
        let uris: Vec<VfsUri> = entries.iter().map(|entry| entry.uri.clone()).collect();
        let local_paths: Vec<PathBuf> = uris.iter().filter_map(VfsUri::as_local_path).collect();
        if !local_paths.is_empty() && local_paths.len() == uris.len() {
            self.pasteboard_change_count = crate::pasteboard::write_file_urls(&local_paths);
        } else {
            let text: Vec<String> = uris.iter().map(ToString::to_string).collect();
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.join("\n")));
            self.pasteboard_change_count = crate::pasteboard::change_count();
        }
        let clipboard = if cut {
            FileClipboard::cut(uris)
        } else {
            FileClipboard::copy(uris)
        };
        self.set_clipboard(clipboard, cx);
    }

    /// Paste into `dir` (local or remote). Checks the OS pasteboard first when
    /// it changed outside Veloce (or when the in-app clipboard is empty), so files
    /// copied in Finder and screenshots on the clipboard paste seamlessly.
    fn paste_into(&mut self, dir: VfsUri, cx: &mut Context<Self>) {
        let os_changed = crate::pasteboard::change_count() != self.pasteboard_change_count;
        if os_changed || self.clipboard.is_empty() {
            match crate::pasteboard::read_system_pasteboard() {
                crate::pasteboard::SystemPasteboard::Files(paths) if !paths.is_empty() => {
                    let uris: Vec<VfsUri> = paths.into_iter().map(VfsUri::local).collect();
                    let ops = FileClipboard::copy(uris).plan_paste(&dir);
                    if !ops.is_empty() {
                        self.dispatch_paste_ops(ops, cx);
                        return;
                    }
                }
                crate::pasteboard::SystemPasteboard::ImagePng(png) if !png.is_empty() => {
                    self.focused_pane()
                        .update(cx, |pane, cx| pane.paste_image_png(dir, png, cx));
                    self.show_toast(tr("Saved image from clipboard").to_string(), false, cx);
                    return;
                }
                _ => {}
            }
        }

        let ops = self.clipboard.plan_paste(&dir);
        if ops.is_empty() {
            return;
        }
        let was_cut = self.clipboard.is_cut();
        self.dispatch_paste_ops(ops, cx);
        let clipboard = std::mem::take(&mut self.clipboard).after_paste();
        self.set_clipboard(clipboard, cx);
        if was_cut {
            self.show_toast(tr("Moved items").to_string(), true, cx);
        }
    }

    /// One entry point for the menu rows and their keyboard shortcuts, so both
    /// always do the same thing.
    fn run_menu_action(&mut self, action: MenuAction, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.focused_pane();
        match action {
            MenuAction::FavOpen
            | MenuAction::FavOpenInNewTab
            | MenuAction::FavReveal
            | MenuAction::FavCopyPath
            | MenuAction::FavOpenInTerminal
            | MenuAction::FavRemove => self.run_favorite_action(action, cx),
            MenuAction::Nothing => {}
            MenuAction::Open => pane.update(cx, |pane, cx| pane.open_selection(cx)),
            MenuAction::OpenWith(index) => {
                if let Some(app) = self.menu_apps.get(index).cloned() {
                    self.open_selection_with(app, cx);
                }
            }
            MenuAction::OpenWithOther => self.open_selection_with_other(cx),
            MenuAction::OpenInNewTab => {
                if let Some(entry) = pane.read(cx).cursor_entry().cloned() {
                    pane.update(cx, |pane, cx| pane.open_in_new_tab(entry.uri, cx));
                }
            }
            MenuAction::ShowPackageContents => {
                pane.update(cx, |pane, cx| pane.show_package_contents(cx));
            }
            MenuAction::OpenInTerminal => {
                let target_uri = {
                    let pane = pane.read(cx);
                    match pane.cursor_entry() {
                        Some(entry) if entry.is_dir() && !pane.listing.selected.is_empty() => {
                            entry.uri.clone()
                        }
                        _ => pane.current_uri(),
                    }
                };
                let app = cx.global::<AppSettings>().terminal_app.clone();
                if let Some(dir) = target_uri.as_local_path() {
                    Self::open_terminal_at(&dir, &app);
                } else if let Some((host, port, user, key)) = self.resolve_sftp_coords(&target_uri)
                {
                    let dir = target_uri.path.clone();
                    crate::terminals::open_remote_ssh_terminal(
                        &app,
                        &host,
                        port,
                        &user,
                        key.as_deref(),
                        &dir,
                    );
                } else {
                    self.show_toast(
                        tr("Open in Terminal is only available for local and SSH folders")
                            .to_string(),
                        false,
                        cx,
                    );
                }
            }
            MenuAction::OpenInEditor => self.open_in_editor(cx),
            MenuAction::MultiRename => self.open_multi_rename(cx),
            MenuAction::CalculateDirSizes => self.calculate_dir_sizes(cx),
            MenuAction::Preview => self.show_inspector(cx),
            MenuAction::Compress(format) => {
                pane.update(cx, |pane, cx| pane.compress_selection(format, cx))
            }
            MenuAction::ExtractHere => pane.update(cx, |pane, cx| pane.extract_selection(true, cx)),
            MenuAction::ExtractTo => pane.update(cx, |pane, cx| pane.extract_selection(false, cx)),
            MenuAction::CopyPath => {
                let entries = pane.read(cx).selection_or_cursor();
                if entries.iter().any(|entry| !entry.uri.scheme.is_local()) {
                    // A server path is only meaningful with its connection, so copy
                    // the whole uri (`s3://1/images/a.png`).
                    let text: Vec<String> =
                        entries.iter().map(|entry| entry.uri.to_string()).collect();
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.join("\n")));
                } else {
                    let paths = pane.read(cx).selection_paths();
                    Self::copy_text_to_clipboard(&paths, cx);
                }
            }
            MenuAction::Cut => {
                self.yank_selection(true, cx);
            }
            MenuAction::Copy => {
                self.yank_selection(false, cx);
            }
            MenuAction::Paste => {
                let dir = pane.read(cx).current_uri();
                self.paste_into(dir, cx);
            }
            MenuAction::PasteInto => {
                let dir = pane
                    .read(cx)
                    .cursor_entry()
                    .filter(|entry| entry.is_dir())
                    .map(|entry| entry.uri.clone());
                if let Some(dir) = dir {
                    self.paste_into(dir, cx);
                }
            }
            MenuAction::CreateShortcut => pane.update(cx, |pane, cx| pane.shortcut_selection(cx)),
            MenuAction::Delete => {
                // 回收站操作几乎瞬间完成，不值得为它弹出任务面板。
                self.delete_selection(cx);
            }
            MenuAction::Rename => {
                if let Some(entry) = pane.read(cx).cursor_entry().cloned() {
                    self.start_prompt(InlinePrompt::Rename, entry.name.clone(), window, cx);
                }
            }
            MenuAction::ToggleFavorite => self.toggle_favorite_of_cursor(cx),
            MenuAction::Properties => self.show_info(cx),
            MenuAction::NewFolder => self.start_prompt(
                InlinePrompt::NewFolder,
                "New folder".to_string(),
                window,
                cx,
            ),
            MenuAction::NewFile => self.start_prompt(
                InlinePrompt::NewFile,
                "untitled.txt".to_string(),
                window,
                cx,
            ),
            MenuAction::SortBy(key) => {
                let spec = vfs_core::SortSpec {
                    key,
                    ..pane.read(cx).sort
                };
                pane.update(cx, |pane, cx| pane.set_sort(spec, cx));
            }
            MenuAction::SortDescending(descending) => {
                let spec = vfs_core::SortSpec {
                    descending,
                    ..pane.read(cx).sort
                };
                pane.update(cx, |pane, cx| pane.set_sort(spec, cx));
            }
            MenuAction::SortFoldersFirst => {
                let current = pane.read(cx).sort;
                let spec = vfs_core::SortSpec {
                    dirs_first: !current.dirs_first,
                    ..current
                };
                pane.update(cx, |pane, cx| pane.set_sort(spec, cx));
            }
            MenuAction::SetView(view) => self.set_view(view, cx),
            MenuAction::ToggleSplit => self.toggle_split(window, cx),
            MenuAction::TogglePreviewPanel => self.on_toggle_preview(&TogglePreview, window, cx),
            MenuAction::ToggleTasks => self.on_toggle_tasks(&ToggleTasks, window, cx),
            MenuAction::CommandPalette => self.open_palette(PaletteMode::Commands, window, cx),
            MenuAction::OpenSettings => crate::settings_window::open(cx),
            MenuAction::ToggleHidden => {
                // One setting for both panes; `on_settings_changed` applies it.
                settings_apply::commit(cx, |settings| settings.show_hidden = !settings.show_hidden);
            }
            MenuAction::Refresh => pane.update(cx, |pane, cx| pane.refresh(cx)),
        }
        cx.notify();
    }

    /// Open the configured terminal application (Settings → Files) in `dir`.
    /// macOS only for now; elsewhere there is no single "the terminal" to ask for,
    /// so this is a no-op rather than a wrong guess.
    fn open_terminal_at(dir: &std::path::Path, app: &str) {
        #[cfg(target_os = "macos")]
        {
            let _ = std::process::Command::new("open")
                .arg("-a")
                .arg(app)
                .arg(dir)
                .spawn();
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (dir, app);
    }

    fn pane(&self, side: PaneSide) -> Entity<Pane> {
        match side {
            PaneSide::Left => self.left.clone(),
            PaneSide::Right => self.right.clone(),
        }
    }

    fn focused_pane(&self) -> Entity<Pane> {
        self.pane(self.focused)
    }

    fn other_pane(&self) -> Entity<Pane> {
        self.pane(self.focused.other())
    }

    fn focus_pane(&mut self, side: PaneSide, window: &mut Window, cx: &mut Context<Self>) {
        // Without the split there is only the left pane to focus.
        let side = if self.split { side } else { PaneSide::Left };
        self.focused = side;
        let handle = self.pane(side).read(cx).focus_handle.clone();
        window.focus(&handle);
        self.sync_preview(cx);
        self.retarget_watcher(cx);
        cx.notify();
    }

    fn switch_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.split {
            return;
        }
        self.focus_pane(self.focused.other(), window, cx);
    }

    /// Mirror the focused pane's cursor entry into the inspector. Nothing is
    /// loaded while the inspector is closed: previews can spawn external tools.
    fn sync_preview(&mut self, cx: &mut Context<Self>) {
        if !self.focused_pane().read(cx).preview_open {
            return;
        }
        let entry = self.focused_pane().read(cx).cursor_entry().cloned();
        self.preview
            .update(cx, |preview, cx| preview.show(entry, cx));
    }

    /// Open the inspector (never toggles) and load the cursor entry into it.
    fn show_inspector(&mut self, cx: &mut Context<Self>) {
        let pane = self.focused_pane();
        pane.update(cx, |pane, cx| {
            if !pane.preview_open {
                pane.toggle_preview(cx);
            }
        });
        self.sync_preview(cx);
        self.save_layout(cx);
        cx.notify();
    }

    /// Point the filesystem watcher at the focused pane's directory.
    fn retarget_watcher(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.focused_pane().read(cx).current_uri().as_local_path() else {
            return;
        };
        if self.watched_dir.as_deref() == Some(dir.as_path()) {
            return;
        }
        let left = self.left.clone();
        let right = self.right.clone();
        let changed: Arc<Mutex<Vec<PathBuf>>> = Arc::new(Mutex::new(Vec::new()));
        let changed_sink = changed.clone();

        let watcher = FsWatcher::new(move |event| {
            if let WatchEvent::DirectoryChanged(path) = event {
                changed_sink.lock().unwrap().push(path);
            }
        });

        match watcher {
            Ok(mut watcher) => {
                if watcher.watch(&dir).is_ok() {
                    self.watcher = Some(Arc::new(Mutex::new(watcher)));
                    self.watched_dir = Some(dir);
                    // Debounced refresh: coalesce a burst of events into one reload.
                    cx.spawn(async move |this, cx| {
                        loop {
                            cx.background_executor()
                                .timer(Duration::from_millis(250))
                                .await;
                            let pending = {
                                let mut queue = changed.lock().unwrap();
                                let has = !queue.is_empty();
                                queue.clear();
                                has
                            };
                            if !pending {
                                continue;
                            }
                            let alive = this
                                .update(cx, |workspace, cx| {
                                    let side = workspace.focused;
                                    let pane = workspace.pane(side);
                                    pane.update(cx, |pane, cx| pane.refresh(cx));
                                    let other = workspace.pane(side.other());
                                    let other_dir = other.read(cx).current_uri().as_local_path();
                                    if other_dir.as_deref() == workspace.watched_dir.as_deref() {
                                        other.update(cx, |pane, cx| pane.refresh(cx));
                                    }
                                    let _ = (&left, &right);
                                    cx.notify();
                                })
                                .is_err();
                            if alive {
                                break;
                            }
                        }
                    })
                    .detach();
                }
            }
            Err(error) => {
                self.banner = Some((error.to_string(), std::time::Instant::now()));
            }
        }
    }

    fn run_palette_choice(
        &mut self,
        choice: PaletteChoice,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match choice {
            PaletteChoice::File(path) => {
                let pane = self.focused_pane();
                pane.update(cx, |pane, cx| {
                    if path.is_dir() {
                        pane.navigate_to(VfsUri::local(&path), cx);
                    } else {
                        if let Some(parent) = path.parent() {
                            pane.navigate_to(VfsUri::local(parent), cx);
                        }
                        cx.emit(PaneEvent::OpenExternally(VfsUri::local(&path)));
                    }
                });
            }
            PaletteChoice::Goto { path, is_dir } => {
                let pane = self.focused_pane();
                pane.update(cx, |pane, cx| {
                    if is_dir {
                        pane.navigate_to(VfsUri::local(&path), cx);
                    } else {
                        pane.reveal_file(&path, cx);
                    }
                });
            }
            PaletteChoice::Command(id) => {
                let pane = self.focused_pane();
                match id {
                    crate::palette::CommandId::NewFolder => {
                        pane.update(cx, |pane, cx| pane.create_dir("New Folder", cx));
                    }
                    crate::palette::CommandId::NewTab => {
                        pane.update(cx, |pane, cx| pane.new_tab(cx));
                    }
                    crate::palette::CommandId::NewWindow => {
                        let persist = cx.global::<Persist>().clone();
                        let startup =
                            persist.snapshot_for_new_window(cx.global::<AppSettings>().clone());
                        crate::open_workspace_window(cx, persist, startup);
                    }
                    crate::palette::CommandId::TogglePreview => {
                        pane.update(cx, |pane, cx| pane.toggle_preview(cx));
                    }
                    crate::palette::CommandId::NativeQuickLook => {
                        self.open_native_quick_look(cx);
                    }
                    crate::palette::CommandId::ToggleTasks => {
                        self.tasks_open = !self.tasks_open;
                        self.tasks.update(cx, |panel, cx| panel.toggle(cx));
                    }
                    crate::palette::CommandId::CopyToOtherPane => {
                        self.copy_to_other_pane(cx);
                    }
                    crate::palette::CommandId::MoveToOtherPane => {
                        self.move_to_other_pane(cx);
                    }
                    crate::palette::CommandId::TrashSelection => {
                        self.delete_selection(cx);
                    }
                    crate::palette::CommandId::Undo => {
                        self.perform_undo(cx);
                    }
                    crate::palette::CommandId::MultiRename => {
                        self.open_multi_rename(cx);
                    }
                    crate::palette::CommandId::CompareSync => {
                        self.open_compare_sync(cx);
                    }
                    crate::palette::CommandId::CalculateDirSizes => {
                        self.calculate_dir_sizes(cx);
                    }
                    crate::palette::CommandId::OpenInEditor => {
                        self.open_in_editor(cx);
                    }
                    crate::palette::CommandId::Refresh => {
                        pane.update(cx, |pane, cx| pane.refresh(cx));
                        self.refresh_volumes(cx);
                    }
                    crate::palette::CommandId::CycleSort => {
                        pane.update(cx, |pane, cx| pane.cycle_sort(cx));
                    }
                    crate::palette::CommandId::TogglePane => {
                        if self.split {
                            self.focused = self.focused.other();
                        }
                    }
                }
            }
        }
        cx.notify();
    }

    fn toggle_split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.split = !self.split;
        if self.split {
            // Start the new pane where the user already is, ready as a copy target.
            let uri = self.left.read(cx).current_uri();
            self.right.update(cx, |pane, cx| pane.navigate_to(uri, cx));
        }
        self.focus_pane(PaneSide::Left, window, cx);
        self.save_layout(cx);
    }

    /// Copy/move need a destination pane; say so instead of silently doing nothing.
    fn require_split(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.split {
            self.banner = Some((
                tr("Open the second pane first (⌘\\) to choose a destination").to_string(),
                std::time::Instant::now(),
            ));
            cx.notify();
        }
        self.split
    }

    fn copy_to_other_pane(&mut self, cx: &mut Context<Self>) {
        self.send_to_other_pane(false, cx);
    }

    fn move_to_other_pane(&mut self, cx: &mut Context<Self>) {
        self.send_to_other_pane(true, cx);
    }

    /// Copy or move the focused pane's selection into the other pane's folder,
    /// whichever backends the two panes are showing.
    fn send_to_other_pane(&mut self, remove_source: bool, cx: &mut Context<Self>) {
        if !self.require_split(cx) {
            return;
        }
        let dir = self.other_pane().read(cx).current_uri();
        self.focused_pane().update(cx, |pane, cx| {
            if remove_source {
                pane.move_selection_to(&dir, cx)
            } else {
                pane.copy_selection_to(&dir, cx)
            }
        });
        // Remote folders have no watcher, so the destination would otherwise keep
        // showing its old contents.
        self.other_pane()
            .update(cx, |pane, cx| pane.reload_when_idle(cx));
    }

    fn open_palette(&mut self, mode: PaletteMode, window: &mut Window, cx: &mut Context<Self>) {
        let root = self.focused_pane().read(cx).current_uri().as_local_path();
        self.palette
            .update(cx, |palette, cx| palette.show(mode, root, window, cx));
    }

    fn close_overlays(&mut self, cx: &mut Context<Self>) {
        if self.menu.take().is_some() || self.info.take().is_some() {
            cx.notify();
            return;
        }
        if self.palette.read(cx).open {
            self.palette.update(cx, |palette, cx| palette.close(cx));
            return;
        }
        if self.prompt.is_some() {
            self.prompt = None;
            cx.notify();
        }
    }

    fn start_prompt(
        &mut self,
        kind: InlinePrompt,
        initial: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| TextInput::new("name", cx));
        input.update(cx, |input, cx| input.set_content(initial, cx));
        let handle = input.read(cx).focus_handle(cx);
        window.focus(&handle);
        let subscription =
            cx.subscribe(
                &input,
                |workspace, _, event: &TextInputEvent, cx| match event {
                    TextInputEvent::Submit(value) => workspace.commit_prompt(value.clone(), cx),
                    TextInputEvent::Cancel => {
                        workspace.prompt = None;
                        cx.notify();
                    }
                    TextInputEvent::Change(_) => {}
                },
            );
        self.subscriptions.push(subscription);
        self.prompt = Some((kind, input));
        cx.notify();
    }

    pub(crate) fn commit_prompt(&mut self, value: String, cx: &mut Context<Self>) {
        let Some((kind, _)) = self.prompt.take() else {
            return;
        };
        let value = value.trim().to_string();
        if value.is_empty() {
            cx.notify();
            return;
        }
        let pane = self.focused_pane();
        let current_dir = pane.read(cx).current_uri();
        match kind {
            InlinePrompt::NewFolder => {
                let created = current_dir.join(&value);
                if created.scheme.is_local() {
                    self.undo.push(
                        trf("Created folder “{}”", &[&value]),
                        crate::undo::UndoAction::LocalCreate(created),
                    );
                }
                pane.update(cx, |pane, cx| pane.create_dir(&value, cx));
                self.show_toast(trf("Created folder “{}”", &[&value]), current_dir.scheme.is_local(), cx);
            }
            InlinePrompt::NewFile => {
                let created = current_dir.join(&value);
                if created.scheme.is_local() {
                    self.undo.push(
                        trf("Created file “{}”", &[&value]),
                        crate::undo::UndoAction::LocalCreate(created),
                    );
                }
                pane.update(cx, |pane, cx| pane.create_file(&value, cx));
                self.show_toast(trf("Created file “{}”", &[&value]), current_dir.scheme.is_local(), cx);
            }
            InlinePrompt::Rename => {
                if let Some(entry) = pane.read(cx).cursor_entry().cloned()
                    && entry.name != value
                {
                    let to = entry
                        .uri
                        .parent()
                        .unwrap_or_else(|| entry.uri.with_path("/"))
                        .join(&value);
                    self.undo.push(
                        trf("Renamed “{}”", &[&entry.name]),
                        crate::undo::UndoAction::Rename {
                            from: entry.uri,
                            to,
                        },
                    );
                    self.show_toast(trf("Renamed to “{}”", &[&value]), true, cx);
                }
                pane.update(cx, |pane, cx| pane.rename_cursor(&value, cx));
            }
        }
        cx.notify();
    }

    /// Resolve `(host, port, user, key_path)` for an SFTP URI, whether it comes
    /// from a saved SSH connection or a zero-config `~/.ssh/config` host.
    fn resolve_sftp_coords(
        &self,
        uri: &VfsUri,
    ) -> Option<(String, Option<u16>, String, Option<String>)> {
        if uri.scheme != ProtocolScheme::Sftp {
            return None;
        }
        let cid = uri.connection_id.as_deref()?;
        if let Some(alias) = cid.strip_prefix("sshcfg-") {
            let host = self.ssh_hosts.iter().find(|h| h.alias == alias)?;
            let user = host
                .user
                .clone()
                .or_else(|| std::env::var("USER").ok())
                .unwrap_or_else(|| "root".to_string());
            let target_host = if host.proxy_jump.is_some() {
                host.alias.clone()
            } else {
                host.hostname.clone()
            };
            return Some((target_host, host.port, user, host.identity_file.clone()));
        }
        let conn = self
            .connections
            .iter()
            .find(|c| remote::uri_id(c) == cid && Kind::from_key(&c.kind) == Some(Kind::Ssh))?;
        let spec = connections::to_spec(Kind::Ssh, &conn.config, None).ok()?;
        match spec {
            vfs_core::RemoteSpec::Sftp {
                host,
                port,
                user,
                key_path,
            } => Some((host, port, user, key_path)),
            _ => None,
        }
    }

    fn open_native_quick_look(&mut self, cx: &mut Context<Self>) {
        let entries = self.focused_pane().read(cx).selection_or_cursor();
        if entries.is_empty() {
            return;
        }
        let local_paths: Vec<PathBuf> = entries
            .iter()
            .filter_map(|e| e.uri.as_local_path())
            .collect();
        if !local_paths.is_empty() && local_paths.len() == entries.len() {
            if let Err(err) = crate::ql_panel::open_native_quick_look(&local_paths) {
                self.show_toast(err, false, cx);
            }
            return;
        }
        // Remote file: stage to temporary cache then invoke native Quick Look.
        let Some(first) = entries.into_iter().next() else {
            return;
        };
        if first.is_dir() {
            self.show_toast(tr("Cannot Quick Look a remote folder").to_string(), false, cx);
            return;
        }
        let Ok(provider) = self.services.provider_for(&first.uri) else {
            return;
        };
        let uri_text = first.uri.to_string();
        let mut hasher = sha2::Sha256::new();
        use sha2::Digest as _;
        hasher.update(uri_text.as_bytes());
        let hash = hex::encode(&hasher.finalize()[..8]);
        let dst = crate::ql_panel::remote_ql_cache_path(&hash, &first.name);
        let uri = first.uri.clone();
        self.show_toast(trf("Downloading {} for Quick Look…", &[&first.name]), false, cx);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    use futures::StreamExt as _;
                    use std::io::Write as _;
                    crate::ql_panel::prepare_parent(&dst)?;
                    let mut stream = provider
                        .read_stream(&uri, 0, None)
                        .await
                        .map_err(|e| e.to_string())?;
                    let mut file = std::fs::File::create(&dst)
                        .map_err(|e| format!("Cannot write preview cache: {e}"))?;
                    while let Some(chunk) = stream.next().await {
                        let bytes = chunk.map_err(|e| e.to_string())?;
                        file.write_all(&bytes)
                            .map_err(|e| format!("Cannot write preview cache: {e}"))?;
                    }
                    crate::ql_panel::open_native_quick_look(&[dst])
                })
                .await;
            this.update(cx, |workspace, cx| match result {
                Ok(()) => {
                    workspace.banner = None;
                    cx.notify();
                }
                Err(msg) => workspace.show_toast(msg, false, cx),
            })
            .ok();
        })
        .detach();
    }

    fn open_multi_rename(&mut self, cx: &mut Context<Self>) {
        let entries = self.focused_pane().read(cx).selection_or_cursor();
        if entries.is_empty() {
            self.show_toast(tr("Select one or more items to batch rename").to_string(), false, cx);
            return;
        }
        let template = cx.new(|cx| TextInput::new(tr("Optional template, e.g. photo_{n:03}{ext}"), cx));
        let find = cx.new(|cx| TextInput::new(tr("Text or regex…"), cx));
        let replace = cx.new(|cx| TextInput::new(tr("Replacement…"), cx));
        let mut modal_subs = Vec::with_capacity(3);
        for input in [&template, &find, &replace] {
            let sub = cx.subscribe(input, |ws, _, event: &TextInputEvent, cx| match event {
                TextInputEvent::Change(_) => cx.notify(),
                TextInputEvent::Submit(_) => ws.apply_multi_rename(cx),
                TextInputEvent::Cancel => {
                    ws.multi_rename = None;
                    cx.notify();
                }
            });
            modal_subs.push(sub);
        }
        self.multi_rename = Some(overlays::MultiRenameModal {
            entries,
            template,
            find,
            replace,
            use_regex: false,
            case_mode: vfs_core::multi_rename::CaseMode::Keep,
            _subscriptions: modal_subs,
        });
        cx.notify();
    }

    pub(crate) fn apply_multi_rename(&mut self, cx: &mut Context<Self>) {
        let Some(modal) = self.multi_rename.as_ref() else {
            return;
        };
        let plan = modal.plan(cx);
        if plan.has_conflicts || plan.regex_error.is_some() || plan.changed_count == 0 {
            return;
        }
        let pairs: Vec<(VfsUri, VfsUri)> = plan
            .rows
            .into_iter()
            .filter(|r| matches!(r.status, vfs_core::multi_rename::RenameRowStatus::Ready))
            .map(|r| (r.original_uri, r.new_uri))
            .collect();
        self.multi_rename = None;
        if pairs.is_empty() {
            cx.notify();
            return;
        }
        let count = pairs.len();
        self.undo.push(
            trf("Batch renamed {} item(s)", &[&count.to_string()]),
            crate::undo::UndoAction::BatchRename(pairs.clone()),
        );
        self.services
            .tasks
            .batch_rename(pairs, self.services.registry.clone());
        self.focused_pane()
            .update(cx, |pane, cx| pane.reload_when_idle(cx));
        self.show_toast(
            trf("Renamed {} item(s)", &[&count.to_string()]),
            true,
            cx,
        );
    }

    fn open_compare_sync(&mut self, cx: &mut Context<Self>) {
        if !self.split {
            self.split = true;
            let uri = self.left.read(cx).current_uri();
            self.right.update(cx, |pane, cx| pane.navigate_to(uri, cx));
            self.save_layout(cx);
        }
        let (left_dir, left_entries) = {
            let p = self.left.read(cx);
            (p.current_uri(), p.listing.entries.clone())
        };
        let (right_dir, right_entries) = {
            let p = self.right.read(cx);
            (p.current_uri(), p.listing.entries.clone())
        };
        self.compare_sync = Some(overlays::CompareSyncModal::new(
            left_dir,
            right_dir,
            left_entries,
            right_entries,
            vfs_core::sync::SyncMode::Bidirectional,
        ));
        cx.notify();
    }

    pub(crate) fn apply_compare_sync(&mut self, cx: &mut Context<Self>) {
        let Some(modal) = self.compare_sync.take() else {
            return;
        };
        let transfers =
            vfs_core::sync::plan_sync_transfers(&modal.rows, &modal.left_dir, &modal.right_dir);
        if transfers.is_empty() {
            cx.notify();
            return;
        }
        let count = transfers.len();
        let resolved: Vec<crate::conflict::ResolvedOp> = transfers
            .into_iter()
            .map(|t| crate::conflict::ResolvedOp {
                op: crate::clipboard::PasteOp::Copy {
                    from: t.source,
                    to: t.target,
                },
                policy: vfs_core::ops::ConflictPolicy::Overwrite,
            })
            .collect();
        self.show_tasks(cx);
        self.focused_pane()
            .update(cx, |pane, cx| pane.apply_resolved_ops(resolved, cx));
        self.show_toast(trf("Syncing {} item(s)…", &[&count.to_string()]), false, cx);
    }

    fn calculate_dir_sizes(&mut self, cx: &mut Context<Self>) {
        self.focused_pane()
            .update(cx, |pane, cx| pane.calculate_folder_sizes(cx));
        self.show_toast(tr("Calculating folder sizes…").to_string(), false, cx);
    }

    fn open_in_editor(&mut self, cx: &mut Context<Self>) {
        let pane = self.focused_pane();
        let (target_uri, is_dir) = {
            let p = pane.read(cx);
            match p.cursor_entry() {
                Some(entry) if !p.listing.selected.is_empty() => (entry.uri.clone(), entry.is_dir()),
                _ => (p.current_uri(), true),
            }
        };
        let sftp_coords = self.resolve_sftp_coords(&target_uri);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let editors = crate::editors::discover_editors();
                    if let Some(local) = target_uri.as_local_path() {
                        let editor = editors
                            .first()
                            .ok_or_else(|| "No supported editor (Zed, Cursor, VS Code) found".to_string())?;
                        crate::editors::open_local_in_editor(editor, &local)?;
                        return Ok::<_, String>(editor.name.clone());
                    }
                    if let Some((host, port, user, _)) = sftp_coords {
                        let remote_target = crate::editors::RemoteSshTarget {
                            user,
                            host,
                            port,
                            remote_path: target_uri.path.clone(),
                        };
                        let editor = editors
                            .iter()
                            .find(|e| crate::editors::remote_editor_uri(&e.name, &remote_target).is_some())
                            .ok_or_else(|| {
                                "No SSH-capable editor (Zed, Cursor, VS Code, Windsurf) found".to_string()
                            })?;
                        crate::editors::open_remote_in_editor(editor, &remote_target, is_dir)?;
                        return Ok(editor.name.clone());
                    }
                    Err("Open in Editor supports local and SSH/SFTP paths".to_string())
                })
                .await;
            this.update(cx, |workspace, cx| match result {
                Ok(editor_name) => {
                    workspace.show_toast(trf("Opened in {}", &[&editor_name]), false, cx);
                }
                Err(msg) => workspace.show_toast(msg, false, cx),
            })
            .ok();
        })
        .detach();
    }
}

// ---------------------------------------------------------------------------
// actions
// ---------------------------------------------------------------------------

impl Workspace {
    fn on_move_down(&mut self, _: &MoveDown, _: &mut Window, cx: &mut Context<Self>) {
        let pane = self.focused_pane();
        pane.update(cx, |pane, cx| pane.move_vertical(true, cx));
        self.sync_preview(cx);
    }

    fn on_move_up(&mut self, _: &MoveUp, _: &mut Window, cx: &mut Context<Self>) {
        let pane = self.focused_pane();
        pane.update(cx, |pane, cx| pane.move_vertical(false, cx));
        self.sync_preview(cx);
    }

    fn on_move_left(&mut self, _: &MoveLeft, _: &mut Window, cx: &mut Context<Self>) {
        let pane = self.focused_pane();
        pane.update(cx, |pane, cx| pane.move_horizontal(false, cx));
        self.sync_preview(cx);
    }

    fn on_move_right(&mut self, _: &MoveRight, _: &mut Window, cx: &mut Context<Self>) {
        let pane = self.focused_pane();
        pane.update(cx, |pane, cx| pane.move_horizontal(true, cx));
        self.sync_preview(cx);
    }

    fn set_view(&mut self, view: ViewMode, cx: &mut Context<Self>) {
        let pane = self.focused_pane();
        pane.update(cx, |pane, cx| pane.set_view(view, cx));
        cx.notify();
    }

    fn on_view_icons(&mut self, _: &ViewIcons, _: &mut Window, cx: &mut Context<Self>) {
        self.set_view(ViewMode::Icons, cx);
    }

    fn on_toggle_hidden(&mut self, _: &ToggleHidden, w: &mut Window, cx: &mut Context<Self>) {
        self.run_menu_action(MenuAction::ToggleHidden, w, cx);
    }

    fn on_view_list(&mut self, _: &ViewList, _: &mut Window, cx: &mut Context<Self>) {
        self.set_view(ViewMode::List, cx);
    }

    fn on_view_columns(&mut self, _: &ViewColumns, _: &mut Window, cx: &mut Context<Self>) {
        self.set_view(ViewMode::Columns, cx);
    }

    fn on_page_down(&mut self, _: &MovePageDown, _: &mut Window, cx: &mut Context<Self>) {
        let pane = self.focused_pane();
        pane.update(cx, |pane, cx| pane.move_page(true, cx));
        self.sync_preview(cx);
    }

    fn on_page_up(&mut self, _: &MovePageUp, _: &mut Window, cx: &mut Context<Self>) {
        let pane = self.focused_pane();
        pane.update(cx, |pane, cx| pane.move_page(false, cx));
        self.sync_preview(cx);
    }

    fn on_jump_top(&mut self, _: &JumpTop, _: &mut Window, cx: &mut Context<Self>) {
        let pane = self.focused_pane();
        pane.update(cx, |pane, cx| pane.maybe_jump_top(cx));
        self.sync_preview(cx);
    }

    fn on_jump_bottom(&mut self, _: &JumpBottom, _: &mut Window, cx: &mut Context<Self>) {
        let pane = self.focused_pane();
        pane.update(cx, |pane, cx| {
            pane.jump_to(crate::pane::JumpTarget::Bottom, cx)
        });
        self.sync_preview(cx);
    }

    fn on_go_back(&mut self, _: &GoBack, _: &mut Window, cx: &mut Context<Self>) {
        let pane = self.focused_pane();
        pane.update(cx, |pane, cx| pane.go_back(cx));
        self.sync_preview(cx);
    }

    fn on_go_forward(&mut self, _: &GoForward, _: &mut Window, cx: &mut Context<Self>) {
        let pane = self.focused_pane();
        pane.update(cx, |pane, cx| pane.go_forward(cx));
        self.sync_preview(cx);
    }

    fn on_go_parent(&mut self, _: &GoParent, _: &mut Window, cx: &mut Context<Self>) {
        let pane = self.focused_pane();
        pane.update(cx, |pane, cx| pane.go_parent(cx));
        self.sync_preview(cx);
    }

    fn on_open_entry(&mut self, _: &OpenEntry, _: &mut Window, cx: &mut Context<Self>) {
        let pane = self.focused_pane();
        pane.update(cx, |pane, cx| pane.activate_cursor(cx));
        self.sync_preview(cx);
    }

    fn on_focus_left(&mut self, _: &FocusLeft, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_pane(PaneSide::Left, window, cx);
    }

    fn on_focus_right(&mut self, _: &FocusRight, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_pane(PaneSide::Right, window, cx);
    }

    fn on_switch_pane(&mut self, _: &SwitchPane, window: &mut Window, cx: &mut Context<Self>) {
        self.switch_pane(window, cx);
    }

    fn on_extend_down(&mut self, _: &ExtendDown, _: &mut Window, cx: &mut Context<Self>) {
        let pane = self.focused_pane();
        pane.update(cx, |pane, cx| pane.extend_selection(1, cx));
        self.sync_preview(cx);
    }

    fn on_extend_up(&mut self, _: &ExtendUp, _: &mut Window, cx: &mut Context<Self>) {
        let pane = self.focused_pane();
        pane.update(cx, |pane, cx| pane.extend_selection(-1, cx));
        self.sync_preview(cx);
    }

    fn on_select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        let pane = self.focused_pane();
        pane.update(cx, |pane, cx| pane.select_all(cx));
    }

    fn on_clear_selection(&mut self, _: &ClearSelection, _: &mut Window, cx: &mut Context<Self>) {
        let pane = self.focused_pane();
        pane.update(cx, |pane, cx| pane.clear_selection(cx));
    }

    fn on_new_tab(&mut self, _: &NewTab, _: &mut Window, cx: &mut Context<Self>) {
        let pane = self.focused_pane();
        pane.update(cx, |pane, cx| pane.new_tab(cx));
    }

    fn on_close_tab(&mut self, _: &CloseTab, _: &mut Window, cx: &mut Context<Self>) {
        let pane = self.focused_pane();
        pane.update(cx, |pane, cx| {
            let index = pane.active_tab;
            pane.close_tab(index, cx);
        });
    }

    fn on_next_tab(&mut self, _: &NextTab, _: &mut Window, cx: &mut Context<Self>) {
        let pane = self.focused_pane();
        pane.update(cx, |pane, cx| pane.cycle_tab(true, cx));
    }

    fn on_prev_tab(&mut self, _: &PrevTab, _: &mut Window, cx: &mut Context<Self>) {
        let pane = self.focused_pane();
        pane.update(cx, |pane, cx| pane.cycle_tab(false, cx));
    }

    fn on_toggle_split(&mut self, _: &ToggleSplit, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_split(window, cx);
    }

    fn on_open_selection(&mut self, _: &OpenSelection, w: &mut Window, cx: &mut Context<Self>) {
        self.run_menu_action(MenuAction::Open, w, cx);
    }

    fn on_copy_items(&mut self, _: &CopyItems, w: &mut Window, cx: &mut Context<Self>) {
        self.run_menu_action(MenuAction::Copy, w, cx);
    }

    fn on_paste_items(&mut self, _: &PasteItems, w: &mut Window, cx: &mut Context<Self>) {
        self.run_menu_action(MenuAction::Paste, w, cx);
    }

    fn on_cut_items(&mut self, _: &CutItems, w: &mut Window, cx: &mut Context<Self>) {
        self.run_menu_action(MenuAction::Cut, w, cx);
    }

    fn on_copy_as_path(&mut self, _: &CopyAsPath, w: &mut Window, cx: &mut Context<Self>) {
        self.run_menu_action(MenuAction::CopyPath, w, cx);
    }

    fn on_delete_items(&mut self, _: &DeleteItems, w: &mut Window, cx: &mut Context<Self>) {
        self.run_menu_action(MenuAction::Delete, w, cx);
    }

    fn on_properties(&mut self, _: &Properties, w: &mut Window, cx: &mut Context<Self>) {
        self.run_menu_action(MenuAction::Properties, w, cx);
    }

    fn on_start_filter(&mut self, _: &StartFilter, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.focused_pane();
        pane.update(cx, |pane, cx| pane.start_filter(window, cx));
    }

    fn on_open_palette(&mut self, _: &OpenPalette, window: &mut Window, cx: &mut Context<Self>) {
        self.open_palette(PaletteMode::Files, window, cx);
    }

    fn on_open_commands(&mut self, _: &OpenCommands, window: &mut Window, cx: &mut Context<Self>) {
        self.open_palette(PaletteMode::Commands, window, cx);
    }

    fn on_toggle_preview(&mut self, _: &TogglePreview, _: &mut Window, cx: &mut Context<Self>) {
        let pane = self.focused_pane();
        pane.update(cx, |pane, cx| pane.toggle_preview(cx));
        // Opening it should show the current entry straight away.
        self.sync_preview(cx);
        self.save_layout(cx);
        cx.notify();
    }

    /// Drag a divider or update a pane's rubber-band marquee selection.
    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(divider) = self.drag else {
            let released = event.pressed_button != Some(MouseButton::Left);
            for pane in [self.left.clone(), self.right.clone()] {
                if pane.read(cx).is_marquee_active() {
                    pane.update(cx, |pane, cx| {
                        if released {
                            pane.end_marquee(cx);
                        } else {
                            pane.update_marquee(event.position, cx);
                        }
                    });
                }
            }
            return;
        };
        // A button released outside the window never reaches `on_mouse_up`.
        if event.pressed_button != Some(MouseButton::Left) {
            self.drag = None;
            cx.notify();
            return;
        }
        let x = f32::from(event.position.x);
        let window_width = f32::from(window.viewport_size().width);
        let inspector_open = self.focused_pane().read(cx).preview_open;
        match divider {
            Divider::Sidebar => {
                self.sidebar_width = sidebar_from_pointer(
                    x,
                    window_width,
                    self.inspector_width,
                    inspector_open,
                    self.split,
                );
            }
            Divider::Inspector => {
                self.inspector_width =
                    inspector_from_pointer(x, window_width, self.sidebar_width, self.split);
            }
            Divider::Panes => {
                let area = panes_area(
                    window_width,
                    self.sidebar_width,
                    self.inspector_width,
                    inspector_open,
                    true,
                );
                self.split_ratio = ratio_from_pointer(x, self.sidebar_width, area);
            }
        }
        cx.notify();
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.native_drag_handed_off = false;
        if self.drag.take().is_some() {
            // Save once the drag ends, not on every pointer move.
            self.save_layout(cx);
            cx.notify();
        }
        for pane in [self.left.clone(), self.right.clone()] {
            if pane.read(cx).is_marquee_active() {
                pane.update(cx, |pane, cx| pane.end_marquee(cx));
            }
        }
    }

    fn on_copy_to_other(&mut self, _: &CopyToOtherPane, _: &mut Window, cx: &mut Context<Self>) {
        self.copy_to_other_pane(cx);
    }

    fn on_move_to_other(&mut self, _: &MoveToOtherPane, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to_other_pane(cx);
    }

    fn on_trash(&mut self, _: &TrashSelection, _: &mut Window, cx: &mut Context<Self>) {
        self.delete_selection(cx);
    }

    /// Local items go to the Trash. Remote ones have no Trash, so they are deleted
    /// for good, straight away, like the local delete is.
    fn delete_selection(&mut self, cx: &mut Context<Self>) {
        let pane = self.focused_pane();
        let remote: Vec<VfsUri> = pane
            .read(cx)
            .selection_or_cursor()
            .into_iter()
            .map(|entry| entry.uri)
            .filter(|uri| !uri.scheme.is_local())
            .collect();
        if remote.is_empty() {
            pane.update(cx, |pane, cx| pane.trash_selection(cx));
        } else {
            pane.update(cx, |pane, cx| pane.delete_remote(remote, cx));
        }
    }

    fn on_new_folder(&mut self, _: &NewFolder, window: &mut Window, cx: &mut Context<Self>) {
        self.start_prompt(
            InlinePrompt::NewFolder,
            "New Folder".to_string(),
            window,
            cx,
        );
    }

    fn on_rename(&mut self, _: &RenameEntry, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.focused_pane().read(cx).cursor_entry().cloned() else {
            return;
        };
        self.start_prompt(InlinePrompt::Rename, entry.name.clone(), window, cx);
    }

    fn on_toggle_tasks(&mut self, _: &ToggleTasks, _: &mut Window, cx: &mut Context<Self>) {
        self.tasks_open = !self.tasks_open;
        self.tasks.update(cx, |panel, cx| panel.toggle(cx));
        self.save_layout(cx);
        cx.notify();
    }

    fn on_refresh(&mut self, _: &Refresh, _: &mut Window, cx: &mut Context<Self>) {
        let pane = self.focused_pane();
        pane.update(cx, |pane, cx| pane.refresh(cx));
        self.refresh_volumes(cx);
    }

    fn on_undo(&mut self, _: &UndoAction, _: &mut Window, cx: &mut Context<Self>) {
        self.perform_undo(cx);
    }

    fn on_multi_rename(&mut self, _: &MultiRename, _: &mut Window, cx: &mut Context<Self>) {
        self.open_multi_rename(cx);
    }

    fn on_compare_sync(&mut self, _: &CompareSync, _: &mut Window, cx: &mut Context<Self>) {
        self.open_compare_sync(cx);
    }

    fn on_calculate_dir_sizes(
        &mut self,
        _: &CalculateDirSizes,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.calculate_dir_sizes(cx);
    }

    fn on_open_in_editor(&mut self, _: &OpenInEditor, _: &mut Window, cx: &mut Context<Self>) {
        self.open_in_editor(cx);
    }

    fn on_native_quick_look(
        &mut self,
        _: &NativeQuickLook,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_native_quick_look(cx);
    }

    fn on_cycle_sort(&mut self, _: &CycleSort, _: &mut Window, cx: &mut Context<Self>) {
        let pane = self.focused_pane();
        pane.update(cx, |pane, cx| pane.cycle_sort(cx));
    }

    /// Esc is the universal "back out": overlay → filter → selection.
    fn on_close_overlay(&mut self, _: &CloseOverlay, _: &mut Window, cx: &mut Context<Self>) {
        self.typeahead.clear();
        if self.palette.read(cx).open
            || self.prompt.is_some()
            || self.menu.is_some()
            || self.info.is_some()
            || !self.conflicts.is_empty()
            || self.multi_rename.is_some()
            || self.compare_sync.is_some()
        {
            self.conflicts.clear();
            self.multi_rename = None;
            self.compare_sync = None;
            self.close_overlays(cx);
            return;
        }
        // Esc also cancels a pending Cut, like Explorer.
        if self.clipboard.is_cut() {
            self.set_clipboard(FileClipboard::default(), cx);
            return;
        }
        let pane = self.focused_pane();
        pane.update(cx, |pane, cx| {
            if pane.filter_active {
                pane.stop_filter(cx);
            } else if !pane.listing.selected.is_empty() {
                pane.clear_selection(cx);
            }
        });
    }

    fn on_quit(&mut self, _: &Quit, _: &mut Window, cx: &mut Context<Self>) {
        cx.quit();
    }

    /// Route keys to the palette while it is open, before the global keymap runs,
    /// and handle Finder-mode type-ahead jumping when no overlay is open.
    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let palette_open = self.palette.read(cx).open;
        let prompt_open = self.prompt.is_some();
        if !palette_open && !prompt_open {
            let no_modal = self.multi_rename.is_none()
                && self.compare_sync.is_none()
                && self.conflicts.is_empty()
                && self.menu.is_none()
                && self.info.is_none()
                && !self.focused_pane().read(cx).filter_active;
            let finder_mode =
                cx.global::<AppSettings>().keymap_preset == crate::settings::KeymapPreset::Finder;
            let mods = event.keystroke.modifiers;
            if no_modal
                && finder_mode
                && !mods.platform
                && !mods.control
                && !mods.alt
                && let Some(ch) = event.keystroke.key_char.as_deref()
                && ch.chars().all(|c| !c.is_control())
                && !ch.trim().is_empty()
            {
                let prefix = self.typeahead.push(ch, Instant::now()).to_string();
                let pane = self.focused_pane();
                let matched_pos = {
                    let p = pane.read(cx);
                    crate::typeahead::find_typeahead_position(
                        &p.listing.entries,
                        &p.listing.visible,
                        &prefix,
                        p.listing.visible_cursor(),
                    )
                };
                if let Some(pos) = matched_pos {
                    pane.update(cx, |pane, cx| {
                        pane.set_cursor_position(pos, false, cx);
                        pane.scroll_to_cursor();
                    });
                    self.sync_preview(cx);
                    cx.stop_propagation();
                }
            }
            return;
        }
        let key = event.keystroke.key.as_str();
        match key {
            "escape" => {
                if palette_open {
                    self.palette.update(cx, |palette, cx| palette.close(cx));
                } else {
                    self.prompt = None;
                }
                cx.stop_propagation();
            }
            "down" | "up" if palette_open => {
                let delta = if key == "down" { 1 } else { -1 };
                self.palette
                    .update(cx, |palette, cx| palette.move_cursor(delta, cx));
                cx.stop_propagation();
            }
            "tab" if palette_open => {
                self.palette.update(cx, |palette, cx| palette.complete(cx));
                cx.stop_propagation();
            }
            "enter" if palette_open => {
                let choice = self.palette.read(cx).activated();
                self.palette.update(cx, |palette, cx| palette.close(cx));
                if let Some(choice) = choice {
                    self.run_palette_choice(choice, window, cx);
                }
                cx.stop_propagation();
            }
            _ => {}
        }
        let _ = window;
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focused;
        let left_focused = focused == PaneSide::Left;
        let right_focused = focused == PaneSide::Right;

        let preview_open = self.focused_pane().read(cx).preview_open;
        // Reserve 9px for the right column's outer gutters (1px left + 8px right).
        let window_width = (f32::from(window.viewport_size().width) - 9.0).max(0.0);
        let (left_width, right_width) = pane_widths(
            window_width,
            self.sidebar_width,
            self.inspector_width,
            preview_open,
            self.split,
            self.split_ratio,
        );
        let inspector_width = self.inspector_width;
        self.preview
            .update(cx, |preview, _| preview.width = inspector_width);
        let split = self.split;
        let left_pane = self.left.update(cx, |pane, cx| {
            pane.avail_width = left_width;
            pane.show_folder_name = split;
            pane.render_pane(left_focused, window, cx)
        });
        // The left pane takes its share as a fixed width; the right one flexes.
        let left_card = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .rounded(px(14.0))
            .bg(theme::workspace_card_bg())
            .border_1()
            .border_color(if split && left_focused {
                theme::glass_rim_strong()
            } else {
                theme::glass_rim()
            })
            .overflow_hidden()
            .child(left_pane);
        let left = if split {
            div()
                .w(px(left_width))
                .flex_shrink_0()
                .h_full()
                .flex()
                .child(left_card)
                .into_any_element()
        } else {
            left_card.into_any_element()
        };
        let right = split.then(|| {
            let right_pane = self.right.update(cx, |pane, cx| {
                pane.avail_width = right_width;
                pane.show_folder_name = true;
                pane.render_pane(right_focused, window, cx)
            });
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .h_full()
                .rounded(px(14.0))
                .bg(theme::workspace_card_bg())
                .border_1()
                .border_color(if right_focused {
                    theme::glass_rim_strong()
                } else {
                    theme::glass_rim()
                })
                .overflow_hidden()
                .child(right_pane)
        });
        let preview = preview_open.then(|| {
            let preview_entity = self.preview.clone();
            div()
                .flex()
                .flex_col()
                .w(px(inspector_width))
                .flex_shrink_0()
                .h_full()
                .rounded(px(14.0))
                .bg(theme::glass_island_bg())
                .border_1()
                .border_color(theme::glass_rim())
                .shadow(theme::island_shadow())
                .overflow_hidden()
                .child(preview_entity)
        });
        let palette_open = self.palette.read(cx).open;
        let prompt = self.prompt.as_ref().map(|(kind, input)| {
            let title = match kind {
                InlinePrompt::NewFolder => tr("New folder name").to_string(),
                InlinePrompt::NewFile => tr("New file name").to_string(),
                InlinePrompt::Rename => tr("Rename to").to_string(),
            };
            (title, input.clone())
        });
        let banner = self
            .banner
            .as_ref()
            .filter(|(_, at)| at.elapsed() < Duration::from_secs(6))
            .map(|(message, _)| message.clone());
        let tasks = self.tasks.clone();
        let tasks_open = self.tasks_open;
        let palette = self.palette.clone();
        let sidebar = self.render_sidebar(window, cx);
        let conflict_modal = self.conflicts.current().cloned().map(|item| {
            overlays::render_conflict_modal(
                &item,
                self.conflicts.remaining(),
                self.conflicts.apply_to_all,
                cx,
            )
        });
        let multi_rename_modal = self
            .multi_rename
            .as_ref()
            .map(|modal| overlays::render_multi_rename_modal(modal, cx));
        let compare_sync_modal = self
            .compare_sync
            .as_ref()
            .map(|modal| overlays::render_compare_sync_modal(modal, cx));
        let toast_undoable = self.banner_undoable && !self.undo.is_empty();
        let menu = self.render_context_menu(window, cx);
        let info = self.render_info(cx);
        let active_drag = self.drag;

        div()
            .key_context("Workspace")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::on_move_down))
            .on_action(cx.listener(Self::on_move_up))
            .on_action(cx.listener(Self::on_move_left))
            .on_action(cx.listener(Self::on_move_right))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_drag_move::<crate::drag::DragPayload>(cx.listener(
                |workspace, event: &gpui::DragMoveEvent<crate::drag::DragPayload>, window, _cx| {
                    if workspace.native_drag_handed_off {
                        return;
                    }
                    let bounds = window.viewport_size();
                    let pos = event.event.position;
                    if crate::drag::is_near_window_edge(
                        f32::from(pos.x),
                        f32::from(pos.y),
                        f32::from(bounds.width),
                        f32::from(bounds.height),
                        6.0,
                    ) && let Some(paths) = event.drag(_cx).local_paths()
                        && crate::drag::start_native_file_drag(window, &paths)
                    {
                        workspace.native_drag_handed_off = true;
                    }
                },
            ))
            .on_action(cx.listener(Self::on_view_icons))
            .on_action(cx.listener(Self::on_view_list))
            .on_action(cx.listener(Self::on_toggle_hidden))
            .on_action(cx.listener(Self::on_view_columns))
            .on_action(cx.listener(Self::on_page_down))
            .on_action(cx.listener(Self::on_page_up))
            .on_action(cx.listener(Self::on_jump_top))
            .on_action(cx.listener(Self::on_jump_bottom))
            .on_action(cx.listener(Self::on_go_back))
            .on_action(cx.listener(Self::on_go_forward))
            .on_action(cx.listener(Self::on_go_parent))
            .on_action(cx.listener(Self::on_open_entry))
            .on_action(cx.listener(Self::on_focus_left))
            .on_action(cx.listener(Self::on_focus_right))
            .on_action(cx.listener(Self::on_switch_pane))
            .on_action(cx.listener(Self::on_extend_down))
            .on_action(cx.listener(Self::on_extend_up))
            .on_action(cx.listener(Self::on_select_all))
            .on_action(cx.listener(Self::on_clear_selection))
            .on_action(cx.listener(Self::on_new_tab))
            .on_action(cx.listener(Self::on_close_tab))
            .on_action(cx.listener(Self::on_next_tab))
            .on_action(cx.listener(Self::on_prev_tab))
            .on_action(cx.listener(Self::on_toggle_split))
            .on_action(cx.listener(Self::on_open_selection))
            .on_action(cx.listener(Self::on_copy_items))
            .on_action(cx.listener(Self::on_paste_items))
            .on_action(cx.listener(Self::on_cut_items))
            .on_action(cx.listener(Self::on_copy_as_path))
            .on_action(cx.listener(Self::on_delete_items))
            .on_action(cx.listener(Self::on_properties))
            .on_action(cx.listener(Self::on_undo))
            .on_action(cx.listener(Self::on_multi_rename))
            .on_action(cx.listener(Self::on_compare_sync))
            .on_action(cx.listener(Self::on_calculate_dir_sizes))
            .on_action(cx.listener(Self::on_open_in_editor))
            .on_action(cx.listener(Self::on_native_quick_look))
            .on_action(cx.listener(Self::on_start_filter))
            .on_action(cx.listener(Self::on_open_palette))
            .on_action(cx.listener(Self::on_open_commands))
            .on_action(cx.listener(Self::on_toggle_preview))
            .on_action(cx.listener(Self::on_copy_to_other))
            .on_action(cx.listener(Self::on_move_to_other))
            .on_action(cx.listener(Self::on_trash))
            .on_action(cx.listener(Self::on_new_folder))
            .on_action(cx.listener(Self::on_rename))
            .on_action(cx.listener(Self::on_toggle_tasks))
            .on_action(cx.listener(Self::on_refresh))
            .on_action(cx.listener(Self::on_cycle_sort))
            .on_action(cx.listener(Self::on_close_overlay))
            .on_action(cx.listener(Self::on_quit))
            .on_key_down(cx.listener(Self::on_key_down))
            .flex()
            .flex_row()
            .size_full()
            .bg(theme::root_bg())
            .text_color(theme::text())
            .child(
                div()
                    .flex()
                    .flex_row()
                    .size_full()
                    .bg(theme::chrome_bg())
                    .child(sidebar)
                    .child(resize_handle(
                        "handle-sidebar",
                        Divider::Sidebar,
                        active_drag == Some(Divider::Sidebar),
                        cx,
                    ))
                    .child(
                        // Everything right of the sidebar: unified glass toolbar,
                        // then floating workspace cards + optional inspector & tasks.
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .pl(px(1.0))
                            .pr(px(8.0))
                            .pb(px(8.0))
                            .child(self.render_toolbar(cx))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .flex_1()
                                    .min_h_0()
                                    .child(left)
                                    .when_some(right, |this, right| {
                                        this.child(resize_handle(
                                            "handle-panes",
                                            Divider::Panes,
                                            active_drag == Some(Divider::Panes),
                                            cx,
                                        ))
                                        .child(right)
                                    })
                                    .when_some(preview, |this, preview| {
                                        this.child(resize_handle(
                                            "handle-inspector",
                                            Divider::Inspector,
                                            active_drag == Some(Divider::Inspector),
                                            cx,
                                        ))
                                        .child(preview)
                                    }),
                            )
                            .when(tasks_open, |this| {
                                this.child(
                                    div()
                                        .mt(px(6.0))
                                        .rounded(px(14.0))
                                        .bg(theme::glass_island_bg())
                                        .border_1()
                                        .border_color(theme::glass_rim())
                                        .shadow(theme::island_shadow())
                                        .overflow_hidden()
                                        .child(tasks),
                                )
                            }),
                    ),
            )
            .when_some(prompt, |this, (title, input)| {
                this.child(render_prompt(&title, input, cx))
            })
            .when(palette_open, |this| this.child(palette))
            .when_some(info, |this, info| this.child(info))
            .when_some(conflict_modal, |this, modal| this.child(modal))
            .when_some(multi_rename_modal, |this, modal| this.child(modal))
            .when_some(compare_sync_modal, |this, modal| this.child(modal))
            // Last, so a menu opened over the inspector is drawn above it.
            .when_some(menu, |this, menu| this.child(menu))
            .when_some(banner, |this, message| {
                this.child(overlays::render_toast_banner(&message, toast_undoable, cx))
            })
    }
}

impl Workspace {
    fn render_info(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let info = self.info.as_ref()?;
        let rows = info_rows(&info.entry, info.folder_bytes);
        let name = info.entry.name.clone();
        let icon = crate::pane::entry_icon(&info.entry, 38.0);
        let entity = cx.entity();
        let close_btn_entity = entity.clone();

        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .bg(theme::overlay_backdrop())
                .flex()
                .items_start()
                .justify_center()
                .pt(px(88.))
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    entity.update(cx, |workspace, cx| {
                        workspace.info = None;
                        cx.notify();
                    });
                })
                .child(
                    div()
                        .w(px(410.))
                        .flex()
                        .flex_col()
                        .rounded(px(18.0))
                        .bg(theme::popover_bg())
                        .border_1()
                        .border_color(theme::glass_rim_strong())
                        .shadow(theme::modal_shadow())
                        .overflow_hidden()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .px(px(18.0))
                                .py(px(14.0))
                                .border_b_1()
                                .border_color(theme::hairline())
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(12.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(12.0))
                                        .child(
                                            div()
                                                .size(px(46.0))
                                                .rounded(px(11.0))
                                                .bg(theme::glass_capsule_bg())
                                                .border_1()
                                                .border_color(theme::glass_rim())
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .flex_shrink_0()
                                                .child(icon),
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
                                                        .text_size(px(14.0))
                                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                                        .text_color(theme::text())
                                                        .truncate()
                                                        .child(name),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(11.5))
                                                        .text_color(theme::text_faint())
                                                        .child(tr("Properties")),
                                                ),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("info-close-btn")
                                        .size(px(26.0))
                                        .rounded_full()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .hover(|s| s.bg(theme::glass_hover_pill()))
                                        .on_click(move |_, _, cx| {
                                            close_btn_entity.update(cx, |workspace, cx| {
                                                workspace.info = None;
                                                cx.notify();
                                            });
                                        })
                                        .child(
                                            svg()
                                                .path(icons::CLOSE)
                                                .w(px(13.0))
                                                .h(px(13.0))
                                                .text_color(theme::text_muted()),
                                        ),
                                ),
                        )
                        .child(
                            div().p(px(16.0)).child(
                                div()
                                    .rounded(px(12.0))
                                    .bg(theme::glass_capsule_bg())
                                    .border_1()
                                    .border_color(theme::glass_rim())
                                    .flex()
                                    .flex_col()
                                    .children(rows.into_iter().enumerate().map(
                                        |(idx, (label, value))| {
                                            div()
                                                .px(px(14.0))
                                                .py(px(9.5))
                                                .when(idx > 0, |d| {
                                                    d.border_t_1().border_color(theme::hairline())
                                                })
                                                .flex()
                                                .flex_row()
                                                .items_start()
                                                .justify_between()
                                                .gap(px(12.0))
                                                .text_size(px(12.5))
                                                .child(
                                                    div()
                                                        .w(px(88.))
                                                        .flex_shrink_0()
                                                        .text_color(theme::text_faint())
                                                        .child(label),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .text_right()
                                                        .text_color(theme::text())
                                                        .child(value),
                                                )
                                        },
                                    )),
                            ),
                        ),
                )
                .into_any_element(),
        )
    }

    /// Unified macOS Liquid Glass titlebar/toolbar modeled on VeloDB and Portus:
    /// back/forward capsule + folder title on the left, Spotlight-style search
    /// trigger pill in the center, and grouped glass control capsules on the right.
    fn render_toolbar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let (title, remote_badge, view, _sort, can_back, can_forward) = {
            let pane = self.focused_pane().read(cx);
            let uri = pane.current_uri();
            let name = uri.file_name().to_string();
            let badge = remote_badge_label(&uri, &self.connections);
            (
                if name.is_empty() {
                    "/".to_string()
                } else {
                    name
                },
                badge,
                pane.view,
                pane.sort,
                pane.can_go_back(),
                pane.can_go_forward(),
            )
        };
        let preview_open = self.focused_pane().read(cx).preview_open;
        let active_tasks = self.tasks.read(cx).active_count();
        let update_badge = cx
            .try_global::<UpdateService>()
            .and_then(|service| service.0.read(cx).state.badge());
        let entity = cx.entity();

        // Back / forward capsule
        let nav = {
            let back = entity.clone();
            let forward = entity.clone();
            glass_capsule()
                .child(
                    pill_icon_button("nav-back", icons::CHEVRON_LEFT, can_back, false)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, window, cx| {
                            back.update(cx, |workspace, cx| {
                                workspace.on_go_back(&GoBack, window, cx)
                            });
                        }),
                )
                .child(
                    pill_icon_button("nav-forward", icons::CHEVRON_RIGHT, can_forward, false)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, window, cx| {
                            forward.update(cx, |workspace, cx| {
                                workspace.on_go_forward(&GoForward, window, cx)
                            });
                        }),
                )
        };

        // Center Spotlight / VeloDB-style search trigger capsule
        let search_trigger = {
            let entity = entity.clone();
            div()
                .id("toolbar-search-trigger")
                .flex_1()
                .min_w(px(150.0))
                .max_w(px(360.0))
                .h(px(28.0))
                .px(px(11.0))
                .rounded_full()
                .bg(theme::glass_capsule_bg())
                .border_1()
                .border_color(theme::glass_rim())
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .cursor_pointer()
                .hover(|s| {
                    s.bg(theme::glass_hover_pill())
                        .border_color(theme::glass_rim_strong())
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    entity.update(cx, |workspace, cx| {
                        workspace.open_palette(PaletteMode::Files, window, cx);
                    });
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(7.0))
                        .child(
                            svg()
                                .path(icons::SEARCH)
                                .w(px(12.5))
                                .h(px(12.5))
                                .flex_shrink_0()
                                .text_color(theme::text_faint()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.0))
                                .text_color(theme::text_faint())
                                .child(tr("Search files or go to path…")),
                        ),
                )
                .child(key_badge("⌘P"))
        };

        // Native macOS Finder-style 3-segment View Switcher + Sort dropdown capsule
        let view_sort_capsule = {
            let icons_entity = entity.clone();
            let list_entity = entity.clone();
            let cols_entity = entity.clone();
            let sort_entity = entity.clone();
            glass_capsule()
                .child(
                    pill_icon_button(
                        "toolbar-view-icons",
                        icons::VIEW_ICONS,
                        true,
                        view == ViewMode::Icons,
                    )
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, _, cx| {
                        icons_entity.update(cx, |workspace, cx| {
                            workspace.set_view(ViewMode::Icons, cx)
                        });
                    }),
                )
                .child(
                    pill_icon_button(
                        "toolbar-view-list",
                        icons::VIEW_LIST,
                        true,
                        view == ViewMode::List,
                    )
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, _, cx| {
                        list_entity.update(cx, |workspace, cx| {
                            workspace.set_view(ViewMode::List, cx)
                        });
                    }),
                )
                .child(
                    pill_icon_button(
                        "toolbar-view-columns",
                        icons::VIEW_COLUMNS,
                        true,
                        view == ViewMode::Columns,
                    )
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, _, cx| {
                        cols_entity.update(cx, |workspace, cx| {
                            workspace.set_view(ViewMode::Columns, cx)
                        });
                    }),
                )
                .child(capsule_divider())
                .child(
                    pill_dropdown_button("toolbar-sort", icons::SORT)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |event, _, cx| {
                            let at = event.position();
                            sort_entity.update(cx, |workspace, cx| {
                                workspace.open_toolbar_menu(ToolbarMenu::Sort, at, cx)
                            });
                        }),
                )
        };

        // Right-side unified Liquid Glass tools capsule (Portus / VeloDB style)
        let right_tools_capsule = {
            let split_entity = entity.clone();
            let preview_entity = entity.clone();
            let tasks_entity = entity.clone();
            let more_entity = entity.clone();
            glass_capsule()
                .child(
                    pill_icon_button("toolbar-split", icons::SPLIT, true, self.split)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, window, cx| {
                            split_entity
                                .update(cx, |workspace, cx| workspace.toggle_split(window, cx));
                        }),
                )
                .child(
                    pill_icon_button("toolbar-preview", icons::EYE, true, preview_open)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, window, cx| {
                            preview_entity.update(cx, |workspace, cx| {
                                workspace.on_toggle_preview(&TogglePreview, window, cx)
                            });
                        }),
                )
                .child(
                    pill_icon_button(
                        "toolbar-tasks",
                        icons::TASKS,
                        true,
                        self.tasks_open || active_tasks > 0,
                    )
                    .relative()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, _, cx| {
                        tasks_entity.update(cx, |workspace, cx| {
                            workspace.tasks_open = !workspace.tasks_open;
                            let panel = workspace.tasks.clone();
                            panel.update(cx, |panel, cx| panel.toggle(cx));
                            workspace.save_layout(cx);
                            cx.notify();
                        });
                    })
                    .when(active_tasks > 0, |btn| {
                        btn.child(
                            div()
                                .absolute()
                                .top(px(3.0))
                                .right(px(3.0))
                                .size(px(5.5))
                                .rounded_full()
                                .bg(theme::amber()),
                        )
                    }),
                )
                .child(capsule_divider())
                .child(
                    pill_icon_button("toolbar-more", icons::ELLIPSIS, true, false)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |event, _, cx| {
                            let at = event.position();
                            more_entity.update(cx, |workspace, cx| {
                                workspace.open_toolbar_menu(ToolbarMenu::More, at, cx)
                            });
                        }),
                )
                .child(
                    pill_icon_button("toolbar-settings", icons::SETTINGS, true, false)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(|_, _, cx| {
                            crate::settings_window::open(cx);
                        }),
                )
        };

        div()
            .id("workspace-toolbar")
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .h(px(44.0))
            .flex_shrink_0()
            .on_mouse_down(MouseButton::Left, platform::drag_window)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(nav)
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(14.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child(title),
                    )
                    .when_some(remote_badge, |row, label| {
                        row.child(
                            pill_badge(label, theme::accent_soft(), theme::accent())
                                .max_w(px(180.0))
                                .truncate(),
                        )
                    }),
            )
            .child(search_trigger)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(6.0))
                    .when_some(update_badge, |row, label| {
                        let is_dark = theme::is_dark();
                        row.child(
                            div()
                                .id("toolbar-update-badge")
                                .h(px(28.0))
                                .px(px(10.0))
                                .rounded_full()
                                .bg(theme::accent_soft())
                                .border_1()
                                .border_color(theme::accent_dim())
                                .flex()
                                .items_center()
                                .gap(px(5.0))
                                .text_size(px(11.5))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(theme::accent())
                                .cursor_pointer()
                                .hover(move |s| {
                                    s.bg(theme::with_alpha(
                                        theme::accent(),
                                        if is_dark { 0.25 } else { 0.18 },
                                    ))
                                })
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(|_, _, cx| {
                                    crate::settings_window::open_updates(cx);
                                })
                                .child(
                                    svg()
                                        .path(icons::DOWNLOAD)
                                        .w(px(12.5))
                                        .h(px(12.5))
                                        .flex_shrink_0()
                                        .text_color(theme::accent()),
                                )
                                .child(label),
                        )
                    })
                    .child(view_sort_capsule)
                    .child(right_tools_capsule),
            )
            .into_any_element()
    }

    /// Open one of the toolbar's dropdown menus under the click.
    fn open_toolbar_menu(
        &mut self,
        which: ToolbarMenu,
        at: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        let (sort, show_hidden, preview_open) = {
            let pane = self.focused_pane().read(cx);
            (pane.sort, pane.listing.show_hidden, pane.preview_open)
        };
        let items = match which {
            ToolbarMenu::Sort => sort_menu(sort),
            ToolbarMenu::More => more_menu(MoreState {
                show_hidden,
                split: self.split,
                preview_open,
                tasks_open: self.tasks_open,
            }),
        };
        self.menu_counter += 1;
        self.menu = Some(OpenMenu {
            id: self.menu_counter,
            // Hang the menu from the button's left side.
            origin: (f32::from(at.x) - 24.0, f32::from(at.y) + 18.0),
            items,
            open_sub: None,
            hovered: None,
            target: MenuTarget::Background,
            ctx: MenuContext::default(),
            apps: Vec::new(),
            open_with_only: false,
        });
        cx.notify();
    }

    /// Floating Liquid Glass sidebar island modeled on VeloDB and macOS Finder.
    fn render_sidebar(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let here = self.focused_pane().read(cx).current_uri();
        // 远程目录的路径可能和本地某个位置同名，只有本地目录才能高亮本地条目。
        let local_here = here.scheme.is_local();
        let current = here.path.clone();
        let mut favorites = self.places.clone();
        favorites.extend(favorite_rows(&self.favorites, &self.places));
        let mut locations = location_places();
        let trash_dir = self.home.join(".Trash");
        if trash_dir.is_dir() {
            locations.push(Place {
                label: tr("Trash").to_string(),
                path: trash_dir,
                icon: icons::FOLDER,
                is_file: false,
                starred: false,
            });
        }
        let sections = vec![
            (tr("Favorites"), favorites),
            (tr("Locations"), locations),
        ];

        let top_safe = if cfg!(target_os = "macos") && !window.is_fullscreen() {
            px(38.0)
        } else {
            px(10.0)
        };

        let mut list = div()
            .id("sidebar-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(10.0))
            .pb(px(10.0))
            .flex()
            .flex_col()
            .gap(px(2.0));

        let mut index = 0;
        for (section_idx, (title, places)) in sections.into_iter().enumerate() {
            list = list.child(
                div()
                    .px(px(9.0))
                    .pt(if section_idx == 0 { px(4.0) } else { px(14.0) })
                    .pb(px(4.0))
                    .text_size(px(10.5))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme::text_faint())
                    .child(title.to_uppercase()),
            );
            for place in places {
                let active = local_here && !place.is_file && place_is_current(&place, &current);
                let target = place.path.clone();
                let is_file = place.is_file;
                let starred = place.starred;
                let entity = cx.entity();
                let menu_entity = cx.entity();
                let menu_path = place.path.clone();
                let drop_entity = cx.entity();
                let ext_drop_entity = cx.entity();
                let drop_target = place.path.clone();
                let ext_target = place.path.clone();
                let mut row = sidebar_row(format!("place-{index}"), active, place.icon, place.label)
                    .on_mouse_down(MouseButton::Right, move |event, _, cx| {
                        let path = menu_path.clone();
                        let position = event.position;
                        menu_entity.update(cx, |workspace, cx| {
                            workspace.open_favorite_menu(path, !is_file, starred, position, cx)
                        });
                    })
                    .on_click(move |_, window, cx| {
                        let target = target.clone();
                        entity.update(cx, |workspace, cx| {
                            let side = workspace.focused;
                            workspace.pane(side).update(cx, |pane, cx| {
                                if is_file {
                                    pane.reveal_file(&target, cx)
                                } else {
                                    pane.navigate_to(VfsUri::local(&target), cx)
                                }
                            });
                            workspace.focus_pane(side, window, cx);
                        });
                    });
                if !is_file {
                    row = row
                        .drag_over::<crate::drag::DragPayload>(|style, _, _, _| {
                            style
                                .bg(theme::accent_soft())
                                .border_1()
                                .border_color(theme::accent())
                        })
                        .drag_over::<gpui::ExternalPaths>(|style, _, _, _| {
                            style
                                .bg(theme::accent_soft())
                                .border_1()
                                .border_color(theme::accent())
                        })
                        .on_drop(move |payload: &crate::drag::DragPayload, window, cx| {
                            let alt = window.modifiers().alt;
                            let dir = VfsUri::local(&drop_target);
                            drop_entity.update(cx, |workspace, cx| {
                                workspace.drop_into_uri(&payload.uris, dir, alt, cx);
                            });
                        })
                        .on_drop(move |external: &gpui::ExternalPaths, _, cx| {
                            let dir = VfsUri::local(&ext_target);
                            ext_drop_entity.update(cx, |workspace, cx| {
                                workspace.drop_external_into_uri(external.paths(), dir, cx);
                            });
                        });
                }
                list = list.child(row);
                index += 1;
            }
        }

        if !self.volumes.is_empty() {
            for (vidx, volume) in self.volumes.iter().enumerate() {
                let active = local_here && current == volume.path.to_string_lossy();
                let vol_path = volume.path.clone();
                let drop_vol_path = volume.path.clone();
                let ext_vol_path = volume.path.clone();
                let eject_path = volume.path.clone();
                let eject_name = volume.name.clone();
                let ratio = volume.used_ratio();
                let nav_entity = cx.entity();
                let drop_entity = cx.entity();
                let ext_entity = cx.entity();
                let eject_entity = cx.entity();
                list = list.child(
                    div()
                        .id(gpui::ElementId::Name(format!("volume-{vidx}").into()))
                        .group("vol-row")
                        .px(px(9.0))
                        .py(px(5.0))
                        .rounded(px(8.0))
                        .cursor_pointer()
                        .when(active, |d| d.bg(theme::glass_active_pill()))
                        .when(!active, |d| d.hover(|h| h.bg(theme::glass_hover_pill())))
                        .drag_over::<crate::drag::DragPayload>(|style, _, _, _| {
                            style
                                .bg(theme::accent_soft())
                                .border_1()
                                .border_color(theme::accent())
                        })
                        .on_drop(move |payload: &crate::drag::DragPayload, window, cx| {
                            let alt = window.modifiers().alt;
                            let dir = VfsUri::local(&drop_vol_path);
                            drop_entity.update(cx, |workspace, cx| {
                                workspace.drop_into_uri(&payload.uris, dir, alt, cx);
                            });
                        })
                        .on_drop(move |external: &gpui::ExternalPaths, _, cx| {
                            let dir = VfsUri::local(&ext_vol_path);
                            ext_entity.update(cx, |workspace, cx| {
                                workspace.drop_external_into_uri(external.paths(), dir, cx);
                            });
                        })
                        .on_click(move |_, window, cx| {
                            let target = vol_path.clone();
                            nav_entity.update(cx, |workspace, cx| {
                                let side = workspace.focused;
                                workspace.pane(side).update(cx, |pane, cx| {
                                    pane.navigate_to(VfsUri::local(&target), cx);
                                });
                                workspace.focus_pane(side, window, cx);
                            });
                        })
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(7.0))
                                .child(
                                    svg()
                                        .path(icons::DISK)
                                        .w(px(14.0))
                                        .h(px(14.0))
                                        .flex_shrink_0()
                                        .text_color(if active {
                                            theme::accent()
                                        } else {
                                            theme::text_muted()
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(12.5))
                                        .text_color(theme::text())
                                        .child(volume.name.clone()),
                                )
                                .child(
                                    div()
                                        .id(gpui::ElementId::Name(format!("eject-{vidx}").into()))
                                        .px(px(4.0))
                                        .py(px(1.0))
                                        .rounded(px(4.0))
                                        .text_size(px(10.0))
                                        .text_color(theme::text_faint())
                                        .hover(|h| {
                                            h.bg(theme::glass_capsule_bg())
                                                .text_color(theme::text())
                                        })
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation()
                                        })
                                        .on_click(move |_, _, cx| {
                                            let p = eject_path.clone();
                                            let n = eject_name.clone();
                                            eject_entity.update(cx, |workspace, cx| {
                                                workspace.eject_volume(p, n, cx);
                                            });
                                        })
                                        .child("⏏"),
                                ),
                        )
                        .when(volume.total_bytes > 0, |this| {
                            let fill_pct = (ratio * 100.0).clamp(2.0, 100.0);
                            this.child(
                                div()
                                    .h(px(2.5))
                                    .w_full()
                                    .rounded_full()
                                    .bg(theme::hairline())
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .h_full()
                                            .w(gpui::relative(fill_pct / 100.0))
                                            .rounded_full()
                                            .bg(if ratio > 0.9 {
                                                theme::red()
                                            } else {
                                                theme::accent()
                                            }),
                                    ),
                            )
                        }),
                );
            }
        }

        if !self.connections.is_empty() {
            list = list.child(
                div()
                    .px(px(9.0))
                    .pt(px(14.0))
                    .pb(px(4.0))
                    .text_size(px(10.5))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme::text_faint())
                    .child(tr("Connections").to_uppercase()),
            );
            let here = self.focused_pane().read(cx).current_uri();
            let mounted_ids: std::collections::HashSet<i64> = self
                .mounts
                .lock()
                .map(|m| m.mounted_ids())
                .unwrap_or_default();
            for connection in &self.connections {
                let id = connection.id;
                let active = here.connection_id.as_deref() == Some(&remote::uri_id(connection))
                    && !here.scheme.is_local();
                let is_fuse_mounted = mounted_ids.contains(&id);
                let proto_badge = match Kind::from_key(&connection.kind) {
                    Some(Kind::Ssh) => "SFTP",
                    Some(Kind::S3) => "S3",
                    Some(Kind::WebDav) => "DAV",
                    None => "",
                };
                let entity = cx.entity();
                let drop_entity = cx.entity();
                let ext_drop_entity = cx.entity();
                list = list.child(
                    sidebar_row(
                        format!("connection-{id}"),
                        active,
                        icons::GLOBE,
                        connection.name.clone(),
                    )
                    .when(is_fuse_mounted, |d| {
                        d.child(
                            div()
                                .size(px(6.0))
                                .flex_shrink_0()
                                .rounded_full()
                                .bg(theme::green()),
                        )
                    })
                    .when(!proto_badge.is_empty(), |d| {
                        d.child(
                            div()
                                .flex_shrink_0()
                                .px(px(4.5))
                                .py(px(1.0))
                                .rounded(px(4.0))
                                .bg(theme::glass_capsule_bg())
                                .text_size(px(9.0))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme::text_faint())
                                .child(proto_badge),
                        )
                    })
                    .drag_over::<crate::drag::DragPayload>(|style, _, _, _| {
                        style
                            .bg(theme::accent_soft())
                            .border_1()
                            .border_color(theme::accent())
                    })
                    .drag_over::<gpui::ExternalPaths>(|style, _, _, _| {
                        style
                            .bg(theme::accent_soft())
                            .border_1()
                            .border_color(theme::accent())
                    })
                    .on_drop(move |payload: &crate::drag::DragPayload, window, cx| {
                        let alt = window.modifiers().alt;
                        drop_entity.update(cx, |workspace, cx| {
                            workspace.drop_into_connection(id, &payload.uris, alt, cx);
                        });
                    })
                    .on_drop(move |external: &gpui::ExternalPaths, _, cx| {
                        ext_drop_entity.update(cx, |workspace, cx| {
                            workspace.drop_external_into_connection(id, external.paths(), cx);
                        });
                    })
                    .on_click(move |_, window, cx| {
                        entity.update(cx, |workspace, cx| {
                            workspace.open_connection(id, window, cx)
                        });
                    }),
                );
            }
        }

        if !self.ssh_hosts.is_empty() {
            let saved_names: std::collections::HashSet<&str> = self
                .connections
                .iter()
                .map(|c| c.name.as_str())
                .collect();
            let discovered: Vec<vfs_core::ssh_config::SshHostEntry> = self
                .ssh_hosts
                .iter()
                .filter(|h| !saved_names.contains(h.alias.as_str()))
                .cloned()
                .collect();
            if !discovered.is_empty() {
                list = list.child(
                    div()
                        .px(px(9.0))
                        .pt(px(14.0))
                        .pb(px(4.0))
                        .text_size(px(10.5))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme::text_faint())
                        .child("SSH CONFIG"),
                );
                let here = self.focused_pane().read(cx).current_uri();
                for (sidx, host) in discovered.into_iter().enumerate() {
                    let active = here.connection_id.as_deref()
                        == Some(remote::ssh_config_uri_id(&host.alias).as_str())
                        && !here.scheme.is_local();
                    let alias = host.alias.clone();
                    let entity = cx.entity();
                    list = list.child(
                        sidebar_row(format!("sshcfg-{sidx}"), active, icons::TERMINAL, alias)
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(4.5))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .bg(theme::glass_capsule_bg())
                                    .text_size(px(9.0))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(theme::text_faint())
                                    .child("SSH"),
                            )
                            .on_click(move |_, window, cx| {
                                let entry = host.clone();
                                entity.update(cx, |workspace, cx| {
                                    workspace.open_ssh_host(entry, window, cx)
                                });
                            }),
                    );
                }
            }
        }

        let island = div()
            .size_full()
            .rounded(px(16.0))
            .bg(theme::glass_island_bg())
            .border_1()
            .border_color(theme::glass_rim())
            .shadow(theme::island_shadow())
            .overflow_hidden()
            .flex()
            .flex_col()
            .min_h_0()
            // Draggable safe area clearing macOS traffic lights
            .child(
                div()
                    .h(top_safe)
                    .w_full()
                    .flex_shrink_0()
                    .on_mouse_down(MouseButton::Left, platform::drag_window),
            )
            .child(list);

        div()
            .w(px(self.sidebar_width))
            .h_full()
            .flex_shrink_0()
            .pt(px(8.0))
            .pl(px(8.0))
            .pr(px(2.0))
            .pb(px(8.0))
            .flex()
            .child(island)
            .into_any_element()
    }
}

/// One clickable row in the floating sidebar island: subtle specular rim and
/// accent indicator pill when active (VeloDB / macOS Settings style).
fn sidebar_row(
    id: String,
    active: bool,
    icon: &'static str,
    label: String,
) -> gpui::Stateful<gpui::Div> {
    let is_dark = theme::is_dark();
    div()
        .id(gpui::ElementId::Name(id.into()))
        .relative()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.5))
        .h(px(28.0))
        .pl(px(11.0))
        .pr(px(9.0))
        .rounded(px(9.0))
        .cursor_pointer()
        .text_size(px(12.5))
        .border_1()
        .when(active, |this| {
            this.bg(theme::glass_active_pill())
                .border_color(theme::glass_rim())
                .text_color(theme::text())
                .font_weight(gpui::FontWeight::MEDIUM)
                .when(!is_dark, |d| d.shadow(theme::control_shadow()))
        })
        .when(!active, |this| {
            this.border_color(gpui::transparent_black())
                .text_color(theme::text_muted())
                .hover(|this| {
                    this.bg(theme::glass_hover_pill())
                        .text_color(theme::text())
                })
        })
        .when(active, |this| {
            this.child(
                div()
                    .absolute()
                    .left(px(2.0))
                    .top(px(7.0))
                    .bottom(px(7.0))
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
                    theme::accent()
                } else {
                    theme::text_faint()
                }),
        )
        .child(div().truncate().min_w_0().child(label))
}

/// A sleek invisible resize gutter with a subtle 2px pill indicator that only
/// lights up on hover or while actively dragging (VeloDB Liquid Glass style).
fn resize_handle(
    id: &'static str,
    divider: Divider,
    dragging: bool,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let entity = cx.entity();
    div()
        .id(id)
        .group(id)
        .w(px(HANDLE_WIDTH))
        .h_full()
        .flex_shrink_0()
        .py(px(14.0))
        .flex()
        .items_center()
        .justify_center()
        .cursor(gpui::CursorStyle::ResizeLeftRight)
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            entity.update(cx, |workspace, cx| {
                workspace.drag = Some(divider);
                cx.notify();
            });
        })
        .child(
            div()
                .w(px(2.0))
                .h_full()
                .rounded_full()
                .bg(if dragging {
                    theme::accent()
                } else {
                    gpui::transparent_black()
                })
                .group_hover(id, |this| this.bg(theme::accent())),
        )
        .into_any_element()
}

/// Which toolbar dropdown to open.
#[derive(Clone, Copy)]
enum ToolbarMenu {
    Sort,
    More,
}

fn render_prompt(title: &str, input: Entity<TextInput>, cx: &mut Context<Workspace>) -> AnyElement {
    let close_left = cx.entity();
    let close_right = cx.entity();
    let cancel_entity = cx.entity();
    let close_x_entity = cx.entity();
    let confirm_entity = cx.entity();
    let confirm_input = input.clone();
    // 与命令面板一致：整窗背板，点卡片外面取消，且不穿透到下面。
    div()
        .absolute()
        .inset_0()
        .occlude()
        .bg(theme::overlay_backdrop())
        .flex()
        .items_start()
        .justify_center()
        .pt(px(110.))
        .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
            close_left.update(cx, |workspace, cx| {
                workspace.prompt = None;
                cx.notify();
            });
        })
        .on_mouse_down(gpui::MouseButton::Right, move |_, _, cx| {
            close_right.update(cx, |workspace, cx| {
                workspace.prompt = None;
                cx.notify();
            });
        })
        .child(
            div()
                .w(px(430.))
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(gpui::MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .flex()
                .flex_col()
                .rounded(px(18.0))
                .bg(theme::popover_bg())
                .border_1()
                .border_color(theme::glass_rim_strong())
                .shadow(theme::modal_shadow())
                .overflow_hidden()
                .child(
                    div()
                        .px(px(18.0))
                        .py(px(13.0))
                        .border_b_1()
                        .border_color(theme::hairline())
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme::text())
                                .child(title.to_string()),
                        )
                        .child(
                            div()
                                .id("prompt-close-x")
                                .size(px(24.0))
                                .rounded_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .hover(|s| s.bg(theme::glass_hover_pill()))
                                .on_click(move |_, _, cx| {
                                    close_x_entity.update(cx, |workspace, cx| {
                                        workspace.prompt = None;
                                        cx.notify();
                                    });
                                })
                                .child(
                                    svg()
                                        .path(icons::CLOSE)
                                        .w(px(12.0))
                                        .h(px(12.0))
                                        .text_color(theme::text_muted()),
                                ),
                        ),
                )
                .child(
                    div()
                        .p(px(16.0))
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(input_frame(input, None, true))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(theme::text_faint())
                                .child(tr("enter to confirm · esc to cancel")),
                        ),
                )
                .child(
                    div()
                        .px(px(16.0))
                        .py(px(11.0))
                        .rounded_b(px(17.0))
                        .border_t_1()
                        .border_color(theme::hairline())
                        .bg(theme::surface_1())
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(8.0))
                        .child(action_button(
                            "prompt-cancel-btn",
                            tr("Cancel"),
                            ButtonTone::Secondary,
                            move |_, cx| {
                                cancel_entity.update(cx, |workspace, cx| {
                                    workspace.prompt = None;
                                    cx.notify();
                                });
                            },
                        ))
                        .child(action_button(
                            "prompt-confirm-btn",
                            tr("Confirm"),
                            ButtonTone::Primary,
                            move |_, cx| {
                                let text = confirm_input.read(cx).content().to_string();
                                confirm_entity.update(cx, |workspace, cx| {
                                    workspace.commit_prompt(text, cx);
                                });
                            },
                        )),
                ),
        )
        .into_any_element()
}

/// Label for the toolbar remote badge: the bucket name for S3 connections
/// (falling back to `"S3"` if the connection or bucket isn't known), and the
/// uppercase protocol scheme for other remote backends. Local URIs get none.
fn remote_badge_label(uri: &VfsUri, connections: &[SavedConnection]) -> Option<String> {
    if uri.scheme.is_local() {
        return None;
    }
    if uri.scheme == ProtocolScheme::S3
        && let Some(id) = uri.connection_id.as_deref()
        && let Some(connection) = connections.iter().find(|c| remote::uri_id(c) == id)
        && let Some(bucket) = connections::bucket(&connection.config)
    {
        return Some(bucket);
    }
    Some(uri.scheme.as_str().to_uppercase())
}

/// Build the workspace entity.
pub fn new_workspace(persist: Persist, startup: SavedStartup, cx: &mut App) -> Entity<Workspace> {
    let _ = ui_kit::ButtonTone::Secondary;
    cx.new(|cx| Workspace::new(persist, startup, cx))
}

/// Kept so the module compiles if mouse handlers are added later.
fn _unused(_: MouseButton, _: &mut Window, _: &mut App, _: &Subscription) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(id: i64, kind: &str, name: &str, config: &str) -> SavedConnection {
        SavedConnection {
            id,
            kind: kind.to_string(),
            name: name.to_string(),
            config: config.to_string(),
            created_at: 0,
        }
    }

    #[test]
    fn local_uri_has_no_remote_badge() {
        let uri = VfsUri::local("/tmp/demo");
        assert_eq!(remote_badge_label(&uri, &[]), None);
    }

    #[test]
    fn s3_remote_badge_uses_bucket_name_of_matching_connection() {
        let connections = vec![
            saved(1, "s3", "AWS", r#"{"bucket":"other-bucket"}"#),
            saved(7, "s3", "华为云 Obs", r#"{"bucket":"matpool-assets"}"#),
        ];
        let root = VfsUri::remote(ProtocolScheme::S3, "7", "/");
        let nested = VfsUri::remote(ProtocolScheme::S3, "7", "/attachments");
        assert_eq!(
            remote_badge_label(&root, &connections).as_deref(),
            Some("matpool-assets")
        );
        assert_eq!(
            remote_badge_label(&nested, &connections).as_deref(),
            Some("matpool-assets")
        );
    }

    #[test]
    fn s3_remote_badge_falls_back_to_scheme_when_connection_or_bucket_missing() {
        let missing_bucket = vec![saved(7, "s3", "Broken", r#"{"region":"us-east-1"}"#)];
        let uri = VfsUri::remote(ProtocolScheme::S3, "7", "/");
        assert_eq!(remote_badge_label(&uri, &[]).as_deref(), Some("S3"));
        assert_eq!(
            remote_badge_label(&uri, &missing_bucket).as_deref(),
            Some("S3")
        );
    }

    #[test]
    fn non_s3_remote_badge_keeps_uppercase_scheme() {
        let connections = vec![saved(
            3,
            "ssh",
            "Prod",
            r#"{"host":"example.com","user":"deploy"}"#,
        )];
        let sftp = VfsUri::remote(ProtocolScheme::Sftp, "3", "/var/log");
        let webdav = VfsUri::remote(ProtocolScheme::WebDav, "4", "/docs");
        assert_eq!(remote_badge_label(&sftp, &connections).as_deref(), Some("SFTP"));
        assert_eq!(
            remote_badge_label(&webdav, &connections).as_deref(),
            Some("WEBDAV")
        );
    }
}
