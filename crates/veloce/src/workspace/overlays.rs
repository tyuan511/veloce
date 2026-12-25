//! Floating workspace modals & overlays: interactive conflict resolution modal,
//! rich toast banner with Undo trigger, Multi-Rename dialog, and Dual-Pane
//! Compare & Sync dialog.

use gpui::{AnyElement, Context, Entity, MouseButton, div, prelude::*, px, svg};
use vfs_core::{
    FileEntry, VfsUri,
    entry::{format_relative, format_size},
    multi_rename::{
        CaseMode, MultiRenamePlan, MultiRenameSpec, RenameRowStatus, preview_multi_rename,
    },
    sync::{DiffEntry, DiffKind, SyncDirection, SyncMode, compare_directories},
};

use crate::{
    conflict::{ConflictDecision, ConflictItem},
    i18n::{tr, trf},
    icons,
    text_input::TextInput,
    theme,
    ui_kit::{ButtonTone, action_button, input_frame, pill_badge},
    workspace::Workspace,
};

/// Live state of the Multi-Rename modal (`⇧F2` / `⌥⌘R`).
pub(crate) struct MultiRenameModal {
    pub entries: Vec<FileEntry>,
    pub template: Entity<TextInput>,
    pub find: Entity<TextInput>,
    pub replace: Entity<TextInput>,
    pub use_regex: bool,
    pub case_mode: CaseMode,
    /// Input subscriptions scoped to this modal so closing it frees them.
    pub _subscriptions: Vec<gpui::Subscription>,
}

impl MultiRenameModal {
    pub fn plan(&self, cx: &gpui::App) -> MultiRenamePlan {
        let spec = MultiRenameSpec {
            template: self.template.read(cx).content().to_string(),
            find: self.find.read(cx).content().to_string(),
            replace: self.replace.read(cx).content().to_string(),
            use_regex: self.use_regex,
            case_mode: self.case_mode,
            ..Default::default()
        };
        preview_multi_rename(&self.entries, &spec, chrono::Local::now())
    }
}

/// Live state of the Dual-Pane Compare & Sync modal (`⌘⇧D`).
pub(crate) struct CompareSyncModal {
    pub left_dir: VfsUri,
    pub right_dir: VfsUri,
    pub left_entries: Vec<FileEntry>,
    pub right_entries: Vec<FileEntry>,
    pub mode: SyncMode,
    pub rows: Vec<DiffEntry>,
}

impl CompareSyncModal {
    pub fn new(
        left_dir: VfsUri,
        right_dir: VfsUri,
        left_entries: Vec<FileEntry>,
        right_entries: Vec<FileEntry>,
        mode: SyncMode,
    ) -> Self {
        let rows = compare_directories(&left_entries, &right_entries, mode);
        Self {
            left_dir,
            right_dir,
            left_entries,
            right_entries,
            mode,
            rows,
        }
    }

    pub fn set_mode(&mut self, mode: SyncMode) {
        self.mode = mode;
        self.rows = compare_directories(&self.left_entries, &self.right_entries, mode);
    }

    pub fn cycle_row(&mut self, idx: usize) {
        let Some(row) = self.rows.get_mut(idx) else {
            return;
        };
        row.action = match row.action {
            SyncDirection::LeftToRight => {
                if row.right.is_some() {
                    SyncDirection::RightToLeft
                } else {
                    SyncDirection::Skip
                }
            }
            SyncDirection::RightToLeft => SyncDirection::Skip,
            SyncDirection::Skip => {
                if row.left.is_some() {
                    SyncDirection::LeftToRight
                } else if row.right.is_some() {
                    SyncDirection::RightToLeft
                } else {
                    SyncDirection::Skip
                }
            }
        };
    }

    pub fn active_count(&self) -> usize {
        self.rows
            .iter()
            .filter(|r| r.action != SyncDirection::Skip)
            .count()
    }
}

