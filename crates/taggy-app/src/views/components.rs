use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, IconName, Sizable, Size};
use gpui_kit::{
    AnyView, App, ClickEvent, Hsla, InteractiveElement, IntoElement, ParentElement, Pixels,
    RenderOnce, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};

use crate::theme::{ThemePalette, palette};

type ClickCallback = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

#[derive(IntoElement)]
pub struct TagPill {
    id: SharedString,
    label: SharedString,
    color: Hsla,
    has_parent: bool,
    compact: bool,
    max_width: Option<Pixels>,
    count_label: Option<SharedString>,
    on_click: Option<ClickCallback>,
    on_promote: Option<ClickCallback>,
    on_remove: Option<ClickCallback>,
    palette_override: Option<ThemePalette>,
}

/// Shared tag pill with soft translucent tag tint, 6px solid dot, primary text,
/// optional parent-promote button (`↑`, shown only when `has_parent` is true),
/// and hover-only `×`.
pub fn tag_pill(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    color: Hsla,
) -> TagPill {
    TagPill {
        id: id.into(),
        label: label.into(),
        color,
        has_parent: false,
        compact: false,
        max_width: None,
        count_label: None,
        on_click: None,
        on_promote: None,
        on_remove: None,
        palette_override: None,
    }
}

impl TagPill {
    pub fn palette(mut self, p: ThemePalette) -> Self {
        self.palette_override = Some(p);
        self
    }

    pub fn has_parent(mut self, has_parent: bool) -> Self {
        self.has_parent = has_parent;
        self
    }

    pub fn compact(mut self, compact: bool) -> Self {
        self.compact = compact;
        self
    }

    pub fn max_w(mut self, width: Pixels) -> Self {
        self.max_width = Some(width);
        self
    }

    pub fn count_label(mut self, label: impl Into<SharedString>) -> Self {
        self.count_label = Some(label.into());
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }

    pub fn on_promote(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_promote = Some(Box::new(handler));
        self
    }

    pub fn on_remove(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_remove = Some(Box::new(handler));
        self
    }
}

impl RenderOnce for TagPill {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = self.palette_override.unwrap_or_else(|| palette(cx));
        let id = self.id;
        let group_name: SharedString = format!("{id}-group").into();
        let promote_id: SharedString = format!("{id}-up").into();
        let remove_id: SharedString = format!("{id}-rm").into();
        let height = if self.compact { px(18.0) } else { px(21.0) };
        let px_pad = if self.compact { px(5.0) } else { px(7.0) };
        let dot_size = px(6.0);
        let display_color = p.tag_display_color(self.color);
        let pill_bg = p.tag_pill_bg(self.color);
        let show_promote = self.has_parent && self.on_promote.is_some();
        let has_remove = self.on_remove.is_some();

        div()
            .id(id)
            .group(group_name.clone())
            .flex()
            .items_center()
            .h(height)
            .px(px_pad)
            .min_w_0()
            .rounded(px(4.0))
            .bg(pill_bg)
            .text_size(px(11.5))
            .text_color(p.text_primary)
            .when_some(self.max_width, |el, w| el.max_w(w))
            .when_some(self.on_click, |el, cb| {
                el.cursor_pointer()
                    .hover(move |s| s.opacity(0.88))
                    .on_click(cb)
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .min_w_0()
                    .child(
                        div()
                            .w(dot_size)
                            .h(dot_size)
                            .rounded_full()
                            .flex_shrink_0()
                            .bg(display_color),
                    )
                    .child(div().min_w_0().truncate().child(self.label))
                    .when_some(self.count_label, |el, count| {
                        el.child(div().flex_shrink_0().text_color(p.text_muted).child(count))
                    })
                    .when(show_promote, |el| {
                        let on_promote = self.on_promote.expect("checked above");
                        el.child(
                            div()
                                .id(promote_id)
                                .flex_shrink_0()
                                .cursor_pointer()
                                .text_color(p.text_muted)
                                .hover(move |s| s.text_color(p.accent))
                                .tooltip(text_tooltip("Promote to parent tag"))
                                .child("↑")
                                .on_click(move |ev, window, cx| {
                                    cx.stop_propagation();
                                    on_promote(ev, window, cx);
                                }),
                        )
                    }),
            )
            .when(has_remove, |el| {
                let on_remove = self.on_remove.expect("checked above");
                el.child(
                    div()
                        .id(remove_id)
                        .flex()
                        .items_center()
                        .w(px(0.0))
                        .overflow_hidden()
                        .opacity(0.0)
                        .group_hover(group_name, |s| s.w_auto().ml_1().opacity(1.0))
                        .flex_shrink_0()
                        .cursor_pointer()
                        .text_color(p.text_muted)
                        .hover(move |s| s.text_color(p.text_primary))
                        .tooltip(text_tooltip("Remove tag"))
                        .child("×")
                        .on_click(move |ev, window, cx| {
                            cx.stop_propagation();
                            on_remove(ev, window, cx);
                        }),
                )
            })
    }
}

