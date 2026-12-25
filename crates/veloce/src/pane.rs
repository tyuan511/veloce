//! One pane: a directory listing with its own tabs, history, selection, filter
//! and scroll state, plus all of its rendering.
//!
//! Panes are independent — that is what makes dual-pane usable — so each owns its
//! own cancellation tokens and text inputs. The workspace owns the shared services
//! (task manager, provider) and routes actions to whichever pane has focus.

mod views;

use crate::i18n::{tr, trf};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable, Hsla, MouseButton,
    Subscription, UniformListScrollHandle, Window, div, img, prelude::*, px, svg, uniform_list,
};
use vfs_core::{
    FileEntry, FileKind, Filter, LocalProvider, ProviderRegistry, SortKey, SortSpec, VfsProvider,
    VfsUri,
    archive::{
        self, ArchiveKind, CommandSpec, CompressFormat, compress_archive_path, compress_command,
        extract_command, extract_dir_path,
    },
    entry::{format_relative, format_size},
    ops::{TaskManager, shortcut_path},
};

use crate::{
    clipboard::PasteOp,
    file_icons,
    history::History,
    icons,
    listing::{Listing, MarqueeMode, cycle_index, index_after_close},
    persist::{Persist, folder_key},
    settings::AppSettings,
    text_input::{TextInput, TextInputEvent},
    theme,
    view::{
        GridMove, ICON_CELL_H, MARQUEE_DRAG_THRESHOLD, RectF, ViewMode, grid_move, grid_rows,
        marquee_auto_scroll_delta, marquee_exceeds_threshold, marquee_hits_icons,
        marquee_hits_list, min_content_width,
    },
};

/// Icon / size / time column widths, shared by the header and every row so they
/// cannot drift apart.
pub const ICON_WIDTH: f32 = 22.0;
pub const SIZE_WIDTH: f32 = 84.0;
pub const TIME_WIDTH: f32 = 128.0;
pub const KIND_WIDTH: f32 = 112.0;

/// Rows moved by a page-down / page-up.
const PAGE_ROWS: isize = 15;

/// Which pane has focus; determines where keyboard actions land.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneSide {
    Left,
    Right,
}

impl PaneSide {
    pub fn other(self) -> Self {
        match self {
            PaneSide::Left => PaneSide::Right,
            PaneSide::Right => PaneSide::Left,
        }
    }

    pub fn index(self) -> u8 {
        match self {
            PaneSide::Left => 0,
            PaneSide::Right => 1,
        }
    }
}

/// One tab inside a pane.
pub struct Tab {
    pub uri: VfsUri,
    pub title: String,
    pub history: History<VfsUri>,
}

/// What the icon view knows about one file's thumbnail.
#[derive(Clone)]
pub struct ThumbEntry {
    /// The file version this answer is for; a changed file is asked again.
    pub stamp: crate::thumbs::Stamp,
    pub state: ThumbState,
}

#[derive(Clone)]
pub enum ThumbState {
    Pending,
    Ready(Arc<gpui::Image>),
    /// No thumbnail could be made: keep the ordinary icon.
    Unavailable,
}

/// Shared services the panes borrow.
#[derive(Clone)]
pub struct Services {
    /// The local provider, for the parts of the UI that only ever touch the disk.
    pub provider: Arc<dyn VfsProvider>,
    /// Every mounted backend, local and remote; remote connections are added as the
    /// user connects to them.
    pub registry: Arc<RwLock<ProviderRegistry>>,
    pub tasks: Arc<TaskManager>,
    /// Saved per-folder views, and the queue for writing new ones.
    pub persist: Persist,
    /// Stale-while-revalidate cache for remote directory listings.
    pub remote_cache: Arc<vfs_core::remote_cache::RemoteDirCache>,
    /// Cached recursive directory sizes keyed by `(path, mtime)`.
    pub dir_sizes: Arc<vfs_core::dir_size::DirSizeCache>,
}

impl Services {
    /// The backend that serves `uri`, or why there is none (not connected yet).
    pub fn provider_for(&self, uri: &VfsUri) -> vfs_core::Result<Arc<dyn VfsProvider>> {
        match self.registry.read() {
            Ok(registry) => registry.for_uri(uri),
            Err(_) => Err(vfs_core::Error::Other(
                "provider registry is poisoned".into(),
            )),
        }
    }

    pub fn new(persist: Persist) -> Self {
        Self {
            provider: Arc::new(LocalProvider::new()),
            registry: Arc::new(RwLock::new(ProviderRegistry::with_local())),
            tasks: Arc::new(TaskManager::with_defaults()),
            persist,
            remote_cache: Arc::new(vfs_core::remote_cache::RemoteDirCache::default()),
            dir_sizes: Arc::new(vfs_core::dir_size::DirSizeCache::default()),
        }
    }
}

/// A single write to a remote backend.
enum RemoteWrite {
    CreateDir(VfsUri),
    CreateFile(VfsUri),
    Rename { from: VfsUri, to: VfsUri },
}

/// Events a pane emits so the workspace can react.
#[derive(Debug, Clone)]
pub enum PaneEvent {
    /// The listing changed (status bar, other pane).
    ListingChanged,
    /// The user asked to open something with the OS.
    OpenExternally(VfsUri),
    /// The user asked to reveal something in a terminal (`⌘⇧O`, milestone 2).
    #[allow(dead_code)]
    OpenTerminal(PathBuf),
    /// Right-click: `on_entry` says whether a row (vs. empty space) was hit.
    ContextMenu {
        position: gpui::Point<gpui::Pixels>,
        on_entry: bool,
    },
    /// A background operation failed; the workspace shows it as a banner.
    Notice(String),
    /// The pane moved to a folder (not emitted for Back/Forward replays of a
    /// reload, only for real changes of folder).
    /// Tabs were opened, closed, switched or pointed elsewhere.
    TabsChanged,
    /// The cursor moved (by key or click), so the preview must follow.
    SelectionChanged,
    /// User dropped items onto a row/folder/pane; workspace handles conflicts,
    /// undo recording, and task-panel reveal uniformly.
    DropOps(Vec<PasteOp>),
}

/// Active Finder-style rubber-band selection drag inside a pane.
struct MarqueeState {
    /// Drag origin in scrollable content coordinates (relative to the list viewport).
    anchor_content: (f32, f32),
    /// Current pointer in scrollable content coordinates.
    current_content: (f32, f32),
    /// Last pointer in window coordinates, kept for edge auto-scrolling.
    last_window_pos: (f32, f32),
    /// Entry indices selected before the drag began (used by Shift / Command drag).
    base_selected: Vec<usize>,
    mode: MarqueeMode,
    /// Becomes true once the pointer clears `MARQUEE_DRAG_THRESHOLD`.
    active: bool,
}

/// Jump targets for `gg` / `G`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JumpTarget {
    Top,
    Bottom,
}

pub struct Pane {
    pub side: PaneSide,
    pub tabs: Vec<Tab>,
    pub active_tab: usize,
    /// Sorted entries, filter view, selection and cursor — all pure logic.
    pub listing: Listing,
    pub sort: SortSpec,
    pub filter: Filter,
    pub filter_active: bool,
    pub view: ViewMode,
    /// Width the workspace grants this pane; drives the icon grid's column count.
    pub avail_width: f32,
    /// Name the folder in the status bar (set when two panes are showing).
    pub show_folder_name: bool,
    pub grid_cols: usize,
    /// Side-column folder contents (columns view), loaded lazily.
    pub columns: HashMap<PathBuf, Arc<Vec<FileEntry>>>,
    /// Thumbnails for the icon view, generated lazily for visible files.
    pub thumbs: HashMap<VfsUri, ThumbEntry>,
    thumbs_in_flight: usize,
    /// Rendered icons of `.app` entries; `None` while generating or when it failed.
    app_icons: HashMap<PathBuf, Option<PathBuf>>,
    app_icon_queue: Vec<PathBuf>,
    app_icons_busy: bool,
    columns_loading: HashSet<PathBuf>,
    column_scrolls: HashMap<PathBuf, UniformListScrollHandle>,
    columns_scrolled: HashSet<PathBuf>,
    /// Files cut to the clipboard (local or remote); drawn dimmed until pasted.
    pub cut_uris: Vec<VfsUri>,
    pub preview_open: bool,
    pub scroll: UniformListScrollHandle,
    pub services: Services,
    pub focus_handle: FocusHandle,
    pub loading: bool,
    /// True while a remote SWR cache hit is being revalidated in the background.
    pub revalidating: bool,
    pub error: Option<String>,
    pub filter_input: Entity<TextInput>,
    pub listed_from: Option<VfsUri>,
    pub status: String,
    /// Cancel token of the in-flight listing; flipping it abandons the stream.
    listing_token: Arc<AtomicBool>,
    /// Timestamp of the last `g`, for the `gg` chord.
    last_g: Option<Instant>,
    /// Directory to put the cursor on once the next listing lands (set by `h`).
    pending_focus: Option<VfsUri>,
    /// Active rubber-band drag selection, if the user is dragging on blank space.
    marquee: Option<MarqueeState>,
    /// Spring-loaded folder hover state: `(target_dir, generation)`.
    spring_folder: Option<(VfsUri, u64)>,
    spring_gen: u64,
    /// Git status for the current local directory (if inside a Git repository).
    pub git_status: Option<vfs_core::git::GitDirStatus>,
    git_gen: u64,
    /// Computed recursive folder sizes for subdirectories in the current view.
    pub dir_sizes: HashMap<PathBuf, u64>,
    dir_size_cancel: Arc<AtomicBool>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PaneEvent> for Pane {}

impl Focusable for Pane {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Pane {
    pub fn new(side: PaneSide, uri: VfsUri, services: Services, cx: &mut Context<Self>) -> Self {
        let filter_input = cx.new(|cx| TextInput::new(tr("Filter this folder…"), cx));

        let subscriptions = vec![cx.subscribe(
            &filter_input,
            |pane, _, event: &TextInputEvent, cx| match event {
                TextInputEvent::Change(text) => pane.set_filter_query(text.clone(), cx),
                TextInputEvent::Submit(_) => {
                    // Enter in the filter keeps the filtered list, closes the caret.
                    cx.notify();
                }
                TextInputEvent::Cancel => pane.stop_filter(cx),
            },
        )];

        let title = uri.file_name().to_string();
        Self {
            side,
            tabs: vec![Tab {
                history: History::new(uri.clone()),
                uri: uri.clone(),
                title,
            }],
            active_tab: 0,
            listing: Listing::new(),
            sort: SortSpec::default(),
            filter: Filter::new(),
            filter_active: false,
            view: ViewMode::default(),
            avail_width: 800.0,
            show_folder_name: false,
            grid_cols: 1,
            columns: HashMap::new(),
            thumbs: HashMap::new(),
            thumbs_in_flight: 0,
            app_icons: HashMap::new(),
            app_icon_queue: Vec::new(),
            app_icons_busy: false,
            columns_loading: HashSet::new(),
            column_scrolls: HashMap::new(),
            columns_scrolled: HashSet::new(),
            cut_uris: Vec::new(),
            preview_open: false,
            scroll: UniformListScrollHandle::new(),
            services,
            focus_handle: cx.focus_handle(),
            loading: false,
            revalidating: false,
            error: None,
            filter_input,
            listed_from: None,
            status: String::new(),
            listing_token: Arc::new(AtomicBool::new(false)),
            last_g: None,
            pending_focus: None,
            marquee: None,
            spring_folder: None,
            spring_gen: 0,
            git_status: None,
            git_gen: 0,
            dir_sizes: HashMap::new(),
            dir_size_cancel: Arc::new(AtomicBool::new(false)),
            _subscriptions: subscriptions,
        }
    }