/// Floating Liquid Glass toast banner at the bottom-right, with an optional
/// one-click `Undo ⌘Z` pill button.
pub(super) fn render_toast_banner(
    message: &str,
    can_undo: bool,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let entity = cx.entity();
    div()
        .absolute()
        .bottom(px(28.))
        .right(px(22.))
        .child(
            div()
                .max_w(px(520.))
                .px(px(14.0))
                .py(px(8.5))
                .rounded_full()
                .bg(theme::popover_bg())
                .border_1()
                .border_color(theme::glass_rim_strong())
                .shadow(theme::glass_shadow())
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .child(
                    div()
                        .size(px(7.0))
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(theme::accent()),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.5))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(theme::text())
                        .child(message.to_string()),
                )
                .when(can_undo, |this| {
                    this.child(
                        div()
                            .id("toast-undo-btn")
                            .flex_shrink_0()
                            .px(px(8.0))
                            .py(px(2.5))
                            .rounded_full()
                            .bg(theme::accent_soft())
                            .border_1()
                            .border_color(theme::accent())
                            .cursor_pointer()
                            .text_size(px(11.5))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme::accent())
                            .hover(|s| s.bg(theme::accent()).text_color(gpui::white()))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(move |_, _, cx| {
                                entity.update(cx, |workspace, cx| workspace.perform_undo(cx));
                            })
                            .child(format!("{} ⌘Z", tr("Undo"))),
                    )
                }),
        )
        .into_any_element()
}