/// Hairline horizontal divider for context menus and dropdown lists.
pub fn menu_separator(p: ThemePalette) -> impl IntoElement {
    div().w_full().h(px(1.0)).my_1().bg(p.border_hairline)
}

/// Borderless monospace shortcut hint for menus and command lists.
pub fn shortcut_text(text: &str, mono_font: SharedString, p: ThemePalette) -> impl IntoElement {
    div()
        .flex_shrink_0()
        .font_family(mono_font)
        .text_size(px(11.0))
        .text_color(p.text_muted)
        .child(SharedString::from(text.to_string()))
}

/// Compact keyboard-shortcut badge (`Ctrl+K`, `⇧Enter`, etc.).
#[allow(dead_code)]
pub fn kbd_badge(text: &str, p: ThemePalette) -> impl IntoElement {
    div()
        .flex_shrink_0()
        .px(px(4.0))
        .py(px(1.0))
        .rounded(px(3.0))
        .bg(p.control)
        .border_1()
        .border_color(p.border_control)
        .text_size(px(11.0))
        .text_color(p.text_muted)
        .child(SharedString::from(text.to_string()))
}

#[derive(IntoElement)]
pub struct EmptyState {
    icon: IconName,
    title: SharedString,
    subtitle: Option<SharedString>,
    action: Option<(SharedString, SharedString, ClickCallback)>,
}

/// Centered empty-state placeholder with icon, title, optional subtitle, and
/// optional action button.
pub fn empty_state(
    icon: IconName,
    title: impl Into<SharedString>,
    subtitle: Option<SharedString>,
) -> EmptyState {
    EmptyState {
        icon,
        title: title.into(),
        subtitle,
        action: None,
    }
}

impl EmptyState {
    pub fn action(
        mut self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.action = Some((id.into(), label.into(), Box::new(on_click)));
        self
    }
}

impl RenderOnce for EmptyState {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        div()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .p_6()
            .text_center()
            .child(
                Icon::new(self.icon)
                    .with_size(Size::Large)
                    .text_color(p.text_muted),
            )
            .child(
                div()
                    .text_size(px(13.0))
                    .text_color(p.text_primary)
                    .child(self.title),
            )
            .when_some(self.subtitle, |el, sub| {
                el.child(
                    div()
                        .text_size(px(11.5))
                        .text_color(p.text_muted)
                        .child(sub),
                )
            })
            .when_some(self.action, |el, (id, label, on_click)| {
                el.child(
                    div()
                        .id(id)
                        .mt_1()
                        .px_3()
                        .h(px(26.0))
                        .flex()
                        .items_center()
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .bg(p.control)
                        .border_1()
                        .border_color(p.border_control)
                        .text_size(px(12.0))
                        .text_color(p.text_primary)
                        .hover(move |s| s.border_color(p.accent).text_color(p.accent))
                        .child(label)
                        .on_click(on_click),
                )
            })
    }
}

/// Builds a tooltip `AnyView` via `gpui_kit::component::tooltip::Tooltip`.
/// Pass directly to `element.tooltip(text_tooltip("..."))`.
pub fn text_tooltip(
    text: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text: SharedString = text.into();
    move |window, cx| Tooltip::new(text.clone()).build(window, cx)
}

/// Builds a tooltip `AnyView` with a trailing keyboard shortcut badge.
pub fn text_tooltip_with_kbd(
    text: impl Into<SharedString>,
    shortcut: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text: SharedString = text.into();
    let shortcut: SharedString = shortcut.into();
    move |window, cx| {
        let label = text.clone();
        let kbd = shortcut.clone();
        let p = palette(cx);
        Tooltip::element(move |_, _| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(label.clone())
                .child(
                    div()
                        .flex_shrink_0()
                        .px(px(4.0))
                        .py(px(1.0))
                        .rounded(px(3.0))
                        .bg(p.chrome)
                        .border_1()
                        .border_color(p.border_control)
                        .text_size(px(11.0))
                        .text_color(p.text_muted)
                        .child(kbd.clone()),
                )
        })
        .build(window, cx)
    }
}