    pub fn current_uri(&self) -> VfsUri {
        self.tabs[self.active_tab].uri.clone()
    }

    pub fn cursor_entry(&self) -> Option<&FileEntry> {
        self.listing.cursor_entry()
    }

    /// Selected entries, falling back to the cursor entry.
    pub fn selection_or_cursor(&self) -> Vec<FileEntry> {
        self.listing.selection_or_cursor()
    }

    // ---- listing ----------------------------------------------------------

    /// Stream the current directory in. Local listings paint from the first
    /// chunk; remote listings paint instantaneously from the SWR cache when
    /// available and revalidate silently in the background (with one auto-retry
    /// on transient network failure).
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.marquee = None;
        let uri = self.current_uri();
        self.listed_from = Some(uri.clone());

        // Abandon the previous stream, git probe, and folder size scan.
        self.listing_token.store(true, Ordering::Relaxed);
        let token = Arc::new(AtomicBool::new(false));
        self.listing_token = token.clone();
        self.dir_size_cancel.store(true, Ordering::Relaxed);
        self.dir_sizes.clear();
        self.refresh_git_status(&uri, cx);

        self.error = None;
        let is_remote = !uri.scheme.is_local();
        let cached = if is_remote {
            self.services.remote_cache.get(&uri)
        } else {
            None
        };

        let mut painted_from_cache = false;
        if let Some(hit) = cached {
            self.listing.clear();
            self.listing
                .extend_entries(hit.entries, &self.sort, &mut self.filter);
            self.recompute_visible();
            self.loading = false;
            self.revalidating = true;
            painted_from_cache = true;
            self.refresh_status();
            cx.emit(PaneEvent::ListingChanged);
            cx.notify();
        } else {
            self.loading = true;
            self.revalidating = false;
            // Drop the previous directory's rows immediately: an empty directory would
            // otherwise keep showing them, since no chunk ever arrives to clear them.
            self.listing.clear();
        }

