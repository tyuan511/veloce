//! The icon grid and the column browser: the two Finder view modes besides the
//! list. They live beside `pane.rs` because they read the pane's private state.

use crate::i18n::tr;
use std::path::Path;

use gpui::{ClickEvent, Stateful};

use super::*;
use crate::{
    info::kind_label,
    pane::{ThumbEntry, ThumbState},
    settings::AppSettings,
    thumbs,
    view::{
        COLUMN_WIDTH, GRID_PADDING, ICON_CELL_H, ICON_CELL_W, MAX_COLUMN_DIRS, column_dirs,
        columns_content_width, grid_columns, grid_rows,
    },
};

impl Pane {
    // ---- icon grid --------------------------------------------------------

    pub(super) fn render_icons_body(
        &mut self,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let cols = grid_columns(self.avail_width);
        self.grid_cols = cols;
        let count = self.listing.len();
        let rows = grid_rows(count, cols);
        let entity = cx.entity();
        let selected = self.listing.selected.clone();
        let cursor = self.listing.visible_cursor();
        let marquee = self.render_marquee_overlay(8.0);

        div()
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .pt(px(8.0))
            .child(
                uniform_list(
                    gpui::ElementId::Name(format!("pane{}-grid", self.side.index()).into()),
                    rows,
                    cx.processor(move |pane, range: std::ops::Range<usize>, _window, cx| {
                        range
                            .map(|row| {
                                let mut line = div()
                                    .flex()
                                    .flex_row()
                                    .h(px(ICON_CELL_H))
                                    .px(px(GRID_PADDING));
                                for position in row * cols..((row + 1) * cols).min(count) {
                                    let Some(index) = pane.listing.visible.get(position).copied()
                                    else {
                                        continue;
                                    };
                                    let Some(entry) = pane.listing.entries.get(index).cloned()
                                    else {
                                        continue;
                                    };
                                    let highlighted =
                                        selected.contains(&index) || Some(position) == cursor;
                                    let look = CellLook {
                                        highlighted,
                                        pane_focused: focused,
                                        dimmed: pane.is_cut(&entry),
                                        thumb: pane.thumbnail_for(&entry, cx),
                                        app_icon: pane.app_icon_for(&entry, cx),
                                    };
                                    let drag_payload = pane
                                        .drag_payload_for(position)
                                        .unwrap_or_else(|| {
                                            crate::drag::DragPayload::new(
                                                vec![entry.uri.clone()],
                                                entry.is_dir(),
                                            )
                                        });
                                    line = line.child(render_cell(
                                        pane.side.index(),
                                        position,
                                        &entry,
                                        look,
                                        drag_payload,
                                        entity.clone(),
                                    ));
                                }
                                line.into_any_element()
                            })
                            .collect()
                    }),
                )
                .track_scroll(self.scroll.clone())
                .h_full(),
            )
            .children(marquee)
            .into_any_element()
    }

