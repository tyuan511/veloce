//! Reusable Apple-native macOS Liquid Glass UI primitives modeled on VeloDB
//! and Portus: glass capsules, pill icon buttons, segmented controls, Apple
//! switches, native buttons, inset settings cards, keycaps, and pill badges.

use gpui::{
    AnyElement, App, Div, ElementId, FontWeight, Hsla, SharedString, Stateful, Window, div,
    prelude::*, px, svg, transparent_black,
};

use crate::{icons, theme};

/// Translucent macOS Liquid Glass capsule container for grouped toolbar items,
/// tab rails, and segmented tracks.
pub fn glass_capsule() -> Div {
    div()
        .h(px(28.0))
        .px(px(2.5))
        .rounded_full()
        .bg(theme::glass_capsule_bg())
        .border_1()
        .border_color(theme::glass_rim())
        .flex()
        .flex_row()
        .items_center()
        .gap(px(1.5))
}

/// Circular icon button living inside a `glass_capsule()`.
pub fn pill_icon_button(
    id: impl Into<ElementId>,
    icon: &'static str,
    enabled: bool,
    active: bool,
) -> Stateful<Div> {
    let icon_color = if !enabled {
        theme::text_faint()
    } else if active {
        theme::accent()
    } else {
        theme::text_muted()
    };
    div()
        .id(id)
        .size(px(24.0))
        .rounded_full()
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .border_1()
        .border_color(if active {
            theme::glass_rim()
        } else {
            transparent_black()
        })
        .bg(if active {
            theme::glass_active_pill()
        } else {
            transparent_black()
        })
        .when(enabled, |this| {
            this.cursor_pointer()
                .hover(|s| s.bg(theme::glass_hover_pill()))
        })
        .child(svg().path(icon).w(px(14.0)).h(px(14.0)).text_color(icon_color))
}

/// Compact dropdown trigger living inside a `glass_capsule()` or standalone.
pub fn pill_dropdown_button(id: impl Into<ElementId>, icon: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(24.0))
        .pl(px(8.0))
        .pr(px(6.0))
        .rounded_full()
        .flex()
        .flex_row()
        .flex_shrink_0()
        .items_center()
        .gap(px(3.5))
        .cursor_pointer()
        .hover(|s| s.bg(theme::glass_hover_pill()))
        .child(
            svg()
                .path(icon)
                .w(px(13.5))
                .h(px(13.5))
                .text_color(theme::text_muted()),
        )
        .child(
            svg()
                .path(icons::CHEVRON_DOWN)
                .w(px(10.0))
                .h(px(10.0))
                .text_color(theme::text_faint()),
        )
}

/// Hairline vertical divider inside a `glass_capsule()` or status bar.
pub fn capsule_divider() -> Div {
    div()
        .flex_shrink_0()
        .w(px(1.0))
        .h(px(13.0))
        .mx(px(2.0))
        .bg(theme::hairline_strong())
}

/// Small keyboard shortcut keycap pill (`⌘P`, `⌘,`, etc.).
pub fn key_badge(text: impl Into<SharedString>) -> Div {
    div()
        .flex_shrink_0()
        .px(px(6.5))
        .py(px(1.5))
        .rounded(px(5.5))
        .bg(theme::glass_capsule_bg())
        .border_1()
        .border_color(theme::glass_rim())
        .font_family(theme::MONO_FAMILY)
        .text_size(px(10.5))
        .text_color(theme::text_muted())
        .child(text.into())
}