        let provider = self.services.provider_for(&uri);
        let remote_cache = self.services.remote_cache.clone();
        let uri_for_cache = uri.clone();
        cx.spawn(async move |this, cx| {
            let mut listed = match &provider {
                Ok(provider) => provider.list_stream(&uri).await,
                Err(error) => Err(vfs_core::Error::Other(error.to_string())),
            };
            // Single silent retry on transient remote network errors.
            if listed.is_err() && is_remote && !token.load(Ordering::Relaxed) {
                cx.background_executor()
                    .timer(Duration::from_millis(350))
                    .await;
                if let Ok(provider) = &provider {
                    listed = provider.list_stream(&uri).await;
                }
            }
            let stream = match listed {
                Ok(stream) => stream,
                Err(error) => {
                    let message = error.to_string();
                    this.update(cx, |pane, cx| {
                        if token.load(Ordering::Relaxed) {
                            return;
                        }
                        pane.loading = false;
                        pane.revalidating = false;
                        if !painted_from_cache {
                            pane.error = Some(message);
                            pane.listing.clear();
                        } else {
                            cx.emit(PaneEvent::Notice(message));
                        }
                        pane.refresh_status();
                        cx.emit(PaneEvent::ListingChanged);
                        cx.notify();
                    })
                    .ok();
                    return;
                }
            };

            use futures::StreamExt as _;
            let mut stream = stream;
            let mut first = true;
            let mut collected: Vec<FileEntry> = Vec::new();
            while let Some(chunk) = stream.next().await {
                if token.load(Ordering::Relaxed) {
                    return;
                }
                match chunk {
                    Ok(chunk) => {
                        if is_remote {
                            collected.extend(chunk.iter().cloned());
                        }
                        // When already showing a cached snapshot, buffer until
                        // stream completion to swap atomically without flicker.
                        if painted_from_cache {
                            continue;
                        }
                        let first_chunk = first;
                        first = false;
                        this.update(cx, |pane, cx| {
                            if first_chunk {
                                pane.listing.clear();
                            }
                            pane.listing
                                .extend_entries(chunk, &pane.sort, &mut pane.filter);
                            if first_chunk {
                                pane.loading = false;
                                pane.refresh_status();
                                cx.emit(PaneEvent::ListingChanged);
                            }
                            cx.notify();
                        })
                        .ok();
                    }
                    Err(error) => {
                        let message = error.to_string();
                        this.update(cx, |pane, cx| {
                            pane.loading = false;
                            pane.revalidating = false;
                            if !painted_from_cache {
                                pane.error = Some(message);
                            } else {
                                cx.emit(PaneEvent::Notice(message));
                            }
                            pane.refresh_status();
                            cx.emit(PaneEvent::ListingChanged);
                            cx.notify();
                        })
                        .ok();
                        return;
                    }
                }
            }

            if is_remote {
                remote_cache.put(uri_for_cache, collected.clone());
            }

            this.update(cx, |pane, cx| {
                if token.load(Ordering::Relaxed) {
                    return;
                }
                if painted_from_cache {
                    let prev_cursor_uri = pane.cursor_entry().map(|e| e.uri.clone());
                    pane.listing.clear();
                    pane.listing
                        .extend_entries(collected, &pane.sort, &mut pane.filter);
                    if let Some(prev) = prev_cursor_uri {
                        pane.listing.focus_uri(&prev);
                    }
                }
                pane.loading = false;
                pane.revalidating = false;
                pane.recompute_visible();
                // `h` remembers which folder it came from; restore the cursor onto it.
                if let Some(target) = pane.pending_focus.take() {
                    pane.listing.focus_uri(&target);
                }
                pane.refresh_status();
                cx.emit(PaneEvent::ListingChanged);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Re-apply sort and filter, keeping the cursor inside bounds.
    pub fn recompute_visible(&mut self) {
        self.listing.resync(&self.sort, &mut self.filter);
    }

    pub fn refresh_status(&mut self) {
        self.status = match self.error.as_ref() {
            Some(error) => error.clone(),
            None => self.listing.status(),
        };
    }

    // ---- navigation -------------------------------------------------------

    /// Go to `uri`, recording the visit so Back can return here.
    pub fn navigate_to(&mut self, uri: VfsUri, cx: &mut Context<Self>) {
        self.tabs[self.active_tab].history.push(uri.clone());
        self.show_uri(uri, cx);
    }

    /// Go to the folder containing `path` and put the cursor on it.
    pub fn reveal_file(&mut self, path: &std::path::Path, cx: &mut Context<Self>) {
        let Some(parent) = path.parent() else {
            return;
        };
        let target = VfsUri::local(path);
        let parent = VfsUri::local(parent);
        if self.current_uri() == parent {
            if let Some(position) = self.listing.position_of(&target) {
                self.set_cursor_position(position, false, cx);
            }
            return;
        }
        self.navigate_to(parent, cx);
        // Applied when the new listing lands.
        self.pending_focus = Some(target);
    }

    pub fn can_go_back(&self) -> bool {
        self.tabs[self.active_tab].history.can_go_back()
    }

    pub fn can_go_forward(&self) -> bool {
        self.tabs[self.active_tab].history.can_go_forward()
    }

    pub fn go_back(&mut self, cx: &mut Context<Self>) {
        if let Some(uri) = self.tabs[self.active_tab].history.back() {
            self.show_uri(uri, cx);
        }
    }

    pub fn go_forward(&mut self, cx: &mut Context<Self>) {
        if let Some(uri) = self.tabs[self.active_tab].history.forward() {
            self.show_uri(uri, cx);
        }
    }

    /// The view and sort saved for this folder (or Finder's default for one never
    /// customised).
    fn apply_folder_prefs(&mut self, uri: &VfsUri) {
        let (view, sort) = self.services.persist.folder_view(&folder_key(uri));
        self.view = view;
        self.sort = sort;
        self.recompute_visible();
        self.scroll = UniformListScrollHandle::new();
    }

    /// Save the current view and sort as this folder's.
    fn remember_folder_prefs(&mut self, cx: &mut Context<Self>) {
        let key = folder_key(&self.current_uri());
        self.services
            .persist
            .remember_folder(cx, &key, self.view, self.sort);
    }

    /// Local paths of the open tabs and the active index, for the saved session.
    pub fn tab_paths(&self) -> (Vec<String>, usize) {
        let mut paths = Vec::new();
        let mut active = 0;
        for (index, tab) in self.tabs.iter().enumerate() {
            if let Some(path) = tab.uri.as_local_path() {
                if index == self.active_tab {
                    active = paths.len();
                }
                paths.push(path.to_string_lossy().into_owned());
            }
        }
        (paths, active)
    }

    /// Replace the tabs with a restored session. Call before the first `reload`.
    pub fn restore_tabs(&mut self, uris: Vec<VfsUri>, active: usize) {
        if uris.is_empty() {
            // Nothing saved, but the starting folder may have its own view.
            let uri = self.current_uri();
            self.apply_folder_prefs(&uri);
            return;
        }
        self.tabs = uris
            .into_iter()
            .map(|uri| Tab {
                title: uri.file_name().to_string(),
                history: History::new(uri.clone()),
                uri,
            })
            .collect();
        self.active_tab = active.min(self.tabs.len() - 1);
        let uri = self.current_uri();
        self.apply_folder_prefs(&uri);
    }

    /// Show a folder without touching the history (Back/Forward and `navigate_to`
    /// both end here).
    fn show_uri(&mut self, uri: VfsUri, cx: &mut Context<Self>) {
        self.marquee = None;
        self.apply_folder_prefs(&uri);
        self.tabs[self.active_tab].uri = uri.clone();
        self.tabs[self.active_tab].title = uri.file_name().to_string();
        self.listing.clear_selection();
        self.filter.clear();
        self.filter_active = false;
        self.filter_input.update(cx, |input, cx| input.clear(cx));
        self.scroll = UniformListScrollHandle::new();
        self.reload(cx);
        cx.emit(PaneEvent::TabsChanged);
    }

    pub fn set_cursor_position(&mut self, position: usize, extend: bool, cx: &mut Context<Self>) {
        self.marquee = None;
        self.listing.set_cursor(position, extend);
        self.refresh_status();
        cx.emit(PaneEvent::SelectionChanged);
        cx.notify();
    }

    /// Finder-style `⌘ + Click` toggle of one visible item.
    pub fn toggle_selection_position(&mut self, position: usize, cx: &mut Context<Self>) {
        self.marquee = None;
        self.listing.toggle_position(position);
        self.refresh_status();
        cx.emit(PaneEvent::SelectionChanged);
        cx.notify();
    }

    // ---- rubber-band / marquee drag selection ------------------------------

    /// Whether a blank-space marquee drag is currently in progress.
    pub fn is_marquee_active(&self) -> bool {
        self.marquee.is_some()
    }

    fn scroll_viewport(&self) -> Option<(RectF, (f32, f32))> {
        let state = self.scroll.0.borrow();
        let bounds = state.base_handle.bounds();
        let w = f32::from(bounds.size.width);
        let h = f32::from(bounds.size.height);
        if w <= 0.0 || h <= 0.0 {
            return None;
        }
        let left = f32::from(bounds.origin.x);
        let top = f32::from(bounds.origin.y);
        let offset = state.base_handle.offset();
        Some((
            RectF {
                left,
                top,
                right: left + w,
                bottom: top + h,
            },
            (f32::from(offset.x), f32::from(offset.y)),
        ))
    }

    fn content_height(&self) -> f32 {
        match self.view {
            ViewMode::Icons => {
                grid_rows(self.listing.len(), self.grid_cols.max(1)) as f32 * ICON_CELL_H
            }
            ViewMode::List => self.listing.len() as f32 * theme::row_height(),
            ViewMode::Columns => self.listing.len() as f32 * 27.0,
        }
    }

    /// Start tracking a blank-space press for Finder-style rubber-band selection.
    pub fn begin_marquee(
        &mut self,
        position: gpui::Point<gpui::Pixels>,
        modifiers: gpui::Modifiers,
        cx: &mut Context<Self>,
    ) {
        let mode = if modifiers.platform {
            MarqueeMode::Toggle
        } else if modifiers.shift {
            MarqueeMode::Add
        } else {
            MarqueeMode::Replace
        };
        let mut base_selected = self.listing.selected.clone();
        if base_selected.is_empty()
            && let Some(cursor_pos) = self.listing.visible_cursor()
            && let Some(&entry_idx) = self.listing.visible.get(cursor_pos)
        {
            base_selected.push(entry_idx);
        }
        if mode == MarqueeMode::Replace {
            self.listing.deselect_all();
            self.refresh_status();
        }
        cx.emit(PaneEvent::SelectionChanged);

        if self.listing.is_empty() {
            self.marquee = None;
            cx.notify();
            return;
        }
        let Some((bounds, (sx, sy))) = self.scroll_viewport() else {
            self.marquee = None;
            cx.notify();
            return;
        };
        let wx = f32::from(position.x);
        let wy = f32::from(position.y);
        let anchor_content = (wx - bounds.left - sx, wy - bounds.top - sy);
        self.marquee = Some(MarqueeState {
            anchor_content,
            current_content: anchor_content,
            last_window_pos: (wx, wy),
            base_selected,
            mode,
            active: false,
        });

        // Edge auto-scroll loop: runs only while `self.marquee` is `Some`.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
                let keep_going = this
                    .update(cx, |pane, cx| pane.tick_marquee_scroll(cx))
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();

        cx.notify();
    }

    /// Update an in-progress marquee drag from a window-level pointer move.
    pub fn update_marquee(
        &mut self,
        position: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(marquee) = self.marquee.as_mut() else {
            return;
        };
        marquee.last_window_pos = (f32::from(position.x), f32::from(position.y));
        self.refresh_marquee_selection(cx);
    }

    fn refresh_marquee_selection(&mut self, cx: &mut Context<Self>) {
        let Some((bounds, (sx, sy))) = self.scroll_viewport() else {
            return;
        };
        let (rect, base_selected, mode) = {
            let Some(m) = self.marquee.as_mut() else {
                return;
            };
            m.current_content = (
                m.last_window_pos.0 - bounds.left - sx,
                m.last_window_pos.1 - bounds.top - sy,
            );
            if !m.active
                && marquee_exceeds_threshold(
                    m.anchor_content,
                    m.current_content,
                    MARQUEE_DRAG_THRESHOLD,
                )
            {
                m.active = true;
            }
            if !m.active {
                return;
            }
            (
                RectF::from_points(m.anchor_content, m.current_content),
                m.base_selected.clone(),
                m.mode,
            )
        };

        let hits = match self.view {
            ViewMode::Icons => marquee_hits_icons(rect, self.listing.len(), self.grid_cols),
            ViewMode::List => {
                marquee_hits_list(rect, self.listing.len(), theme::row_height(), bounds.width())
            }
            ViewMode::Columns => {
                marquee_hits_list(rect, self.listing.len(), 27.0, bounds.width())
            }
        };
        self.listing.apply_marquee(&hits, &base_selected, mode);
        self.refresh_status();
        cx.emit(PaneEvent::SelectionChanged);
        cx.notify();
    }

    fn tick_marquee_scroll(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(m) = self.marquee.as_ref() else {
            return false;
        };
        if !m.active {
            return true;
        }
        let last_y = m.last_window_pos.1;
        let Some((bounds, (sx, sy))) = self.scroll_viewport() else {
            return true;
        };
        let delta = marquee_auto_scroll_delta(last_y - bounds.top, bounds.height());
        if delta != 0.0 {
            let min_y = -(self.content_height() - bounds.height()).max(0.0);
            let new_y = (sy + delta).clamp(min_y, 0.0);
            if (new_y - sy).abs() > 0.01 {
                self.scroll
                    .0
                    .borrow()
                    .base_handle
                    .set_offset(gpui::point(px(sx), px(new_y)));
                self.refresh_marquee_selection(cx);
            }
        }
        true
    }

    /// Finish or cancel an active marquee drag (on mouse up or focus loss).
    pub fn end_marquee(&mut self, cx: &mut Context<Self>) {
        if self.marquee.take().is_some() {
            cx.notify();
        }
    }

    /// Rubber-band overlay positioned inside the list/grid/column viewport.
    pub(super) fn render_marquee_overlay(&self, top_pad: f32) -> Option<AnyElement> {
        let m = self.marquee.as_ref().filter(|m| m.active)?;
        let (bounds, (sx, sy)) = self.scroll_viewport()?;
        let a = (m.anchor_content.0 + sx, m.anchor_content.1 + sy + top_pad);
        let b = (m.current_content.0 + sx, m.current_content.1 + sy + top_pad);
        let clip_bounds = RectF {
            left: 0.0,
            top: 0.0,
            right: bounds.width(),
            bottom: bounds.height() + top_pad,
        };
        let clipped = RectF::from_points(a, b).clip(clip_bounds)?;
        Some(
            div()
                .absolute()
                .left(px(clipped.left))
                .top(px(clipped.top))
                .w(px(clipped.width()))
                .h(px(clipped.height()))
                .rounded(px(2.0))
                .bg(theme::marquee_fill())
                .border_1()
                .border_color(theme::marquee_border())
                .into_any_element(),
        )
    }

    /// Keep the cursor visible. The icon grid scrolls by row, not by item.
    pub fn scroll_to_cursor(&self) {
        let position = self.listing.cursor;
        let row = match self.view {
            ViewMode::Icons => position / self.grid_cols.max(1),
            _ => position,
        };
        self.scroll
            .scroll_to_item(row, gpui::ScrollStrategy::Center);
    }

    /// Up/Down: one row in lists and columns, one grid row in the icon view.
    pub fn move_vertical(&mut self, down: bool, cx: &mut Context<Self>) {
        if self.view != ViewMode::Icons {
            self.move_cursor(if down { 1 } else { -1 }, false, cx);
            return;
        }
        let direction = if down { GridMove::Down } else { GridMove::Up };
        self.move_grid(direction, cx);
    }

    fn move_grid(&mut self, direction: GridMove, cx: &mut Context<Self>) {
        let target = grid_move(
            self.listing.cursor,
            self.listing.len(),
            self.grid_cols,
            direction,
        );
        self.listing.set_cursor(target, false);
        self.scroll_to_cursor();
        self.refresh_status();
        cx.emit(PaneEvent::SelectionChanged);
        cx.notify();
    }

    pub fn set_view(&mut self, view: ViewMode, cx: &mut Context<Self>) {
        if self.view == view {
            return;
        }
        self.marquee = None;
        self.view = view;
        self.scroll = UniformListScrollHandle::new();
        self.scroll_to_cursor();
        self.remember_folder_prefs(cx);
        cx.notify();
    }

    /// Show or hide dot-files in every view of this pane.
    pub fn set_show_hidden(&mut self, show: bool, cx: &mut Context<Self>) {
        if self.listing.show_hidden == show {
            return;
        }
        self.listing.show_hidden = show;
        self.recompute_visible();
        self.invalidate_columns();
        self.refresh_status();
        cx.emit(PaneEvent::ListingChanged);
        cx.notify();
    }

    pub fn set_sort(&mut self, sort: SortSpec, cx: &mut Context<Self>) {
        self.sort = sort;
        self.recompute_visible();
        self.invalidate_columns();
        self.remember_folder_prefs(cx);
        cx.notify();
    }

    /// Refresh lightweight Git branch & entry badges off the UI thread for local folders.
    fn refresh_git_status(&mut self, uri: &VfsUri, cx: &mut Context<Self>) {
        self.git_gen = self.git_gen.wrapping_add(1);
        let gen_id = self.git_gen;
        let Some(local_dir) = uri.as_local_path() else {
            self.git_status = None;
            return;
        };
        cx.spawn(async move |this, cx| {
            let status = cx
                .background_executor()
                .spawn(async move { vfs_core::git::inspect_git_dir(&local_dir) })
                .await;
            this.update(cx, |pane, cx| {
                if pane.git_gen == gen_id {
                    pane.git_status = status;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Asynchronously compute recursive sizes for every local subfolder in the
    /// current listing, painting incremental results and proportional row bars.
    pub fn calculate_folder_sizes(&mut self, cx: &mut Context<Self>) {
        self.dir_size_cancel.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        self.dir_size_cancel = cancel.clone();

        let folders: Vec<(PathBuf, Option<std::time::SystemTime>)> = self
            .listing
            .entries
            .iter()
            .filter(|e| e.is_dir() && !is_app(e))
            .filter_map(|e| e.uri.as_local_path().map(|p| (p, e.modified)))
            .collect();
        if folders.is_empty() {
            return;
        }
        let cache = self.services.dir_sizes.clone();
        cx.spawn(async move |this, cx| {
            for (path, mtime) in folders {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let cached = cache.get(&path, mtime);
                let bytes = match cached {
                    Some(stats) => Some(stats.bytes),
                    None => {
                        let scan_path = path.clone();
                        let scan_cancel = cancel.clone();
                        let stats = cx
                            .background_executor()
                            .spawn(async move {
                                vfs_core::dir_size::compute_dir_size(&scan_path, &scan_cancel)
                            })
                            .await;
                        if let Some(s) = stats {
                            cache.insert(path.clone(), mtime, s);
                            Some(s.bytes)
                        } else {
                            None
                        }
                    }
                };
                if let Some(bytes) = bytes {
                    let ok = this
                        .update(cx, |pane, cx| {
                            if !cancel.load(Ordering::Relaxed) {
                                pane.dir_sizes.insert(path, bytes);
                                cx.notify();
                            }
                        })
                        .is_ok();
                    if !ok {
                        break;
                    }
                }
            }
        })
        .detach();
    }

    /// Re-read the folder and drop cached side columns and SWR remote cache.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.services.remote_cache.invalidate(&self.current_uri());
        self.invalidate_columns();
        self.reload(cx);
    }

    /// Left/right in the icon grid move one item; everywhere else they navigate.
    pub fn move_horizontal(&mut self, forward: bool, cx: &mut Context<Self>) {
        match self.view {
            ViewMode::Icons => self.move_grid(
                if forward {
                    GridMove::Right
                } else {
                    GridMove::Left
                },
                cx,
            ),
            _ if forward => self.activate_cursor(cx),
            _ => self.go_parent(cx),
        }
    }

    pub fn move_cursor(&mut self, delta: isize, extend: bool, cx: &mut Context<Self>) {
        self.listing.move_cursor(delta, extend);
        self.scroll_to_cursor();
        self.refresh_status();
        cx.emit(PaneEvent::SelectionChanged);
        cx.notify();
    }

    pub fn move_page(&mut self, down: bool, cx: &mut Context<Self>) {
        self.move_cursor(if down { PAGE_ROWS } else { -PAGE_ROWS }, false, cx);
    }

    pub fn jump_to(&mut self, target: JumpTarget, cx: &mut Context<Self>) {
        self.listing.jump(target);
        self.scroll_to_cursor();
        self.refresh_status();
        cx.emit(PaneEvent::SelectionChanged);
        cx.notify();
    }

    /// Handle the `g` prefix so `gg` jumps to the top like Vim.
    pub fn maybe_jump_top(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let repeated = self
            .last_g
            .is_some_and(|at| now.duration_since(at) < Duration::from_millis(600));
        if repeated {
            self.last_g = None;
            self.jump_to(JumpTarget::Top, cx);
        } else {
            self.last_g = Some(now);
        }
    }

    /// Visual-mode style: move the cursor one row and grow the selection.
    ///
    /// The cursor row is always part of the selection (arrow keys select), so a
    /// plain "toggle" would deselect the row you are looking at. Extending is the
    /// behaviour a keyboard user actually wants from `shift-j`.
    pub fn extend_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.listing.extend_selection(delta);
        self.scroll_to_cursor();
        self.refresh_status();
        cx.emit(PaneEvent::SelectionChanged);
        cx.notify();
    }

    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        self.listing.select_all();
        self.refresh_status();
        cx.notify();
    }

    pub fn clear_selection(&mut self, cx: &mut Context<Self>) {
        self.marquee = None;
        if self.filter_active {
            self.stop_filter(cx);
            return;
        }
        self.listing.clear_selection();
        self.refresh_status();
        cx.notify();
    }

    /// Enter / `l`: descend into directories, ask the OS to open files.
    pub fn activate_cursor(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.cursor_entry().cloned() else {
            return;
        };
        // Finder launches a bundle instead of entering it.
        if entry.is_dir() && !is_app(&entry) {
            self.navigate_to(entry.uri.clone(), cx);
        } else {
            cx.emit(PaneEvent::OpenExternally(entry.uri));
        }
    }

    /// Finder's "Show Package Contents": enter an application bundle as a folder.
    pub fn show_package_contents(&mut self, cx: &mut Context<Self>) {
        if let Some(entry) = self.cursor_entry().cloned()
            && entry.is_dir()
        {
            self.navigate_to(entry.uri, cx);
        }
    }

    /// Go up one level, then put the cursor back on the folder we came from so
    /// `h` followed by `l` returns exactly where you were.
    pub fn go_parent(&mut self, cx: &mut Context<Self>) {
        let current = self.current_uri();
        let Some(parent) = current.parent() else {
            return;
        };
        self.navigate_to(parent, cx);
        self.pending_focus = Some(current);
    }

    // ---- filtering --------------------------------------------------------

    pub fn start_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter_active = true;
        self.filter.clear();
        self.filter_input.update(cx, |input, cx| input.clear(cx));
        self.recompute_visible();
        self.refresh_status();
        let handle = self.filter_input.read(cx).focus_handle(cx);
        window.focus(&handle);
        cx.notify();
    }

    pub fn stop_filter(&mut self, cx: &mut Context<Self>) {
        self.filter_active = false;
        self.filter.clear();
        self.filter_input.update(cx, |input, cx| input.clear(cx));
        self.recompute_visible();
        self.refresh_status();
        cx.notify();
    }

    pub fn set_filter_query(&mut self, query: impl Into<String>, cx: &mut Context<Self>) {
        if self.filter.set_query(query) {
            self.listing.cursor = 0;
            self.recompute_visible();
            self.refresh_status();
            cx.notify();
        }
    }

    // ---- sorting ----------------------------------------------------------

    pub fn cycle_sort(&mut self, cx: &mut Context<Self>) {
        self.set_sort(self.sort.toggle(self.sort.key.next()), cx);
    }

    pub fn sort_by(&mut self, key: SortKey, cx: &mut Context<Self>) {
        self.set_sort(self.sort.toggle(key), cx);
    }

    // ---- preview ----------------------------------------------------------

    pub fn toggle_preview(&mut self, cx: &mut Context<Self>) {
        self.preview_open = !self.preview_open;
        cx.notify();
    }

    // ---- file operations --------------------------------------------------

    pub fn copy_selection_to(&mut self, target_dir: &VfsUri, cx: &mut Context<Self>) {
        self.transfer_selection(target_dir, false, cx);
        cx.notify();
    }

    pub fn move_selection_to(&mut self, target_dir: &VfsUri, cx: &mut Context<Self>) {
        self.transfer_selection(target_dir, true, cx);
        self.listing.clear_selection();
    }

    /// Copy or move the selection into `target_dir`. Two local ends use the native
    /// file tasks (which keep modification times); anything involving a remote
    /// connection goes through the cross-protocol transfer.
    fn transfer_selection(
        &mut self,
        target_dir: &VfsUri,
        remove_source: bool,
        cx: &mut Context<Self>,
    ) {
        let policy = cx.global::<AppSettings>().on_conflict.policy();
        for entry in self.selection_or_cursor() {
            let to = target_dir.join(&entry.name);
            match (entry.uri.as_local_path(), to.as_local_path()) {
                (Some(from), Some(to)) if remove_source => {
                    self.services.tasks.move_path(from, to, policy);
                }
                (Some(from), Some(to)) => {
                    self.services.tasks.copy(from, to, policy);
                }
                _ => {
                    self.services.tasks.transfer(
                        entry.uri.clone(),
                        to,
                        self.services.registry.clone(),
                        policy,
                        remove_source,
                    );
                }
            }
        }
        self.reload_when_idle(cx);
    }

    /// Send the selection to the OS trash: recoverable, never a hard delete.
    ///
    /// Rows disappear immediately (optimistic UI) and the listing is re-read once
    /// the trash task actually completes, so the two never disagree.
    pub fn trash_selection(&mut self, cx: &mut Context<Self>) {
        let mut remote_skipped = false;
        for entry in self.selection_or_cursor() {
            match entry.uri.as_local_path() {
                Some(path) => {
                    self.services.tasks.trash(path);
                }
                None => remote_skipped = true,
            }
        }
        if remote_skipped {
            // A server has no Trash. Remote items are only ever deleted through
            // `delete_remote`, after the workspace has asked for confirmation.
            cx.emit(PaneEvent::Notice(
                tr("Remote items cannot be moved to the Trash, so they were not deleted")
                    .to_string(),
            ));
        }
        let targets: Vec<String> = self
            .selection_or_cursor()
            .into_iter()
            .filter(|entry| entry.uri.scheme.is_local())
            .map(|entry| entry.id())
            .collect();
        let remaining: Vec<FileEntry> = self
            .listing
            .entries
            .iter()
            .filter(|entry| !targets.contains(&entry.id()))
            .cloned()
            .collect();
        self.listing.clear_selection();
        self.listing
            .set_entries(remaining, &self.sort, &mut self.filter);
        self.refresh_status();
        self.reload_when_idle(cx);
        cx.notify();
    }

    /// Permanently delete remote items. The one hard-delete path in the app: there
    /// is no Trash on a server, so the caller must have confirmed already.
    pub fn delete_remote(&mut self, uris: Vec<VfsUri>, cx: &mut Context<Self>) {
        let targets: Vec<String> = uris.iter().map(ToString::to_string).collect();
        let remaining: Vec<FileEntry> = self
            .listing
            .entries
            .iter()
            .filter(|entry| !targets.contains(&entry.uri.to_string()))
            .cloned()
            .collect();
        self.listing.clear_selection();
        self.listing
            .set_entries(remaining, &self.sort, &mut self.filter);
        self.refresh_status();
        let services = self.services.clone();
        cx.spawn(async move |this, cx| {
            let mut failures = Vec::new();
            for uri in uris {
                let result = match services.provider_for(&uri) {
                    Ok(provider) => provider.delete(&uri, true).await,
                    Err(error) => Err(error),
                };
                if let Err(error) = result {
                    failures.push(error.to_string());
                }
            }
            this.update(cx, |pane, cx| {
                if !failures.is_empty() {
                    cx.emit(PaneEvent::Notice(failures.join("; ")));
                }
                // Re-read either way, so a failed delete brings the row back.
                pane.reload(cx);
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Re-read the directory once every queued transfer has finished.
    ///
    /// The task manager is fire-and-forget, so without this the listing would show
    /// pre-operation state until some unrelated event refreshed it.
    pub fn reload_when_idle(&mut self, cx: &mut Context<Self>) {
        let tasks = self.services.tasks.clone();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(40))
                    .await;
                let idle = tasks.active_count() == 0;
                if idle {
                    break;
                }
            }
            this.update(cx, |pane, cx| pane.refresh(cx)).ok();
        })
        .detach();
    }

    pub fn create_dir(&mut self, name: &str, cx: &mut Context<Self>) {
        let dir = self.current_uri();
        let Some(path) = dir.as_local_path() else {
            self.remote_write(RemoteWrite::CreateDir(dir.join(name)), cx);
            return;
        };
        self.services.tasks.create_dir(path.join(name));
        self.reload_when_idle(cx);
    }

    pub fn create_file(&mut self, name: &str, cx: &mut Context<Self>) {
        let dir = self.current_uri();
        let Some(path) = dir.as_local_path() else {
            self.remote_write(RemoteWrite::CreateFile(dir.join(name)), cx);
            return;
        };
        self.services.tasks.create_file(path.join(name));
        self.reload_when_idle(cx);
    }

    pub fn rename_cursor(&mut self, new_name: &str, cx: &mut Context<Self>) {
        let Some(entry) = self.cursor_entry().cloned() else {
            return;
        };
        let Some(path) = entry.uri.as_local_path() else {
            if let Some(parent) = entry.uri.parent() {
                let to = parent.join(new_name);
                self.remote_write(
                    RemoteWrite::Rename {
                        from: entry.uri,
                        to,
                    },
                    cx,
                );
            }
            return;
        };
        let Some(parent) = path.parent().map(|parent| parent.to_path_buf()) else {
            return;
        };
        self.services.tasks.rename(path, parent.join(new_name));
        self.reload_when_idle(cx);
    }

    /// Run one small write against a remote backend, then re-read the listing.
    /// These are single requests, so they run inline on the async executor instead
    /// of going through the transfer queue.
    fn remote_write(&mut self, write: RemoteWrite, cx: &mut Context<Self>) {
        let uri = match &write {
            RemoteWrite::CreateDir(uri) | RemoteWrite::CreateFile(uri) => uri.clone(),
            RemoteWrite::Rename { from, .. } => from.clone(),
        };
        let provider = match self.services.provider_for(&uri) {
            Ok(provider) => provider,
            Err(error) => {
                cx.emit(PaneEvent::Notice(error.to_string()));
                return;
            }
        };
        cx.spawn(async move |this, cx| {
            let result = match write {
                RemoteWrite::CreateDir(uri) => provider.create_dir(&uri).await,
                RemoteWrite::CreateFile(uri) => {
                    provider
                        .write_stream(
                            &uri,
                            futures::StreamExt::boxed(futures::stream::empty()),
                            Some(0),
                            None,
                        )
                        .await
                }
                RemoteWrite::Rename { from, to } => provider.rename(&from, &to).await,
            };
            this.update(cx, |pane, cx| {
                if let Err(error) = result {
                    cx.emit(PaneEvent::Notice(error.to_string()));
                }
                pane.reload(cx);
            })
            .ok();
        })
        .detach();
    }

    // ---- context-menu operations -------------------------------------------

    /// Right-click bookkeeping: a click inside the selection keeps it (so the menu
    /// acts on all of it); a click elsewhere selects just that row, like Finder.
    pub fn context_click(
        &mut self,
        row: Option<usize>,
        position: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        match row {
            Some(row) => {
                let inside = self
                    .listing
                    .visible
                    .get(row)
                    .is_some_and(|index| self.listing.selected.contains(index));
                if inside {
                    self.listing.cursor = row;
                    self.listing.cursor_hidden = false;
                } else {
                    self.listing.set_cursor(row, false);
                }
            }
            None => self.listing.clear_selection(),
        }
        cx.emit(PaneEvent::ContextMenu {
            position,
            on_entry: row.is_some(),
        });
        cx.emit(PaneEvent::ListingChanged);
        cx.notify();
    }

    /// Local paths of the selection (or cursor entry).
    pub fn selection_paths(&self) -> Vec<PathBuf> {
        self.selection_or_cursor()
            .iter()
            .filter_map(|entry| entry.uri.as_local_path())
            .collect()
    }

    /// `Open`: one entry behaves like Enter; several open every file (folders
    /// cannot all be entered at once, so they are skipped).
    pub fn open_selection(&mut self, cx: &mut Context<Self>) {
        let entries = self.selection_or_cursor();
        if entries.len() <= 1 {
            self.activate_cursor(cx);
            return;
        }
        for entry in entries
            .into_iter()
            .filter(|entry| !entry.is_dir() || is_app(entry))
        {
            cx.emit(PaneEvent::OpenExternally(entry.uri));
        }
    }

    pub fn open_in_new_tab(&mut self, uri: VfsUri, cx: &mut Context<Self>) {
        self.new_tab(cx);
        self.navigate_to(uri, cx);
    }

    /// Build the drag payload for `position`: drags the whole selection when the
    /// dragged row is already selected, or just that item otherwise.
    pub fn drag_payload_for(&self, position: usize) -> Option<crate::drag::DragPayload> {
        let index = *self.listing.visible.get(position)?;
        let entry = self.listing.entries.get(index)?;
        if self.listing.selected.contains(&index) && self.listing.selected.len() > 1 {
            let uris: Vec<VfsUri> = self
                .selection_or_cursor()
                .into_iter()
                .map(|e| e.uri)
                .collect();
            Some(crate::drag::DragPayload::new(uris, false))
        } else {
            Some(crate::drag::DragPayload::new(
                vec![entry.uri.clone()],
                entry.is_dir(),
            ))
        }
    }

    /// Arm a Finder-style spring-loaded folder timer (600 ms). If the user keeps
    /// hovering over `folder` during a drag, the pane navigates inside it.
    pub fn schedule_spring_folder(&mut self, folder: VfsUri, cx: &mut Context<Self>) {
        if self
            .spring_folder
            .as_ref()
            .is_some_and(|(uri, _)| uri == &folder)
        {
            return;
        }
        self.spring_gen = self.spring_gen.wrapping_add(1);
        let gen_id = self.spring_gen;
        self.spring_folder = Some((folder.clone(), gen_id));
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(600))
                .await;
            this.update(cx, |pane, cx| {
                let still_armed = pane
                    .spring_folder
                    .as_ref()
                    .is_some_and(|(uri, g)| *g == gen_id && uri == &folder);
                if still_armed && cx.has_active_drag() {
                    pane.spring_folder = None;
                    pane.navigate_to(folder, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn cancel_spring_folder(&mut self) {
        self.spring_folder = None;
        self.spring_gen = self.spring_gen.wrapping_add(1);
    }

    /// Execute an internal drag-and-drop into `target_dir` by emitting planned
    /// operations to the workspace (which handles conflicts, undo, and tasks).
    pub fn apply_drop(
        &mut self,
        uris: &[VfsUri],
        target_dir: &VfsUri,
        alt_held: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        self.cancel_spring_folder();
        let ops = crate::drag::plan_drop(uris, target_dir, alt_held);
        if ops.is_empty() {
            return false;
        }
        cx.emit(PaneEvent::DropOps(ops));
        true
    }

    /// Execute a drop of external OS files (from Finder / desktop / browser)
    /// into `target_dir` (local copy or remote upload) via the workspace.
    pub fn apply_external_drop(
        &mut self,
        paths: &[PathBuf],
        target_dir: &VfsUri,
        cx: &mut Context<Self>,
    ) -> bool {
        self.cancel_spring_folder();
        let uris: Vec<VfsUri> = paths.iter().map(VfsUri::local).collect();
        // External drops always copy so dragging from Finder/Desktop never
        // unexpectedly removes the user's originals.
        let ops = crate::drag::plan_drop(&uris, target_dir, true);
        if ops.is_empty() {
            return false;
        }
        cx.emit(PaneEvent::DropOps(ops));
        true
    }

    /// Run already-resolved operations from the interactive conflict modal, each
    /// with its chosen conflict policy.
    pub fn apply_resolved_ops(
        &mut self,
        ops: Vec<crate::conflict::ResolvedOp>,
        cx: &mut Context<Self>,
    ) {
        for resolved in ops {
            let policy = resolved.policy;
            match resolved.op {
                PasteOp::Copy { from, to } => {
                    if let (Some(src), Some(dst)) = (from.as_local_path(), to.as_local_path()) {
                        self.services.tasks.copy(src, dst, policy);
                    } else {
                        self.services.tasks.transfer(
                            from,
                            to,
                            self.services.registry.clone(),
                            policy,
                            false,
                        );
                    }
                }
                PasteOp::Move { from, to } => {
                    if let (Some(src), Some(dst)) = (from.as_local_path(), to.as_local_path()) {
                        self.services.tasks.move_path(src, dst, policy);
                    } else {
                        self.services.tasks.transfer(
                            from,
                            to,
                            self.services.registry.clone(),
                            policy,
                            true,
                        );
                    }
                }
            }
        }
        self.reload_when_idle(cx);
    }

    /// Run a planned paste across local and/or remote backends. What happens to a
    /// name that already exists comes from Settings (keep both by default, so
    /// nothing is silently overwritten).
    pub fn apply_paste(&mut self, ops: Vec<PasteOp>, cx: &mut Context<Self>) {
        let policy = cx.global::<AppSettings>().on_conflict.policy();
        let mut any_remote = false;
        for op in ops {
            match op {
                PasteOp::Copy { from, to } => {
                    if let (Some(src), Some(dst)) = (from.as_local_path(), to.as_local_path()) {
                        self.services.tasks.copy(src, dst, policy);
                    } else {
                        any_remote = true;
                        self.services.tasks.transfer(
                            from,
                            to,
                            self.services.registry.clone(),
                            policy,
                            false,
                        );
                    }
                }
                PasteOp::Move { from, to } => {
                    if let (Some(src), Some(dst)) = (from.as_local_path(), to.as_local_path()) {
                        self.services.tasks.move_path(src, dst, policy);
                    } else {
                        any_remote = true;
                        self.services.tasks.transfer(
                            from,
                            to,
                            self.services.registry.clone(),
                            policy,
                            true,
                        );
                    }
                }
            }
        }
        let _ = any_remote;
        self.reload_when_idle(cx);
    }

    /// Save raw PNG bytes from the system pasteboard as a timestamped screenshot
    /// file in `dir` (works for both local folders and remote SFTP/S3/WebDAV).
    pub fn paste_image_png(&mut self, dir: VfsUri, png: Vec<u8>, cx: &mut Context<Self>) {
        let filename = crate::pasteboard::screenshot_filename(chrono::Local::now());
        if let Some(local_dir) = dir.as_local_path() {
            cx.spawn(async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let target = crate::pasteboard::unique_path_in_dir(&local_dir, &filename);
                        std::fs::write(&target, &png).map_err(|error| {
                            format!("Cannot save image {}: {error}", target.display())
                        })?;
                        Ok::<_, String>(target)
                    })
                    .await;
                this.update(cx, |pane, cx| match result {
                    Ok(saved) => {
                        pane.pending_focus = Some(VfsUri::local(&saved));
                        pane.reload(cx);
                    }
                    Err(message) => cx.emit(PaneEvent::Notice(message)),
                })
                .ok();
            })
            .detach();
            return;
        }

        let target = dir.join(&filename);
        let provider = match self.services.provider_for(&target) {
            Ok(provider) => provider,
            Err(error) => {
                cx.emit(PaneEvent::Notice(error.to_string()));
                return;
            }
        };
        let target_clone = target.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let len = png.len() as u64;
                    let stream = Box::pin(futures::stream::once(async move {
                        Ok(bytes::Bytes::from(png))
                    }));
                    provider
                        .write_stream(&target_clone, stream, Some(len), None)
                        .await
                        .map_err(|error| error.to_string())
                })
                .await;
            this.update(cx, |pane, cx| match result {
                Ok(()) => {
                    pane.pending_focus = Some(target);
                    pane.reload(cx);
                }
                Err(message) => cx.emit(PaneEvent::Notice(message)),
            })
            .ok();
        })
        .detach();
    }

    /// Which URIs to draw dimmed (files waiting to be moved by a Paste).
    pub fn set_cut_uris(&mut self, uris: Vec<VfsUri>, cx: &mut Context<Self>) {
        if self.cut_uris != uris {
            self.cut_uris = uris;
            cx.notify();
        }
    }

    /// `Create shortcut`: a symlink named `name - Shortcut`. Off the UI thread
    /// like every other filesystem write.
    pub fn shortcut_selection(&mut self, cx: &mut Context<Self>) {
        let pairs: Vec<(PathBuf, PathBuf)> = self
            .selection_paths()
            .into_iter()
            .map(|from| {
                let to = shortcut_path(&from);
                (from, to)
            })
            .collect();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    for (from, to) in pairs {
                        std::os::unix::fs::symlink(&from, &to).map_err(|error| {
                            trf(
                                "Cannot create a shortcut to {}: {}",
                                &[&from.display().to_string(), &error.to_string()],
                            )
                        })?;
                    }
                    Ok::<(), String>(())
                })
                .await;
            this.update(cx, |pane, cx| {
                if let Err(message) = result {
                    cx.emit(PaneEvent::Notice(message));
                }
                pane.reload(cx);
            })
            .ok();
        })
        .detach();
    }