    /// A ready thumbnail for `entry`, starting its generation if nobody has yet.
    /// Called while drawing, so it never blocks: generation runs in the background
    /// and the pane repaints when it lands.
    pub(super) fn thumbnail_for(
        &mut self,
        entry: &FileEntry,
        cx: &mut Context<Self>,
    ) -> Option<Arc<gpui::Image>> {
        const MAX_IN_FLIGHT: usize = 4;
        const MAX_KEPT: usize = 4000;
        if entry.is_dir() || !cx.global::<AppSettings>().thumbnails {
            return None;
        }
        let ext = entry.extension()?;
        if !thumbs::is_thumbnailable(&ext) {
            return None;
        }
        // A thumbnail needs the whole file, and a folder of remote photos would mean
        // downloading all of them just to draw the list. Remote files only get a
        // picture when the user previews one by hand.
        if !entry.uri.scheme.is_local() {
            return None;
        }
        let path = entry.uri.clone();
        let stamp = thumbs::Stamp::new(entry.size, entry.modified);
        let provider = self.services.provider_for(&entry.uri).ok()?;
        if let Some(known) = self.thumbs.get(&path).filter(|known| known.stamp == stamp) {
            return match &known.state {
                ThumbState::Ready(image) => Some(image.clone()),
                ThumbState::Pending | ThumbState::Unavailable => None,
            };
        }
        // A burst of cells must not fork a burst of image tools; the rest ask
        // again on the repaint that every finished thumbnail triggers.
        if self.thumbs_in_flight >= MAX_IN_FLIGHT {
            return None;
        }
        if self.thumbs.len() >= MAX_KEPT {
            self.thumbs.clear();
        }
        self.thumbs.insert(
            path.clone(),
            ThumbEntry {
                stamp,
                state: ThumbState::Pending,
            },
        );
        self.thumbs_in_flight += 1;
        let store = self.services.persist.store();
        let job_entry = entry.clone();
        cx.spawn(async move |this, cx| {
            let bytes = cx
                .background_executor()
                .spawn(async move {
                    thumbs::thumbnail_bytes(
                        store.as_deref(),
                        provider.as_ref(),
                        &job_entry,
                        thumbs::THUMB_PIXELS,
                    )
                    .await
                })
                .await;
            this.update(cx, |pane, cx| {
                pane.thumbs_in_flight = pane.thumbs_in_flight.saturating_sub(1);
                let state = match bytes {
                    Some(png) => ThumbState::Ready(Arc::new(gpui::Image::from_bytes(
                        gpui::ImageFormat::Png,
                        png,
                    ))),
                    None => ThumbState::Unavailable,
                };
                pane.thumbs.insert(path, ThumbEntry { stamp, state });
                cx.notify();
            })
            .ok();
        })
        .detach();
        None
    }

    /// The rendered icon of an `.app` entry, starting its generation if nobody has
    /// yet. Icons are requested in batches because every request costs an
    /// `osascript` launch; the pane repaints as each batch lands.
    pub(super) fn app_icon_for(
        &mut self,
        entry: &FileEntry,
        cx: &mut Context<Self>,
    ) -> Option<PathBuf> {
        if !super::is_app(entry) {
            return None;
        }
        let path = entry.uri.as_local_path()?;
        if let Some(known) = self.app_icons.get(&path) {
            return known.clone();
        }
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
            && let Some(icon) = crate::open_with::cached_icon(
                &crate::open_with::icon_cache_dir(&home),
                &path,
                crate::open_with::TILE_ICON_PIXELS,
            )
        {
            self.app_icons.insert(path, Some(icon.clone()));
            return Some(icon);
        }
        self.app_icons.insert(path.clone(), None);
        self.app_icon_queue.push(path);
        self.pump_app_icons(cx);
        None
    }