/// Interactive side-by-side file conflict resolution modal.
pub(super) fn render_conflict_modal(
    item: &ConflictItem,
    remaining: usize,
    apply_to_all: bool,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let name = item.target.file_name().to_string();
    let src_size = item
        .source_size
        .map(format_size)
        .unwrap_or_else(|| "--".to_string());
    let dst_size = item
        .target_size
        .map(format_size)
        .unwrap_or_else(|| "--".to_string());
    let src_time = format_relative(item.source_modified);
    let dst_time = format_relative(item.target_modified);
    let src_path = item.source.path.clone();
    let dst_path = item.target.path.clone();

    let entity_cancel = cx.entity();
    let entity_all = cx.entity();
    let entity_skip = cx.entity();
    let entity_keep = cx.entity();
    let entity_newer = cx.entity();
    let entity_replace = cx.entity();

    let card = |heading: &str, size_text: String, time_text: String, path_text: String| {
        div()
            .flex_1()
            .min_w_0()
            .p(px(12.0))
            .rounded(px(12.0))
            .bg(theme::glass_capsule_bg())
            .border_1()
            .border_color(theme::glass_rim())
            .flex()
            .flex_col()
            .gap(px(5.0))
            .child(
                div()
                    .text_size(px(11.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme::text_faint())
                    .child(heading.to_uppercase()),
            )
            .child(
                div()
                    .text_size(px(13.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(size_text),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(theme::text_muted())
                    .child(time_text),
            )
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(theme::text_faint())
                    .truncate()
                    .child(path_text),
            )
    };

    div()
        .absolute()
        .inset_0()
        .bg(theme::with_alpha(gpui::black(), 0.32))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .w(px(520.0))
                .p(px(18.0))
                .rounded(px(16.0))
                .bg(theme::popover_bg())
                .border_1()
                .border_color(theme::glass_rim_strong())
                .shadow(theme::modal_shadow())
                .flex()
                .flex_col()
                .gap(px(14.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .min_w_0()
                                .child(
                                    svg()
                                        .path(icons::FILE)
                                        .w(px(16.0))
                                        .h(px(16.0))
                                        .text_color(theme::accent()),
                                )
                                .child(
                                    div()
                                        .text_size(px(14.0))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(theme::text())
                                        .truncate()
                                        .child(trf("“{}” already exists", &[&name])),
                                ),
                        )
                        .when(remaining > 1, |this| {
                            this.child(pill_badge(
                                trf("{} remaining", &[&remaining.to_string()]),
                                theme::accent_soft(),
                                theme::accent(),
                            ))
                        }),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(10.0))
                        .child(card(tr("Source"), src_size, src_time, src_path))
                        .child(card(tr("Existing"), dst_size, dst_time, dst_path)),
                )
                .when(remaining > 1, |this| {
                    this.child(
                        div()
                            .id("conflict-apply-all")
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .cursor_pointer()
                            .on_click(move |_, _, cx| {
                                entity_all.update(cx, |ws, cx| {
                                    ws.conflicts.apply_to_all = !ws.conflicts.apply_to_all;
                                    cx.notify();
                                });
                            })
                            .child(
                                div()
                                    .size(px(15.0))
                                    .rounded(px(4.0))
                                    .border_1()
                                    .border_color(if apply_to_all {
                                        theme::accent()
                                    } else {
                                        theme::glass_rim_strong()
                                    })
                                    .when(apply_to_all, |d| d.bg(theme::accent()))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .when(apply_to_all, |d| {
                                        d.child(
                                            svg()
                                                .path(icons::CHECK)
                                                .w(px(10.0))
                                                .h(px(10.0))
                                                .text_color(gpui::white()),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(theme::text_muted())
                                    .child(tr("Apply to all remaining conflicts")),
                            ),
                    )
                })
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .pt(px(4.0))
                        .child(action_button(
                            "conflict-cancel",
                            tr("Cancel"),
                            ButtonTone::Secondary,
                            move |_, cx| {
                                entity_cancel.update(cx, |ws, cx| {
                                    ws.conflicts.clear();
                                    cx.notify();
                                });
                            },
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .child(action_button(
                                    "conflict-skip",
                                    tr("Skip"),
                                    ButtonTone::Secondary,
                                    move |_, cx| {
                                        entity_skip.update(cx, |ws, cx| {
                                            ws.resolve_conflict(ConflictDecision::Skip, cx);
                                        });
                                    },
                                ))
                                .child(action_button(
                                    "conflict-keep",
                                    tr("Keep both"),
                                    ButtonTone::Secondary,
                                    move |_, cx| {
                                        entity_keep.update(cx, |ws, cx| {
                                            ws.resolve_conflict(ConflictDecision::KeepBoth, cx);
                                        });
                                    },
                                ))
                                .child(action_button(
                                    "conflict-newer",
                                    tr("If newer"),
                                    ButtonTone::Secondary,
                                    move |_, cx| {
                                        entity_newer.update(cx, |ws, cx| {
                                            ws.resolve_conflict(
                                                ConflictDecision::ReplaceIfNewer,
                                                cx,
                                            );
                                        });
                                    },
                                ))
                                .child(action_button(
                                    "conflict-replace",
                                    tr("Replace"),
                                    ButtonTone::Primary,
                                    move |_, cx| {
                                        entity_replace.update(cx, |ws, cx| {
                                            ws.resolve_conflict(ConflictDecision::Overwrite, cx);
                                        });
                                    },
                                )),
                        ),
                ),
        )
        .into_any_element()
}

/// Batch Multi-Rename modal with live regex/template preview and collision detection.
pub(super) fn render_multi_rename_modal(
    modal: &MultiRenameModal,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let plan = modal.plan(cx);
    let template_input = modal.template.clone();
    let find_input = modal.find.clone();
    let replace_input = modal.replace.clone();
    let use_regex = modal.use_regex;
    let case_mode = modal.case_mode;

    let entity_cancel = cx.entity();
    let entity_regex = cx.entity();
    let entity_apply = cx.entity();
    let can_apply = !plan.has_conflicts && plan.regex_error.is_none() && plan.changed_count > 0;

    let mut case_pills = Vec::new();
    for mode in CaseMode::ALL {
        let active = mode == case_mode;
        let entity_case = cx.entity();
        case_pills.push(
            div()
                .id(gpui::ElementId::Name(
                    format!("mr-case-{}", mode.label()).into(),
                ))
                .px(px(8.0))
                .py(px(3.5))
                .rounded_full()
                .cursor_pointer()
                .text_size(px(11.0))
                .bg(if active {
                    theme::accent_soft()
                } else {
                    theme::glass_capsule_bg()
                })
                .border_1()
                .border_color(if active {
                    theme::accent()
                } else {
                    theme::glass_rim()
                })
                .text_color(if active {
                    theme::accent()
                } else {
                    theme::text_muted()
                })
                .on_click(move |_, _, cx| {
                    entity_case.update(cx, |ws, cx| {
                        if let Some(m) = ws.multi_rename.as_mut() {
                            m.case_mode = mode;
                        }
                        cx.notify();
                    });
                })
                .child(mode.label()),
        );
    }

    div()
        .absolute()
        .inset_0()
        .bg(theme::with_alpha(gpui::black(), 0.34))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .w(px(640.0))
                .max_h(px(580.0))
                .p(px(18.0))
                .rounded(px(16.0))
                .bg(theme::popover_bg())
                .border_1()
                .border_color(theme::glass_rim_strong())
                .shadow(theme::modal_shadow())
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(14.5))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme::text())
                                .child(trf(
                                    "Batch Rename · {} items",
                                    &[&plan.rows.len().to_string()],
                                )),
                        )
                        .child(pill_badge(
                            trf("{} changed", &[&plan.changed_count.to_string()]),
                            theme::accent_soft(),
                            theme::accent(),
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .w(px(74.0))
                                        .text_size(px(11.5))
                                        .text_color(theme::text_muted())
                                        .child(tr("Template")),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .child(input_frame(template_input, None, false)),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .w(px(74.0))
                                        .text_size(px(11.5))
                                        .text_color(theme::text_muted())
                                        .child(tr("Find")),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .child(input_frame(find_input, None, false)),
                                )
                                .child(
                                    div()
                                        .w(px(58.0))
                                        .text_size(px(11.5))
                                        .text_color(theme::text_muted())
                                        .child(tr("Replace")),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .child(input_frame(replace_input, None, false)),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .id("mr-regex-toggle")
                                        .px(px(9.0))
                                        .py(px(3.5))
                                        .rounded_full()
                                        .cursor_pointer()
                                        .text_size(px(11.0))
                                        .bg(if use_regex {
                                            theme::accent_soft()
                                        } else {
                                            theme::glass_capsule_bg()
                                        })
                                        .border_1()
                                        .border_color(if use_regex {
                                            theme::accent()
                                        } else {
                                            theme::glass_rim()
                                        })
                                        .text_color(if use_regex {
                                            theme::accent()
                                        } else {
                                            theme::text_muted()
                                        })
                                        .on_click(move |_, _, cx| {
                                            entity_regex.update(cx, |ws, cx| {
                                                if let Some(m) = ws.multi_rename.as_mut() {
                                                    m.use_regex = !m.use_regex;
                                                }
                                                cx.notify();
                                            });
                                        })
                                        .child("Regex .*"),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(4.0))
                                        .children(case_pills),
                                ),
                        ),
                )
                .when_some(plan.regex_error.clone(), |this, err| {
                    this.child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme::red())
                            .child(err),
                    )
                })
                .child(
                    div()
                        .id("mr-preview-list")
                        .flex_1()
                        .min_h(px(140.0))
                        .max_h(px(280.0))
                        .overflow_y_scroll()
                        .rounded(px(10.0))
                        .bg(theme::glass_capsule_bg())
                        .border_1()
                        .border_color(theme::glass_rim())
                        .children(plan.rows.iter().enumerate().map(|(i, row)| {
                            let status_color = match &row.status {
                                RenameRowStatus::Ready => theme::green(),
                                RenameRowStatus::Conflict | RenameRowStatus::Invalid(_) => {
                                    theme::red()
                                }
                                RenameRowStatus::Unchanged => theme::text_faint(),
                            };
                            div()
                                .px(px(10.0))
                                .py(px(5.0))
                                .when(i > 0, |d| d.border_t_1().border_color(theme::hairline()))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .text_size(px(12.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(theme::text_muted())
                                        .child(row.original_name.clone()),
                                )
                                .child(div().text_color(theme::text_faint()).child("→"))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(status_color)
                                        .child(row.new_name.clone()),
                                )
                        })),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(theme::text_faint())
                                .child("Tokens: {name} {ext} {n:03} {date}"),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(8.0))
                                .child(action_button(
                                    "mr-cancel",
                                    tr("Cancel"),
                                    ButtonTone::Secondary,
                                    move |_, cx| {
                                        entity_cancel.update(cx, |ws, cx| {
                                            ws.multi_rename = None;
                                            cx.notify();
                                        });
                                    },
                                ))
                                .child(action_button(
                                    "mr-apply",
                                    trf("Rename ({})", &[&plan.changed_count.to_string()]),
                                    if can_apply {
                                        ButtonTone::Primary
                                    } else {
                                        ButtonTone::Secondary
                                    },
                                    move |_, cx| {
                                        if can_apply {
                                            entity_apply.update(cx, |ws, cx| {
                                                ws.apply_multi_rename(cx);
                                            });
                                        }
                                    },
                                )),
                        ),
                ),
        )
        .into_any_element()
}