    /// `Compress to ...`: an archive next to the first item, written by the
    /// system tools so symlinks and permissions survive.
    pub fn compress_selection(&mut self, format: CompressFormat, cx: &mut Context<Self>) {
        let sources = self.selection_paths();
        let Some(archive) = compress_archive_path(&sources, format) else {
            return;
        };
        let names: Vec<std::ffi::OsString> = sources
            .iter()
            .filter_map(|source| source.file_name().map(|name| name.to_os_string()))
            .collect();
        let spec = compress_command(format, &archive, &names);
        self.run_archive_job(
            spec,
            None,
            trf("Compress to {} failed", &[&format.label()]),
            cx,
        );
    }

    /// `Extract Here` / `Extract to "name/"`: unpack the cursor's archive.
    pub fn extract_selection(&mut self, here: bool, cx: &mut Context<Self>) {
        let Some(archive) = self
            .cursor_entry()
            .and_then(|entry| entry.uri.as_local_path())
        else {
            return;
        };
        let Some(kind) = archive
            .file_name()
            .and_then(|name| ArchiveKind::detect(&name.to_string_lossy()))
        else {
            cx.emit(PaneEvent::Notice(
                tr("This is not a supported archive").into(),
            ));
            return;
        };
        let dest = if here {
            archive.parent().map(|parent| parent.to_path_buf())
        } else {
            extract_dir_path(&archive)
        };
        let Some(dest) = dest else {
            return;
        };
        let spec = extract_command(kind, &archive, &dest);
        self.run_archive_job(spec, Some(dest), tr("Extract failed").to_string(), cx);
    }