    fn pump_app_icons(&mut self, cx: &mut Context<Self>) {
        const BATCH: usize = 24;
        if self.app_icons_busy || self.app_icon_queue.is_empty() {
            return;
        }
        let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
            self.app_icon_queue.clear();
            return;
        };
        self.app_icons_busy = true;
        let take = self.app_icon_queue.len().min(BATCH);
        let batch: Vec<PathBuf> = self.app_icon_queue.drain(..take).collect();
        cx.spawn(async move |this, cx| {
            let job = batch.clone();
            let icons = cx
                .background_executor()
                .spawn(async move {
                    let apps: Vec<crate::open_with::AppInfo> = job
                        .into_iter()
                        .map(|path| crate::open_with::AppInfo {
                            name: String::new(),
                            path,
                        })
                        .collect();
                    crate::open_with::app_icons(
                        &apps,
                        &crate::open_with::icon_cache_dir(&home),
                        crate::open_with::TILE_ICON_PIXELS,
                    )
                })
                .await;
            this.update(cx, |pane, cx| {
                for (path, icon) in batch.into_iter().zip(icons) {
                    pane.app_icons.insert(path, icon);
                }
                pane.app_icons_busy = false;
                pane.pump_app_icons(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Whether `entry` is waiting to be moved by a Paste.
    pub(super) fn is_cut(&self, entry: &FileEntry) -> bool {
        !self.cut_uris.is_empty() && self.cut_uris.contains(&entry.uri)
    }

    // ---- columns ----------------------------------------------------------

    /// Load one folder for a side column, off the UI thread, once.
    pub(super) fn request_column(&mut self, path: &Path, cx: &mut Context<Self>) {
        if self.columns.contains_key(path) || self.columns_loading.contains(path) {
            return;
        }
        self.columns_loading.insert(path.to_path_buf());
        let key = path.to_path_buf();
        let uri = VfsUri::local(path);
        let provider = self.services.provider.clone();
        let sort = self.sort;
        let show_hidden = self.listing.show_hidden;
        cx.spawn(async move |this, cx| {
            use futures::StreamExt as _;
            let mut entries: Vec<FileEntry> = Vec::new();
            // An unreadable folder shows as empty; caching that also stops retries.
            if let Ok(mut stream) = provider.list_stream(&uri).await {
                while let Some(Ok(chunk)) = stream.next().await {
                    entries.extend(chunk);
                }
            }
            if !show_hidden {
                entries.retain(|entry| !crate::listing::is_hidden(&entry.name));
            }
            sort.sort(&mut entries);
            this.update(cx, |pane, cx| {
                pane.columns_loading.remove(&key);
                pane.columns.insert(key, Arc::new(entries));
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Forget cached side columns (after a refresh or a sort change).
    pub fn invalidate_columns(&mut self) {
        self.columns.clear();
        self.columns_scrolled.clear();
    }

    /// Click in a side column: go to that folder with the clicked entry selected,
    /// which is how Finder's columns move right.
    pub(super) fn open_column_entry(
        &mut self,
        dir: PathBuf,
        entry: FileEntry,
        double: bool,
        cx: &mut Context<Self>,
    ) {
        let here = self.current_uri().as_local_path();
        if here.as_deref() == Some(dir.as_path()) {
            if let Some(position) = self.listing.position_of(&entry.uri) {
                self.set_cursor_position(position, false, cx);
            }
        } else {
            self.pending_focus = Some(entry.uri.clone());
            self.navigate_to(VfsUri::local(&dir), cx);
        }
        if double {
            self.activate_cursor(cx);
        }
    }

    pub(super) fn render_columns_body(
        &mut self,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(current) = self.current_uri().as_local_path() else {
            return self.render_list_body(focused, cx);
        };
        let dirs = column_dirs(&current, MAX_COLUMN_DIRS);
        let side = self.side.index();
        let mut row = div()
            .flex()
            .flex_row()
            .flex_1()
            .min_h_0()
            .w_full()
            // Every open folder keeps its width; a narrow pane scrolls sideways.
            .min_w(px(columns_content_width(dirs.len())));

        // Ancestor columns, with the folder we came through highlighted.
        for (index, dir) in dirs.iter().enumerate() {
            if index + 1 == dirs.len() {
                break;
            }
            self.request_column(dir, cx);
            let through = dirs[index + 1].clone();
            row =
                row.child(self.render_side_column(index, dir.clone(), Some(through), focused, cx));
        }

        // The folder itself: the live, interactive listing.
        row = row.child(
            div()
                .w(px(COLUMN_WIDTH))
                .flex_shrink_0()
                .h_full()
                .border_r_1()
                .border_color(theme::border_soft())
                .child(self.render_active_column(focused, cx)),
        );

        // Detail column: the selected folder's contents, or the selected file.
        let cursor = self.cursor_entry().cloned();
        let detail: AnyElement = match cursor {
            Some(entry) if entry.is_dir() => match entry.uri.as_local_path() {
                Some(path) => {
                    self.request_column(&path, cx);
                    self.render_side_column(dirs.len(), path, None, focused, cx)
                }
                None => div().into_any_element(),
            },
            Some(entry) => render_file_detail(&entry),
            None => div().into_any_element(),
        };
        div()
            .id(gpui::ElementId::Name(
                format!("pane{side}-columns-scroll").into(),
            ))
            .flex_1()
            .min_h_0()
            .overflow_x_scroll()
            .child(row.child(detail))
            .into_any_element()
    }

    /// The interactive column: the pane's own listing in the compact row style.
    fn render_active_column(&mut self, focused: bool, cx: &mut Context<Self>) -> AnyElement {
        if let Some(message) = self.state_message() {
            return message;
        }
        let count = self.listing.len();
        let side = self.side.index();
        let entity = cx.entity();
        let selected = self.listing.selected.clone();
        let cursor = self.listing.visible_cursor();
        let marquee = self.render_marquee_overlay(0.0);
        div()
            .relative()
            .size_full()
            .overflow_hidden()
            .child(
                uniform_list(
                    gpui::ElementId::Name(format!("pane{side}-activecol").into()),
                    count,
                    cx.processor(move |pane, range: std::ops::Range<usize>, _window, _cx| {
                        range
                            .filter_map(|position| {
                                let index = *pane.listing.visible.get(position)?;
                                let entry = pane.listing.entries.get(index)?.clone();
                                let highlighted =
                                    selected.contains(&index) || Some(position) == cursor;
                                let (background, on_accent) =
                                    highlight_colors(highlighted, focused);
                                let click = entity.clone();
                                let right = entity.clone();
                                let dimmed = pane.is_cut(&entry);
                                let drag_payload = pane
                                    .drag_payload_for(position)
                                    .unwrap_or_else(|| {
                                        crate::drag::DragPayload::new(
                                            vec![entry.uri.clone()],
                                            entry.is_dir(),
                                        )
                                    });
                                Some(render_column_row(
                                    format!("pane{side}-activecol-{position}"),
                                    &entry,
                                    background,
                                    on_accent,
                                    dimmed,
                                    Some((drag_payload, entity.clone())),
                                    move |event: &ClickEvent, _, cx| {
                                        let shift = event.modifiers().shift;
                                        let cmd = event.modifiers().platform;
                                        let double = event.click_count() >= 2;
                                        click.update(cx, |pane, cx| {
                                            if cmd && !double {
                                                pane.toggle_selection_position(position, cx);
                                            } else {
                                                pane.set_cursor_position(position, shift, cx);
                                                if double {
                                                    pane.activate_cursor(cx);
                                                }
                                            }
                                        });
                                    },
                                    Some((right, position)),
                                ))
                            })
                            .collect()
                    }),
                )
                .track_scroll(self.scroll.clone())
                .h_full(),
            )
            .children(marquee)
            .into_any_element()
    }

    /// A read-only column fed from the cache. `through` is the child folder to
    /// highlight (grey, like Finder's inactive selection).
    fn render_side_column(
        &mut self,
        index: usize,
        dir: PathBuf,
        through: Option<PathBuf>,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let side = self.side.index();
        let Some(data) = self.columns.get(&dir).cloned() else {
            return div()
                .w(px(COLUMN_WIDTH))
                .flex_shrink_0()
                .h_full()
                .border_r_1()
                .border_color(theme::border_soft())
                .p_3()
                .text_xs()
                .text_color(theme::text_faint())
                .child(tr("Loading…"))
                .into_any_element();
        };

        let handle = self.column_scrolls.entry(dir.clone()).or_default().clone();
        // Bring the highlighted folder into view once per load; afterwards the
        // user's own scrolling is left alone.
        if let (Some(through), false) = (&through, self.columns_scrolled.contains(&dir)) {
            if let Some(at) = data
                .iter()
                .position(|e| e.uri.as_local_path().as_deref() == Some(through.as_path()))
            {
                handle.scroll_to_item(at, gpui::ScrollStrategy::Center);
            }
            self.columns_scrolled.insert(dir.clone());
        }

        let entity = cx.entity();
        let count = data.len();
        let list_dir = dir.clone();
        let list = if count == 0 {
            div()
                .p_3()
                .text_xs()
                .text_color(theme::text_faint())
                .child(tr("Empty"))
                .into_any_element()
        } else {
            uniform_list(
                gpui::ElementId::Name(format!("pane{side}-col{index}").into()),
                count,
                cx.processor(move |pane, range: std::ops::Range<usize>, _window, _cx| {
                    let Some(data) = pane.columns.get(&list_dir).cloned() else {
                        return Vec::new();
                    };
                    range
                        .filter_map(|position| {
                            let entry = data.get(position)?.clone();
                            let is_through = through.as_ref().is_some_and(|through| {
                                entry.uri.as_local_path().as_deref() == Some(through.as_path())
                            });
                            let dir = list_dir.clone();
                            let entity = entity.clone();
                            let clicked = entry.clone();
                            Some(render_column_row(
                                format!("pane{side}-col{index}-{position}"),
                                &entry,
                                is_through.then(theme::bg_selected_inactive),
                                false,
                                pane.is_cut(&entry),
                                None,
                                move |event: &ClickEvent, _, cx| {
                                    let double = event.click_count() >= 2;
                                    entity.update(cx, |pane, cx| {
                                        pane.open_column_entry(
                                            dir.clone(),
                                            clicked.clone(),
                                            double,
                                            cx,
                                        )
                                    });
                                },
                                None,
                            ))
                        })
                        .collect()
                }),
            )
            .track_scroll(handle)
            .h_full()
            .into_any_element()
        };
        let _ = focused;

        div()
            .w(px(COLUMN_WIDTH))
            .flex_shrink_0()
            .h_full()
            .border_r_1()
            .border_color(theme::border_soft())
            .child(list)
            .into_any_element()
    }
}

// ---- free rendering helpers ------------------------------------------------

/// Click and right-click behaviour shared by every selectable item.
pub(super) fn attach_pointer(
    item: Stateful<gpui::Div>,
    position: usize,
    entity: Entity<Pane>,
) -> Stateful<gpui::Div> {
    let click_entity = entity.clone();
    item.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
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
            // The list background also listens for right-clicks; the item owns this one.
            cx.stop_propagation();
            let at = event.position;
            entity.update(cx, |pane, cx| pane.context_click(Some(position), at, cx));
        })
}

fn highlight_colors(highlighted: bool, pane_focused: bool) -> (Option<Hsla>, bool) {
    let on_accent = highlighted && pane_focused;
    let background = highlighted.then(|| {
        if pane_focused {
            theme::bg_selected()
        } else {
            theme::bg_selected_inactive()
        }
    });
    (background, on_accent)
}

/// How one icon-view cell is drawn.
struct CellLook {
    highlighted: bool,
    pane_focused: bool,
    dimmed: bool,
    /// The file's picture, when one has been generated.
    thumb: Option<Arc<gpui::Image>>,
    /// The application's icon, for `.app` bundles.
    app_icon: Option<PathBuf>,
}

/// Square the icon or thumbnail is fitted into.
const THUMB_BOX: f32 = 64.0;

/// One icon-view cell: large icon over a two-line name.
fn render_cell(
    side: u8,
    position: usize,
    entry: &FileEntry,
    look: CellLook,
    drag_payload: crate::drag::DragPayload,
    entity: Entity<Pane>,
) -> AnyElement {
    let CellLook {
        highlighted,
        pane_focused,
        dimmed,
        thumb,
        app_icon,
    } = look;
    let (background, on_accent) = highlight_colors(highlighted, pane_focused);
    // A picture of the file where there is one, the file-type icon otherwise.
    let picture: AnyElement = match thumb {
        Some(image) => div()
            .w(px(THUMB_BOX))
            .h(px(THUMB_BOX))
            .flex()
            .items_center()
            .justify_center()
            .child(
                gpui::img(image)
                    .max_w(px(THUMB_BOX))
                    .max_h(px(THUMB_BOX))
                    .object_fit(gpui::ObjectFit::Contain)
                    .rounded_sm(),
            )
            .into_any_element(),
        None => div()
            .w(px(THUMB_BOX))
            .h(px(THUMB_BOX))
            .flex()
            .items_center()
            .justify_center()
            .child(match app_icon {
                Some(_) => super::bundle_icon(entry, app_icon, THUMB_BOX),
                None => entry_icon(entry, 58.0),
            })
            .into_any_element(),
    };
    // Finder 式选中：柔光玻璃底只托住图片，名字单独一枚强调色胶囊，整格不上色。
    let picture = div()
        .p(px(5.0))
        .rounded(px(10.0))
        .border_1()
        .border_color(if highlighted {
            theme::glass_rim()
        } else {
            gpui::transparent_black()
        })
        .when(highlighted, |this| this.bg(theme::bg_selected_inactive()))
        .when(!highlighted, |this| {
            this.hover(|this| this.bg(theme::row_hover()))
        })
        .child(picture);
    // Only the tight icon + label content intercepts clicks; the surrounding grid
    // slot stays blank canvas so dragging from between or below icons starts a
    // Finder-style rubber-band marquee.
    let target = div()
        .id(gpui::ElementId::Name(
            format!("{side}-cell-{position}").into(),
        ))
        .flex()
        .flex_col()
        .items_center()
        .max_w_full()
        .gap_1()
        .cursor_pointer()
        .when(dimmed, |this| this.opacity(0.5))
        .text_color(theme::text())
        .child(picture)
        .child(
            div()
                .max_w_full()
                .px(px(6.0))
                .py(px(2.5))
                .rounded(px(5.0))
                .text_size(px(11.5))
                // 留足下伸字母（g/p/y）和中文第二行的垂直空间，避免蓝底胶囊底部裁字。
                .line_height(px(15.5))
                .text_center()
                .line_clamp(2)
                .when_some(background, |this, color| this.bg(color))
                .when(on_accent, |this| {
                    this.text_color(gpui::white())
                        .font_weight(gpui::FontWeight::MEDIUM)
                })
                .child(crate::view::middle_ellipsis(
                    crate::open_with::display_name(&entry.name),
                    150.0,
                )),
        );
    let mut interactive = attach_pointer(target, position, entity.clone()).on_drag(
        drag_payload,
        |payload, _, _, cx| cx.new(|_| crate::drag::DragBadge::new(payload.clone())),
    );
    if entry.is_dir() && !super::is_app(entry) {
        let drop_uri = entry.uri.clone();
        let ext_uri = entry.uri.clone();
        let spring_uri = entry.uri.clone();
        let drop_entity = entity.clone();
        let ext_entity = entity.clone();
        let spring_entity = entity;
        interactive = interactive
            .drag_over::<crate::drag::DragPayload>(|style, _, _, _| {
                style
                    .rounded(px(10.0))
                    .bg(theme::accent_soft())
                    .border_1()
                    .border_color(theme::accent())
            })
            .drag_over::<gpui::ExternalPaths>(|style, _, _, _| {
                style
                    .rounded(px(10.0))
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
                ext_entity.update(cx, |pane, cx| {
                    pane.apply_external_drop(external.paths(), &dir, cx);
                });
            });
    }
    div()
        .flex()
        .flex_col()
        .items_center()
        .w(px(ICON_CELL_W))
        .h(px(ICON_CELL_H))
        .flex_shrink_0()
        .pt_1()
        .px_1()
        .child(interactive)
        .into_any_element()
}

/// One row in a column: small icon, name, and a chevron for folders.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_column_row(
    id: String,
    entry: &FileEntry,
    background: Option<Hsla>,
    on_accent: bool,
    dimmed: bool,
    drag: Option<(crate::drag::DragPayload, Entity<Pane>)>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    right_click: Option<(Entity<Pane>, usize)>,
) -> AnyElement {
    let text = if on_accent {
        gpui::white()
    } else {
        theme::text()
    };
    let is_selected = background.is_some();
    div()
        .w_full()
        .h(px(27.))
        .px(px(5.0))
        .child(
            div()
                .id(gpui::ElementId::Name(id.into()))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(7.0))
                .size_full()
                .px(px(8.0))
                .rounded(px(7.0))
                .cursor_pointer()
                .text_size(px(12.5))
                .text_color(text)
                .when(on_accent, |d| d.font_weight(gpui::FontWeight::MEDIUM))
                .when(dimmed, |this| this.opacity(0.5))
                .when_some(background, |this, color| this.bg(color))
                .when(!is_selected, |this| {
                    this.hover(|this| this.bg(theme::row_hover()))
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(on_click)
                .when_some(drag, |this, (payload, drag_entity)| {
                    let is_drop_folder = entry.is_dir() && !super::is_app(entry);
                    let folder_uri = entry.uri.clone();
                    let ext_uri = entry.uri.clone();
                    let drop_entity = drag_entity.clone();
                    let ext_entity = drag_entity;
                    this.on_drag(payload, |payload, _, _, cx| {
                        cx.new(|_| crate::drag::DragBadge::new(payload.clone()))
                    })
                    .when(is_drop_folder, |this| {
                        this.drag_over::<crate::drag::DragPayload>(|style, _, _, _| {
                            style
                                .bg(theme::accent_soft())
                                .border_1()
                                .border_color(theme::accent())
                        })
                        .on_drop(move |payload: &crate::drag::DragPayload, window, cx| {
                            cx.stop_propagation();
                            let alt = window.modifiers().alt;
                            let dir = folder_uri.clone();
                            drop_entity.update(cx, |pane, cx| {
                                pane.apply_drop(&payload.uris, &dir, alt, cx);
                            });
                        })
                        .on_drop(move |external: &gpui::ExternalPaths, _, cx| {
                            cx.stop_propagation();
                            let dir = ext_uri.clone();
                            ext_entity.update(cx, |pane, cx| {
                                pane.apply_external_drop(external.paths(), &dir, cx);
                            });
                        })
                    })
                })
                .when_some(right_click, |this, (entity, position)| {
                    this.on_mouse_down(MouseButton::Right, move |event, _, cx| {
                        cx.stop_propagation();
                        let at = event.position;
                        entity.update(cx, |pane, cx| pane.context_click(Some(position), at, cx));
                    })
                })
                .child(entry_icon(entry, 16.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(entry.name.clone()),
                )
                .when(entry.is_dir(), |this| {
                    this.child(
                        svg()
                            .path(icons::CHEVRON_RIGHT)
                            .w(px(10.))
                            .h(px(10.))
                            .flex_shrink_0()
                            .text_color(if on_accent {
                                gpui::white()
                            } else {
                                theme::text_faint()
                            }),
                    )
                }),
        )
        .into_any_element()
}

/// The rightmost column when a file is selected: icon plus basic facts.
fn render_file_detail(entry: &FileEntry) -> AnyElement {
    let rows = [
        (tr("Kind"), kind_label(entry)),
        (tr("Size"), format_size(entry.size)),
        (tr("Modified"), format_relative(entry.modified)),
    ];
    div()
        .flex_1()
        .min_w(px(240.))
        .h_full()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(14.0))
        .p(px(20.0))
        .child(
            div()
                .size(px(108.0))
                .rounded(px(20.0))
                .bg(theme::glass_capsule_bg())
                .border_1()
                .border_color(theme::glass_rim())
                .flex()
                .items_center()
                .justify_center()
                .child(entry_icon(entry, 76.0)),
        )
        .child(
            div()
                .text_size(px(13.5))
                .text_center()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme::text())
                .child(entry.name.clone()),
        )
        .child(
            div()
                .w_full()
                .rounded(px(12.0))
                .bg(theme::glass_capsule_bg())
                .border_1()
                .border_color(theme::glass_rim())
                .flex()
                .flex_col()
                .children(rows.into_iter().enumerate().map(|(idx, (label, value))| {
                    div()
                        .px(px(12.0))
                        .py(px(8.0))
                        .when(idx > 0, |d| d.border_t_1().border_color(theme::hairline()))
                        .flex()
                        .flex_row()
                        .justify_between()
                        .gap_3()
                        .text_size(px(12.0))
                        .child(div().text_color(theme::text_faint()).child(label))
                        .child(
                            div()
                                .text_color(theme::text())
                                .truncate()
                                .child(value),
                        )
                })),
        )
        .into_any_element()
}
