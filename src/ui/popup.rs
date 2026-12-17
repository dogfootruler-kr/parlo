//! The translation popup. It opens beside the selection, fills in as the model
//! writes, and closes on Esc or when focus moves elsewhere.
use super::*;
use crate::{Parlo, close_popup, lang, retarget};
use gpui::{Context, FocusHandle, KeyDownEvent, size};

const WIDTH: f32 = 460.0;
const CHROME: f32 = 46.0 + 46.0 + 2.0;
const SMALLEST: f32 = 60.0;
const TALLEST: f32 = 380.0;

pub struct PopupView {
    focus: FocusHandle,
    was_active: bool,
}

pub fn open(cx: &mut App) {
    let size = size(px(WIDTH), px(CHROME + SMALLEST));
    let options = floating(size, CHROME + TALLEST, Place::Pointer, true, cx);
    cx.open_window(options, |window, cx| {
        take_focus(window);
        cx.new(|cx| {
            cx.observe_global_in::<Parlo>(window, |_, window, cx| {
                if cx.global::<Parlo>().popup.is_none() {
                    window.remove_window();
                }
                cx.notify();
            })
            .detach();
            cx.observe_window_activation(window, |this: &mut PopupView, window, cx| {
                if window.is_window_active() {
                    this.was_active = true;
                } else if this.was_active {
                    close_popup(false, cx);
                }
            })
            .detach();
            let focus = cx.focus_handle();
            window.focus(&focus, cx);
            PopupView { focus, was_active: false }
        })
    })
    .detach();
}

fn on_key(e: &KeyDownEvent, cx: &mut App) {
    let k = &e.keystroke;
    match k.key.as_str() {
        "escape" => close_popup(false, cx),
        "enter" => close_popup(true, cx),
        "c" if (k.modifiers.control || k.modifiers.platform) && !e.is_held => close_popup(true, cx),
        "tab" => {
            let p = cx.global::<Parlo>();
            let Some(popup) = &p.popup else { return };
            let langs: Vec<_> = p.cfg.languages.iter().filter(|l| **l != popup.from).collect();
            let now = langs.iter().position(|l| **l == popup.to).unwrap_or(0);
            if let Some(next) = langs.get((now + 1) % langs.len().max(1)).map(|s| s.to_string()) {
                retarget(next, cx);
            }
        }
        _ => {}
    }
}

impl Render for PopupView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(window);
        let p = cx.global::<Parlo>();
        let Some(popup) = &p.popup else { return div().into_any_element() };

        let chips = p.cfg.languages.iter().filter(|l| **l != popup.from).map(|l| {
            let (code, on) = (l.clone(), *l == popup.to);
            div()
                .id(SharedString::from(l.clone()))
                .px(px(10.0))
                .py(px(3.0))
                .rounded_full()
                .text_size(px(13.0))
                .when(on, |d| d.bg(t.accent).text_color(t.on_accent))
                .when(!on, |d| d.text_color(t.muted).hover(|s| s.bg(t.hover)))
                .child(lang::name(l))
                .on_click(move |_, _, cx| retarget(code.clone(), cx))
        });
        let header = div()
            .flex_none()
            .h(px(46.0))
            .flex()
            .items_center()
            .gap_1()
            .px_3()
            .children(chips)
            .child(div().flex_1())
            .child(
                div()
                    .id("close")
                    .p(px(7.0))
                    .rounded_md()
                    .hover(|s| s.bg(t.hover))
                    .child(icon(CLOSE, 10.0, t.muted))
                    .on_click(|_, _, cx| close_popup(false, cx)),
            );

        let (text, color) = match &popup.error {
            Some(e) => (e.clone(), t.danger),
            None if popup.output.is_empty() => ("Translating…".into(), t.muted),
            None => (popup.output.clone(), t.text),
        };
        // Paragraphs are separate elements so blank lines keep their height.
        let lines: Vec<Div> = text
            .lines()
            .map(|l| div().min_h(px(22.0)).child(SharedString::from(l.to_string())))
            .collect();
        let body = div().id("text").flex_1().min_h_0().overflow_y_scroll().child(
            div()
                .w_full()
                .on_children_prepainted(|children, window, cx| {
                    // Grow or shrink the window to fit what was just laid out.
                    let height: f32 = children.iter().map(|b| f32::from(b.size.height)).sum();
                    let want = CHROME + (height + 12.0).clamp(SMALLEST, TALLEST);
                    if (f32::from(window.bounds().size.height) - want).abs() > 1.0 {
                        window.defer(cx, move |window, _| window.resize(size(px(WIDTH), px(want))));
                    }
                })
                .child(
                    div()
                        .px_4()
                        .text_size(px(15.0))
                        .line_height(px(22.0))
                        .text_color(color)
                        .children(lines),
                ),
        );

        let can_copy = !popup.output.is_empty();
        let (copy, hint) = if popup.copy_when_done && popup.error.is_none() {
            ("Copying when finished", "")
        } else {
            ("Copy", "Enter")
        };
        let footer = div()
            .flex_none()
            .h(px(46.0))
            .flex()
            .items_center()
            .justify_between()
            .px_3()
            .text_size(px(12.0))
            .text_color(t.muted)
            .child(match popup.from.as_str() {
                "other" => String::new(),
                from => format!("From {}", lang::name(from)),
            })
            .child(
                div()
                    .id("copy")
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py(px(5.0))
                    .rounded_md()
                    .text_size(px(13.0))
                    .when(!can_copy, |d| d.opacity(0.4))
                    .when(can_copy, |d| {
                        d.text_color(t.text)
                            .hover(|s| s.bg(t.hover))
                            .on_click(|_, _, cx| close_popup(true, cx))
                    })
                    .child(icon(COPY, 13.0, t.accent))
                    .child(copy)
                    .child(div().text_color(t.muted).child(hint)),
            );

        div()
            .track_focus(&self.focus)
            .on_key_down(|e, _, cx| on_key(e, cx))
            .size_full()
            .flex()
            .flex_col()
            .rounded(px(12.0))
            .border_1()
            .border_color(t.line)
            .bg(t.bg)
            .text_color(t.text)
            .child(header)
            .child(body)
            .child(footer)
            .into_any_element()
    }
}