    /// Run an archive tool off the UI thread; failures surface as a banner and the
    /// listing refreshes either way.
    fn run_archive_job(
        &mut self,
        spec: CommandSpec,
        create_dir: Option<PathBuf>,
        failure: String,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    if let Some(dir) = create_dir {
                        std::fs::create_dir_all(&dir).map_err(|error| {
                            trf(
                                "Cannot create {}: {}",
                                &[&dir.display().to_string(), &error.to_string()],
                            )
                        })?;
                    }
                    archive::run(&spec)
                })
                .await;
            this.update(cx, |pane, cx| {
                if let Err(message) = result {
                    cx.emit(PaneEvent::Notice(format!("{failure}: {message}")));
                }
                pane.refresh(cx);
            })
            .ok();
        })
        .detach();
    }

    // ---- tabs -------------------------------------------------------------

    pub fn new_tab(&mut self, cx: &mut Context<Self>) {
        let uri = self.current_uri();
        let title = uri.file_name().to_string();
        self.tabs.push(Tab {
            history: History::new(uri.clone()),
            uri,
            title,
        });
        self.active_tab = self.tabs.len() - 1;
        self.reload(cx);
        cx.emit(PaneEvent::TabsChanged);
        cx.notify();
    }

    pub fn close_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.tabs.len() <= 1 {
            return;
        }
        let len = self.tabs.len();
        self.active_tab = index_after_close(self.active_tab, index, len);
        self.tabs.remove(index);
        self.listing.clear_selection();
        self.reload(cx);
        cx.emit(PaneEvent::TabsChanged);
        cx.notify();
    }

    pub fn select_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.tabs.len() || index == self.active_tab {
            return;
        }
        self.active_tab = index;
        self.listing.clear_selection();
        self.reload(cx);
        cx.emit(PaneEvent::TabsChanged);
        cx.notify();
    }

    pub fn cycle_tab(&mut self, forward: bool, cx: &mut Context<Self>) {
        if self.tabs.len() < 2 {
            return;
        }
        let next = cycle_index(self.active_tab, self.tabs.len(), forward);
        self.select_tab(next, cx);
    }
}