/// Dual-pane Directory Compare & Incremental Sync modal (`⌘⇧D`).
pub(super) fn render_compare_sync_modal(
    modal: &CompareSyncModal,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let active = modal.active_count();
    let entity_cancel = cx.entity();
    let entity_apply = cx.entity();

    let mode_label = |m: SyncMode| match m {
        SyncMode::MirrorLeftToRight => tr("Left → Right"),
        SyncMode::MirrorRightToLeft => tr("Right → Left"),
        SyncMode::Bidirectional => tr("Bidirectional"),
    };

    let mut mode_pills = Vec::new();
    for mode in SyncMode::ALL {
        let selected = mode == modal.mode;
        let entity_mode = cx.entity();
        mode_pills.push(
            div()
                .id(gpui::ElementId::Name(format!("sync-mode-{mode:?}").into()))
                .px(px(10.0))
                .py(px(4.0))
                .rounded_full()
                .cursor_pointer()
                .text_size(px(11.5))
                .bg(if selected {
                    theme::accent_soft()
                } else {
                    theme::glass_capsule_bg()
                })
                .border_1()
                .border_color(if selected {
                    theme::accent()
                } else {
                    theme::glass_rim()
                })
                .text_color(if selected {
                    theme::accent()
                } else {
                    theme::text_muted()
                })
                .on_click(move |_, _, cx| {
                    entity_mode.update(cx, |ws, cx| {
                        if let Some(m) = ws.compare_sync.as_mut() {
                            m.set_mode(mode);
                        }
                        cx.notify();
                    });
                })
                .child(mode_label(mode)),
        );
    }

    let diff_rows: Vec<(usize, &DiffEntry)> = modal
        .rows
        .iter()
        .enumerate()
        .filter(|(_, r)| r.kind != DiffKind::Same)
        .collect();

    div()
        .absolute()
        .inset_0()
        .bg(theme::with_alpha(gpui::black(), 0.34))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .w(px(680.0))
                .max_h(px(600.0))
                .p(px(18.0))
                .rounded(px(16.0))
                .bg(theme::popover_bg())
                .border_1()
                .border_color(theme::glass_rim_strong())
                .shadow(theme::modal_shadow())
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(14.5))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme::text())
                                .child(tr("Compare & Sync Panes")),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(6.0))
                                .children(mode_pills),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(8.0))
                        .text_size(px(11.0))
                        .text_color(theme::text_muted())
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .px(px(8.0))
                                .py(px(4.0))
                                .rounded(px(6.0))
                                .bg(theme::glass_capsule_bg())
                                .child(format!("L: {}", modal.left_dir)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .px(px(8.0))
                                .py(px(4.0))
                                .rounded(px(6.0))
                                .bg(theme::glass_capsule_bg())
                                .child(format!("R: {}", modal.right_dir)),
                        ),
                )
                .child(
                    div()
                        .id("sync-diff-list")
                        .flex_1()
                        .min_h(px(150.0))
                        .max_h(px(320.0))
                        .overflow_y_scroll()
                        .rounded(px(10.0))
                        .bg(theme::glass_capsule_bg())
                        .border_1()
                        .border_color(theme::glass_rim())
                        .when(diff_rows.is_empty(), |d| {
                            d.flex().items_center().justify_center().child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(theme::green())
                                    .child(tr("Both folders are identical")),
                            )
                        })
                        .children(diff_rows.into_iter().enumerate().map(|(vis_idx, (idx, row))| {
                            let badge = match row.kind {
                                DiffKind::LeftOnly => ("Left only", theme::accent()),
                                DiffKind::RightOnly => ("Right only", theme::purple()),
                                DiffKind::LeftNewer => ("Left newer", theme::green()),
                                DiffKind::RightNewer => ("Right newer", theme::amber()),
                                DiffKind::SizeDiffers => ("Differs", theme::red()),
                                DiffKind::Same => ("Same", theme::text_faint()),
                            };
                            let (arrow, arrow_color) = match row.action {
                                SyncDirection::LeftToRight => ("→", theme::accent()),
                                SyncDirection::RightToLeft => ("←", theme::green()),
                                SyncDirection::Skip => ("·", theme::text_faint()),
                            };
                            let entity_row = cx.entity();
                            div()
                                .id(gpui::ElementId::Name(format!("sync-row-{idx}").into()))
                                .px(px(10.0))
                                .py(px(6.0))
                                .cursor_pointer()
                                .hover(|h| h.bg(theme::row_hover()))
                                .when(vis_idx > 0, |d| {
                                    d.border_t_1().border_color(theme::hairline())
                                })
                                .on_click(move |_, _, cx| {
                                    entity_row.update(cx, |ws, cx| {
                                        if let Some(m) = ws.compare_sync.as_mut() {
                                            m.cycle_row(idx);
                                        }
                                        cx.notify();
                                    });
                                })
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(10.0))
                                .text_size(px(12.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(theme::text())
                                        .child(row.name.clone()),
                                )
                                .child(pill_badge(
                                    badge.0,
                                    theme::glass_island_bg(),
                                    badge.1,
                                ))
                                .child(
                                    div()
                                        .w(px(26.0))
                                        .text_center()
                                        .font_weight(gpui::FontWeight::BOLD)
                                        .text_color(arrow_color)
                                        .child(arrow),
                                )
                        })),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(theme::text_faint())
                                .child(tr("Click any row to cycle sync direction (→ / ← / skip)")),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(8.0))
                                .child(action_button(
                                    "sync-cancel",
                                    tr("Cancel"),
                                    ButtonTone::Secondary,
                                    move |_, cx| {
                                        entity_cancel.update(cx, |ws, cx| {
                                            ws.compare_sync = None;
                                            cx.notify();
                                        });
                                    },
                                ))
                                .child(action_button(
                                    "sync-apply",
                                    trf("Sync ({})", &[&active.to_string()]),
                                    if active > 0 {
                                        ButtonTone::Primary
                                    } else {
                                        ButtonTone::Secondary
                                    },
                                    move |_, cx| {
                                        if active > 0 {
                                            entity_apply.update(cx, |ws, cx| {
                                                ws.apply_compare_sync(cx);
                                            });
                                        }
                                    },
                                )),
                        ),
                ),
        )
        .into_any_element()
}