/// Tinted status or counter pill badge.
pub fn pill_badge(text: impl Into<SharedString>, bg: Hsla, fg: Hsla) -> Div {
    div()
        .flex_shrink_0()
        .px(px(8.0))
        .py(px(2.0))
        .rounded_full()
        .bg(bg)
        .text_size(px(11.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(fg)
        .child(text.into())
}

/// Apple-style rounded-capsule segmented control (Portus & VeloDB style).
pub fn segmented<T: Copy + PartialEq + 'static>(
    id: &'static str,
    options: &[(T, String)],
    selected: T,
    pick: impl Fn(T, &mut App) + Clone + 'static,
) -> AnyElement {
    let is_dark = theme::is_dark();
    div()
        .flex()
        .flex_row()
        .flex_shrink_0()
        .items_center()
        .p(px(2.5))
        .gap(px(2.0))
        .rounded_full()
        .bg(theme::glass_capsule_bg())
        .border_1()
        .border_color(theme::glass_rim())
        .children(options.iter().enumerate().map(|(index, (value, label))| {
            let value = *value;
            let pick = pick.clone();
            let active = value == selected;
            div()
                .id(ElementId::Name(format!("{id}-{index}").into()))
                .px(px(11.0))
                .h(px(24.0))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .whitespace_nowrap()
                .text_size(px(12.0))
                .cursor_pointer()
                .border_1()
                .when(active, |this| {
                    this.bg(theme::glass_active_pill())
                        .border_color(theme::glass_rim_strong())
                        .text_color(theme::text())
                        .font_weight(FontWeight::SEMIBOLD)
                        .when(!is_dark, |d| d.shadow(theme::control_shadow()))
                })
                .when(!active, |this| {
                    this.border_color(transparent_black())
                        .text_color(theme::text_muted())
                        .font_weight(FontWeight::MEDIUM)
                        .hover(|s| s.bg(theme::glass_hover_pill()).text_color(theme::text()))
                })
                .on_click(move |_, _, cx| pick(value, cx))
                .child(label.clone())
        }))
        .into_any_element()
}

/// Native macOS pill toggle switch with elevated circular thumb.
pub fn toggle_switch(
    id: impl Into<ElementId>,
    on: bool,
    change: impl Fn(bool, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .w(px(38.0))
        .h(px(22.0))
        .rounded_full()
        .p(px(2.0))
        .cursor_pointer()
        .flex()
        .items_center()
        .border_1()
        .when(on, |this| {
            this.bg(theme::accent())
                .border_color(theme::with_alpha(theme::accent(), 0.5))
                .justify_end()
        })
        .when(!on, |this| {
            this.bg(theme::surface_3())
                .border_color(theme::glass_rim())
                .justify_start()
        })
        .on_click(move |_, _, cx| change(!on, cx))
        .child(
            div()
                .size(px(16.0))
                .rounded_full()
                .bg(gpui::white())
                .shadow(theme::control_shadow()),
        )
        .into_any_element()
}

/// Native macOS button variants.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ButtonTone {
    Secondary,
    Primary,
    Danger,
}

/// Native Apple push button (`h(28)`, `rounded(8)` or glass rim).
pub fn action_button(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    tone: ButtonTone,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let base = div()
        .id(id)
        .px(px(12.0))
        .h(px(28.0))
        .rounded(px(8.0))
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .text_size(px(12.5))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .border_1()
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(text.into());

    match tone {
        ButtonTone::Primary => base
            .bg(theme::accent())
            .border_color(theme::with_alpha(theme::accent(), 0.6))
            .text_color(gpui::white())
            .hover(|s| s.opacity(0.90))
            .into_any_element(),
        ButtonTone::Danger => base
            .bg(theme::red_soft())
            .border_color(theme::with_alpha(theme::red(), 0.38))
            .text_color(theme::red())
            .hover(|s| s.bg(theme::red()).text_color(gpui::white()))
            .into_any_element(),
        ButtonTone::Secondary => base
            .bg(theme::glass_capsule_bg())
            .border_color(theme::glass_rim())
            .text_color(theme::text())
            .hover(|s| {
                s.bg(theme::glass_hover_pill())
                    .border_color(theme::glass_rim_strong())
            })
            .into_any_element(),
    }
}

/// macOS System Settings grouped inset card (`rounded(14)`, hairline dividers).
pub fn inset_section(title: &str, rows: Vec<AnyElement>) -> AnyElement {
    let is_dark = theme::is_dark();
    div()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .px(px(4.0))
                .text_size(px(11.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text_faint())
                .child(title.to_uppercase()),
        )
        .child(
            div()
                .w_full()
                .rounded(px(14.0))
                .bg(theme::glass_capsule_bg())
                .border_1()
                .border_color(theme::glass_rim())
                .when(!is_dark, |d| d.shadow(theme::control_shadow()))
                .flex()
                .flex_col()
                .children(rows.into_iter().enumerate().map(|(index, row)| {
                    div()
                        .when(index > 0, |this| {
                            this.border_t_1().border_color(theme::hairline())
                        })
                        .child(row)
                })),
        )
        .into_any_element()
}

/// One standard macOS Settings row inside an `inset_section`.
pub fn inset_row(label: &str, hint: Option<&str>, control: AnyElement) -> AnyElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(18.0))
        .px(px(16.0))
        .py(px(12.5))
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
                        .child(label.to_string()),
                )
                .when_some(hint.map(str::to_string), |this, hint| {
                    this.child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme::text_faint())
                            .child(hint),
                    )
                }),
        )
        .child(div().flex_shrink_0().child(control))
        .into_any_element()
}

/// Quiet explanatory note row inside an `inset_section`.
pub fn inset_note(text: &str) -> AnyElement {
    div()
        .px(px(16.0))
        .py(px(11.0))
        .text_size(px(11.5))
        .text_color(theme::text_faint())
        .child(text.to_string())
        .into_any_element()
}

/// Liquid Glass text input wrapper matching VeloDB's `input_frame`.
pub fn input_frame(child: impl IntoElement, width: Option<f32>, focused_border: bool) -> Div {
    let mut box_div = div()
        .h(px(30.0))
        .px(px(10.0))
        .rounded(px(9.0))
        .bg(theme::glass_capsule_bg())
        .border_1()
        .border_color(if focused_border {
            theme::accent()
        } else {
            theme::glass_rim()
        })
        .flex()
        .items_center();
    if let Some(w) = width {
        box_div = box_div.w(px(w));
    }
    box_div.child(child)
}