// ---------------------------------------------------------------------------
// rendering
// ---------------------------------------------------------------------------

impl Pane {
    pub fn render_pane(
        &mut self,
        focused: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Finder only shows the tab strip once there is more than one tab.
        let tabs = (self.tabs.len() > 1).then(|| self.render_tabs(focused, cx));
        let filter_bar = self.filter_active.then(|| self.render_filter_bar(cx));
        let header = (self.view == ViewMode::List).then(|| self.render_header(cx));
        let body = self.render_body(focused, cx);
        let status = self.render_status(self.show_folder_name);
        let entity = cx.entity();
        let blank_entity = entity.clone();
        let drop_internal = entity.clone();
        let drop_external = entity.clone();
        let current_dir = self.current_uri();
        let current_dir_ext = current_dir.clone();
        let body_area = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .drag_over::<gpui::ExternalPaths>(|style, _, _, _| {
                style
                    .bg(theme::accent_soft())
                    .border_1()
                    .border_color(theme::accent())
            })
            .on_drop(move |payload: &crate::drag::DragPayload, window, cx| {
                let alt = window.modifiers().alt;
                let dir = current_dir.clone();
                drop_internal.update(cx, |pane, cx| {
                    pane.apply_drop(&payload.uris, &dir, alt, cx);
                });
            })
            .on_drop(move |external: &gpui::ExternalPaths, _, cx| {
                let dir = current_dir_ext.clone();
                drop_external.update(cx, |pane, cx| {
                    pane.apply_external_drop(external.paths(), &dir, cx);
                });
            })
            // Rows and icon hit targets stop propagation of left presses, so only
            // blank space reaches here and starts a rubber-band selection drag.
            .on_mouse_down(MouseButton::Left, move |event, _, cx| {
                let at = event.position;
                let mods = event.modifiers;
                blank_entity.update(cx, |pane, cx| pane.begin_marquee(at, mods, cx));
            })
            .on_mouse_down(MouseButton::Right, move |event, _, cx| {
                let at = event.position;
                entity.update(cx, |pane, cx| pane.context_click(None, at, cx));
            })
            .child(body);

        // Header and rows share one sideways-scrolling area with a minimum width:
        // in a narrow pane the list scrolls instead of its columns overlapping.
        let data_columns = TIME_WIDTH + SIZE_WIDTH + KIND_WIDTH;
        let content: AnyElement = match min_content_width(self.view, data_columns) {
            Some(min) => div()
                .id(gpui::ElementId::Name(
                    format!("pane{}-hscroll", self.side.index()).into(),
                ))
                // A flex column so the content below can take the remaining height
                // with `flex_1` (a percentage height would not resolve inside a
                // scrolling element).
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .overflow_x_scroll()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .min_w(px(min))
                        .children(header)
                        .child(body_area),
                )
                .into_any_element(),
            None => div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .children(header)
                .child(body_area)
                .into_any_element(),
        };

        let revalidating_bar = self.revalidating.then(|| {
            div()
                .h(px(2.0))
                .w_full()
                .flex_shrink_0()
                .bg(theme::accent_soft())
                .child(div().h_full().w(gpui::relative(0.45)).bg(theme::accent()))
        });
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .children(tabs)
            .children(revalidating_bar)
            .children(filter_bar)
            .child(content)
            .child(status)
            .into_any_element()
    }

    fn render_tabs(&self, focused: bool, cx: &mut Context<Self>) -> AnyElement {
        let count = self.tabs.len();
        let is_dark = theme::is_dark();
        let mut rail = div()
            .flex()
            .flex_row()
            .flex_1()
            .min_w_0()
            .items_center()
            .h(px(28.0))
            .p(px(2.0))
            .gap(px(2.0))
            .rounded_full()
            .bg(theme::glass_capsule_bg())
            .border_1()
            .border_color(theme::glass_rim());

        for (index, tab) in self.tabs.iter().enumerate() {
            let active = index == self.active_tab;
            let title = tab.title.clone();
            let entity = cx.entity();
            let tab_group: gpui::SharedString =
                format!("pane{}-tab-grp-{index}", self.side.index()).into();
            let mut chip = div()
                .id(gpui::ElementId::Name(
                    format!("pane{}-tab{index}", self.side.index()).into(),
                ))
                .group(tab_group.clone())
                .flex()
                .flex_row()
                .flex_1()
                .min_w(px(84.0))
                .max_w(px(210.0))
                .items_center()
                .justify_between()
                .gap(px(5.0))
                .h_full()
                .pl(px(10.0))
                .pr(px(6.0))
                .rounded_full()
                .border_1()
                .cursor_pointer()
                .when(active, |this| {
                    this.bg(theme::glass_active_pill())
                        .border_color(theme::glass_rim_strong())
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
                .on_click(move |_, _, cx| {
                    entity.update(cx, |pane, cx| pane.select_tab(index, cx));
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(5.5))
                        .child(
                            svg()
                                .path(icons::FOLDER)
                                .w(px(12.5))
                                .h(px(12.5))
                                .flex_shrink_0()
                                .text_color(if active && focused {
                                    theme::accent()
                                } else {
                                    theme::text_faint()
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .truncate()
                                .min_w_0()
                                .child(title),
                        ),
                );

            if count > 1 {
                let entity = cx.entity();
                chip = chip.child(
                    div()
                        .id(gpui::ElementId::Name(
                            format!("pane{}-tab{index}-close", self.side.index()).into(),
                        ))
                        .flex()
                        .items_center()
                        .justify_center()
                        .flex_shrink_0()
                        .size(px(16.))
                        .rounded_full()
                        .opacity(if active { 0.8 } else { 0.0 })
                        .group_hover(tab_group, |s| s.opacity(1.0))
                        .hover(|this| this.bg(theme::glass_hover_pill()))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            entity.update(cx, |pane, cx| pane.close_tab(index, cx));
                        })
                        .child(
                            svg()
                                .path(icons::CLOSE)
                                .w(px(9.))
                                .h(px(9.))
                                .text_color(theme::text_muted()),
                        ),
                );
            }
            rail = rail.child(chip);
        }

        let entity = cx.entity();
        div()
            .flex()
            .flex_row()
            .items_center()
            .h(px(38.0))
            .flex_shrink_0()
            .gap(px(6.0))
            .px(px(8.0))
            .border_b_1()
            .border_color(theme::hairline())
            .child(rail)
            .child(
                div()
                    .id(gpui::ElementId::Name(
                        format!("pane{}-newtab", self.side.index()).into(),
                    ))
                    .flex()
                    .items_center()
                    .justify_center()
                    .flex_shrink_0()
                    .size(px(28.))
                    .rounded_full()
                    .bg(theme::glass_capsule_bg())
                    .border_1()
                    .border_color(theme::glass_rim())
                    .cursor_pointer()
                    .hover(|this| {
                        this.bg(theme::glass_hover_pill())
                            .border_color(theme::glass_rim_strong())
                    })
                    .on_click(move |_, _, cx| {
                        entity.update(cx, |pane, cx| pane.new_tab(cx));
                    })
                    .child(
                        svg()
                            .path(icons::PLUS)
                            .w(px(12.))
                            .h(px(12.))
                            .text_color(theme::text_muted()),
                    ),
            )
            .into_any_element()
    }

    fn render_filter_bar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let matched = self.listing.len();
        let total = self.listing.shown_total();
        let input = self.filter_input.clone();
        let entity = cx.entity();
        let close_entity = entity.clone();
        div()
            // 点到搜索条之外就收起，和 Esc 一样。
            .on_mouse_down_out(move |_, _, cx| {
                entity.update(cx, |pane, cx| pane.stop_filter(cx));
            })
            .flex()
            .flex_row()
            .items_center()
            .h(px(38.0))
            .flex_shrink_0()
            .px(px(10.0))
            .border_b_1()
            .border_color(theme::hairline())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h(px(26.0))
                    .px(px(10.0))
                    .rounded_full()
                    .bg(theme::glass_capsule_bg())
                    .border_1()
                    .border_color(theme::accent())
                    .flex()
                    .items_center()
                    .gap(px(7.0))
                    .child(
                        svg()
                            .path(icons::SEARCH)
                            .w(px(12.))
                            .h(px(12.))
                            .flex_shrink_0()
                            .text_color(theme::accent()),
                    )
                    .child(div().flex_1().min_w_0().child(input))
                    .child(crate::ui_kit::pill_badge(
                        format!("{matched}/{total}"),
                        theme::accent_soft(),
                        theme::accent(),
                    ))
                    .child(
                        div()
                            .id(gpui::ElementId::Name(
                                format!("pane{}-filter-close", self.side.index()).into(),
                            ))
                            .size(px(18.0))
                            .rounded_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(theme::glass_hover_pill()))
                            .on_click(move |_, _, cx| {
                                close_entity.update(cx, |pane, cx| pane.stop_filter(cx));
                            })
                            .child(
                                svg()
                                    .path(icons::CLOSE)
                                    .w(px(10.0))
                                    .h(px(10.0))
                                    .text_color(theme::text_muted()),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_header(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let sort = self.sort;
        let mut row = div()
            .flex()
            .flex_row()
            .items_center()
            .h(px(28.0))
            .flex_shrink_0()
            .px(px(6.0))
            .border_b_1()
            .border_color(theme::hairline())
            .child(div().w(px(ICON_WIDTH + 6.0)).flex_shrink_0());

        for (key, label, width) in [
            (SortKey::Name, tr("Name"), None),
            (SortKey::Modified, tr("Date Modified"), Some(TIME_WIDTH)),
            (SortKey::Size, tr("Size"), Some(SIZE_WIDTH)),
            (SortKey::Kind, tr("Kind"), Some(KIND_WIDTH)),
        ] {
            let active = sort.key == key;
            let arrow = if active {
                if sort.descending { " ↓" } else { " ↑" }
            } else {
                ""
            };
            let entity = cx.entity();
            row = row.child(
                div()
                    .id(gpui::ElementId::Name(
                        format!("hdr-{}-{label}", self.side.index()).into(),
                    ))
                    .flex()
                    .items_center()
                    .h_full()
                    .px(px(8.0))
                    .text_size(px(11.5))
                    .font_weight(if active {
                        gpui::FontWeight::SEMIBOLD
                    } else {
                        gpui::FontWeight::MEDIUM
                    })
                    .flex_shrink_0()
                    .cursor_pointer()
                    .when_some(width, |this, width| this.w(px(width)).justify_start())
                    .when(width.is_none(), |this| this.flex_1().min_w_0())
                    .text_color(if active {
                        theme::text()
                    } else {
                        theme::text_faint()
                    })
                    .hover(|this| this.text_color(theme::text()))
                    .on_click(move |_, _, cx| {
                        entity.update(cx, |pane, cx| pane.sort_by(key, cx));
                    })
                    .child(format!("{label}{arrow}")),
            );
        }
        row.into_any_element()
    }

    fn render_body(&mut self, focused: bool, cx: &mut Context<Self>) -> AnyElement {
        match self.view {
            ViewMode::List => self.render_list_body(focused, cx),
            ViewMode::Icons => self
                .state_message()
                .unwrap_or_else(|| self.render_icons_body(focused, cx)),
            ViewMode::Columns => self.render_columns_body(focused, cx),
        }
    }

    /// Error / loading / empty placeholder, if the listing has nothing to draw.
    fn state_message(&self) -> Option<AnyElement> {
        if let Some(error) = self.error.clone() {
            return Some(render_message(
                icons::CLOSE,
                tr("Cannot open this folder"),
                &error,
                theme::red(),
            ));
        }
        if self.loading && self.listing.entries.is_empty() {
            return Some(render_message(
                icons::FOLDER,
                tr("Loading…"),
                "",
                theme::text_muted(),
            ));
        }
        if self.listing.is_empty() {
            let (title, detail) = if self.filter.is_active() {
                (
                    tr("No matches").to_string(),
                    trf("Nothing here matches “{}”", &[self.filter.query()]),
                )
            } else {
                (tr("This folder is empty").to_string(), String::new())
            };
            return Some(render_message(
                icons::FOLDER,
                &title,
                &detail,
                theme::text_faint(),
            ));
        }
        None
    }

    fn render_list_body(&mut self, focused: bool, cx: &mut Context<Self>) -> AnyElement {
        if let Some(message) = self.state_message() {
            return message;
        }

        let count = self.listing.len();
        let entity = cx.entity();
        let selected = self.listing.selected.clone();
        let cursor = self.listing.visible_cursor();
        let marquee = self.render_marquee_overlay(4.0);
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            // A little air between the header and the first row.
            .pt(px(4.))
            .child(
                uniform_list(
                    gpui::ElementId::Name(format!("pane{}-list", self.side.index()).into()),
                    count,
                    cx.processor(move |pane, range: std::ops::Range<usize>, _window, cx| {
                        let mut rows: Vec<AnyElement> = Vec::with_capacity(range.len());
                        for position in range {
                            let Some(entry) = pane
                                .listing
                                .visible
                                .get(position)
                                .and_then(|index| pane.listing.entries.get(*index))
                                .cloned()
                            else {
                                continue;
                            };
                            let app_icon = pane.app_icon_for(&entry, cx);
                            let is_selected = pane
                                .listing
                                .visible
                                .get(position)
                                .is_some_and(|index| selected.contains(index));
                            let is_cursor = Some(position) == cursor;
                            let dimmed = !pane.cut_uris.is_empty()
                                && pane.cut_uris.contains(&entry.uri);
                            let git_state = pane
                                .git_status
                                .as_ref()
                                .and_then(|gs| gs.entries.get(&entry.name).copied());
                            let computed_dir_bytes = entry
                                .uri
                                .as_local_path()
                                .and_then(|p| pane.dir_sizes.get(&p).copied());
                            let max_dir_bytes = pane.dir_sizes.values().copied().max().unwrap_or(0);
                            let size_ratio = computed_dir_bytes
                                .map(|b| vfs_core::dir_size::size_bar_ratio(b, max_dir_bytes))
                                .unwrap_or(0.0);
                            let drag_payload = pane
                                .drag_payload_for(position)
                                .unwrap_or_else(|| {
                                    crate::drag::DragPayload::new(
                                        vec![entry.uri.clone()],
                                        entry.is_dir(),
                                    )
                                });
                            rows.push(render_row(
                                pane.side.index(),
                                position,
                                &entry,
                                app_icon,
                                is_selected || is_cursor,
                                focused,
                                dimmed,
                                git_state,
                                computed_dir_bytes,
                                size_ratio,
                                drag_payload,
                                entity.clone(),
                            ));
                        }
                        rows
                    }),
                )
                .track_scroll(self.scroll.clone())
                .h_full(),
            )
            .children(marquee)
            .into_any_element()
    }

    /// `show_folder`: name the folder too, since with two panes there is no other
    /// hint of which one this is.
    fn render_status(&self, show_folder: bool) -> AnyElement {
        let folder = self.current_uri().file_name().to_string();
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .gap(px(8.0))
            .h(px(theme::STATUS_HEIGHT))
            .flex_shrink_0()
            .px(px(12.0))
            .rounded_b(px(13.0))
            .bg(theme::surface_1())
            .border_t_1()
            .border_color(theme::hairline())
            .text_size(px(11.5))
            .text_color(theme::text_faint())
            .when(show_folder && !folder.is_empty(), |this| {
                this.child(
                    div()
                        .flex_shrink_0()
                        .px(px(7.0))
                        .py(px(1.0))
                        .rounded_full()
                        .bg(theme::glass_capsule_bg())
                        .border_1()
                        .border_color(theme::glass_rim())
                        .text_size(px(10.5))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(theme::text_muted())
                        .child(folder),
                )
            })
            .child(div().truncate().min_w_0().child(self.status.clone()))
            .when_some(self.git_status.as_ref(), |this, gs| {
                let branch = if gs.dirty_count > 0 {
                    format!("⎇ {} · {}", gs.branch, gs.dirty_count)
                } else {
                    format!("⎇ {}", gs.branch)
                };
                this.child(crate::ui_kit::pill_badge(
                    branch,
                    theme::glass_capsule_bg(),
                    if gs.dirty_count > 0 {
                        theme::amber()
                    } else {
                        theme::text_muted()
                    },
                ))
            })
            .when(self.filter.is_active(), |this| {
                this.child(crate::ui_kit::pill_badge(
                    trf("filter: {}", &[self.filter.query()]),
                    theme::accent_soft(),
                    theme::accent(),
                ))
            })
            .into_any_element()
    }
}

impl gpui::Render for Pane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        self.render_pane(true, window, cx)
    }
}

#[allow(clippy::too_many_arguments)]
fn render_row(
    side: u8,
    position: usize,
    entry: &FileEntry,
    app_icon: Option<PathBuf>,
    highlighted: bool,
    pane_focused: bool,
    dimmed: bool,
    git_state: Option<vfs_core::git::GitFileState>,
    computed_dir_bytes: Option<u64>,
    size_ratio: f32,
    drag_payload: crate::drag::DragPayload,
    entity: Entity<Pane>,
) -> AnyElement {
    let is_dir = entry.is_dir();
    let is_drop_folder = is_dir && !is_app(entry);
    let folder_uri = entry.uri.clone();
    let name = crate::open_with::display_name(&entry.name).to_string();
    let size = if is_dir && !is_app(entry) {
        computed_dir_bytes
            .map(format_size)
            .unwrap_or_else(|| "--".to_string())
    } else {
        format_size(entry.size)
    };
    let git_ignored = git_state == Some(vfs_core::git::GitFileState::Ignored);
    let git_dot_color = match git_state {
        Some(vfs_core::git::GitFileState::Modified) => Some(theme::amber()),
        Some(vfs_core::git::GitFileState::Added | vfs_core::git::GitFileState::Renamed) => {
            Some(theme::green())
        }
        Some(vfs_core::git::GitFileState::Untracked) => Some(theme::accent()),
        Some(vfs_core::git::GitFileState::Deleted | vfs_core::git::GitFileState::Conflicted) => {
            Some(theme::red())
        }
        _ => None,
    };
    let modified = format_relative(entry.modified);
    let kind = crate::info::kind_label(entry);
    let icon = bundle_icon(entry, app_icon, 16.0);

    // Finder semantics: Apple blue highlight in the active pane, soft glass neutral in the other.
    let on_accent = highlighted && pane_focused;
    let highlight = if pane_focused {
        theme::bg_selected()
    } else {
        theme::bg_selected_inactive()
    };
    let zebra = !highlighted && position % 2 == 1;

    let click_entity = entity.clone();
    let right_entity = entity.clone();
    let drop_entity = entity.clone();
    let ext_drop_entity = entity.clone();
    let spring_entity = entity;

    // Inset horizontal gutter so rows read as macOS rounded highlight bars.
    let mut row = div()
        .id(gpui::ElementId::Name(
            format!("{side}-row-{position}").into(),
        ))
        .relative()
        .flex()
        .flex_row()
        .items_center()
        .size_full()
        .px(px(4.0))
        .rounded(px(7.0))
        .overflow_hidden()
        .cursor_pointer()
        .when(dimmed, |this| this.opacity(0.5))
        .when(!dimmed && git_ignored && !highlighted, |this| {
            this.opacity(0.55)
        })
        .when(highlighted, |this| this.bg(highlight))
        .when(zebra, |this| this.bg(theme::zebra_row()))
        .when(on_accent, |this| this.text_color(gpui::white()))
        .when(!on_accent, |this| this.text_color(theme::text()))
        .hover(|this| {
            if highlighted {
                this
            } else {
                this.bg(theme::row_hover())
            }
        })
        .on_drag(drag_payload, |payload, _, _, cx| {
            cx.new(|_| crate::drag::DragBadge::new(payload.clone()))
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |event, _, cx| {
            let shift = event.modifiers().shift;
            let cmd = event.modifiers().platform;
            let double = event.click_count() >= 2;
            click_entity.update(cx, |pane, cx| {
                if cmd && !double {
                    pane.toggle_selection_position(position, cx);
                } else {
                    pane.set_cursor_position(position, shift, cx);
                    if double {
                        pane.activate_cursor(cx);
                    }
                }
            });
        })
        .on_mouse_down(MouseButton::Right, move |event, _, cx| {
            // The list background also listens for right-clicks; the row
            // owns this one.
            cx.stop_propagation();
            let at = event.position;
            right_entity.update(cx, |pane, cx| pane.context_click(Some(position), at, cx));
        });

    if is_drop_folder {
        let drop_uri = folder_uri.clone();
        let ext_uri = folder_uri.clone();
        let spring_uri = folder_uri;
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
            .on_drag_move::<crate::drag::DragPayload>(move |event, _, cx| {
                if event.bounds.contains(&event.event.position) {
                    let uri = spring_uri.clone();
                    spring_entity.update(cx, |pane, cx| pane.schedule_spring_folder(uri, cx));
                }
            })
            .on_drop(move |payload: &crate::drag::DragPayload, window, cx| {
                cx.stop_propagation();
                let alt = window.modifiers().alt;
                let dir = drop_uri.clone();
                drop_entity.update(cx, |pane, cx| {
                    pane.apply_drop(&payload.uris, &dir, alt, cx);
                });
            })
            .on_drop(move |external: &gpui::ExternalPaths, _, cx| {
                cx.stop_propagation();
                let dir = ext_uri.clone();
                ext_drop_entity.update(cx, |pane, cx| {
                    pane.apply_external_drop(external.paths(), &dir, cx);
                });
            });
    }

    div()
        .w_full()
        .h(px(theme::row_height()))
        .px(px(6.0))
        .child(
            row
                .when(size_ratio > 0.01 && !highlighted, |this| {
                    this.child(
                        div()
                            .absolute()
                            .left_0()
                            .top_0()
                            .bottom_0()
                            .w(gpui::relative(size_ratio))
                            .bg(theme::with_alpha(theme::accent(), 0.09)),
                    )
                })
                .child(
                    div()
                        .w(px(ICON_WIDTH))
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
                        .pl(px(6.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .min_w_0()
                                .text_size(px(13.0))
                                .when(on_accent, |d| d.font_weight(gpui::FontWeight::MEDIUM))
                                .truncate()
                                .child(name),
                        )
                        .when_some(git_dot_color, |this, color| {
                            this.child(
                                div()
                                    .size(px(5.5))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .bg(if on_accent { gpui::white() } else { color }),
                            )
                        }),
                )
                .child(
                    div()
                        .w(px(TIME_WIDTH))
                        .px(px(8.0))
                        .flex_shrink_0()
                        .text_size(px(11.5))
                        .when(!on_accent, |this| this.text_color(theme::text_muted()))
                        .when(on_accent, |this| {
                            this.text_color(theme::with_alpha(gpui::white(), 0.90))
                        })
                        .child(modified),
                )
                .child(
                    div()
                        .w(px(SIZE_WIDTH))
                        .px(px(8.0))
                        .flex_shrink_0()
                        .text_size(px(11.5))
                        .when(!on_accent, |this| this.text_color(theme::text_muted()))
                        .when(on_accent, |this| {
                            this.text_color(theme::with_alpha(gpui::white(), 0.90))
                        })
                        .child(size),
                )
                .child(
                    div()
                        .w(px(KIND_WIDTH))
                        .px(px(8.0))
                        .flex_shrink_0()
                        .truncate()
                        .text_size(px(11.5))
                        .when(!on_accent, |this| this.text_color(theme::text_muted()))
                        .when(on_accent, |this| {
                            this.text_color(theme::with_alpha(gpui::white(), 0.90))
                        })
                        .child(kind),
                ),
        )
        .into_any_element()
}

/// Whether `entry` is an application bundle: a directory Finder treats as a file.
pub(crate) fn is_app(entry: &FileEntry) -> bool {
    entry.is_dir() && crate::open_with::is_app_bundle(&entry.name)
}

/// The app's own icon when it has been rendered, the ordinary entry icon until then.
pub(crate) fn bundle_icon(entry: &FileEntry, app_icon: Option<PathBuf>, size: f32) -> AnyElement {
    match app_icon {
        Some(path) => img(path)
            .w(px(size))
            .h(px(size))
            .flex_shrink_0()
            .into_any_element(),
        None => entry_icon(entry, size),
    }
}

/// Full-colour Material icon for an entry. Symlinks keep the Lucide link glyph so
/// they stay recognisable whatever they point at.
pub(crate) fn entry_icon(entry: &FileEntry, size: f32) -> AnyElement {
    if entry.kind == FileKind::Symlink {
        return svg()
            .path(icons::LINK)
            .w(px(size))
            .h(px(size))
            .flex_shrink_0()
            .text_color(theme::purple())
            .into_any_element();
    }
    let id = if entry.is_dir() {
        file_icons::folder_icon_id(&entry.name, false)
    } else {
        file_icons::file_icon_id(&entry.name)
    };
    img(file_icons::asset_path(id, size))
        .w(px(size))
        .h(px(size))
        .flex_shrink_0()
        .into_any_element()
}

/// Centered message block: empty folder, load failure, loading.
fn render_message(icon: &'static str, title: &str, detail: &str, tint: Hsla) -> AnyElement {
    div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(10.0))
        .p_6()
        .child(
            div()
                .size(px(44.0))
                .rounded(px(12.0))
                .bg(theme::glass_capsule_bg())
                .border_1()
                .border_color(theme::glass_rim())
                .flex()
                .items_center()
                .justify_center()
                .child(svg().path(icon).w(px(20.)).h(px(20.)).text_color(tint)),
        )
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(theme::text_muted())
                .child(title.to_string()),
        )
        .when(!detail.is_empty(), |this| {
            this.child(
                div()
                    .text_size(px(11.5))
                    .max_w(px(320.))
                    .text_center()
                    .text_color(theme::text_faint())
                    .child(detail.to_string()),
            )
        })
        .into_any_element()
}
