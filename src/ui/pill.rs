//! The small bar at the bottom of the screen while dictating. It never takes focus,
//! so the app being typed in stays active.
use super::*;
use crate::{Event, Parlo, Pill, cancel_dictation, send};
use gpui::{Context, Task, size};
use std::{collections::VecDeque, time::Duration};
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::*;

const BARS: usize = 30;
/// Stops a recording that was probably forgotten.
const LONGEST: Duration = Duration::from_secs(15 * 60);

pub struct PillView {
    levels: VecDeque<f32>,
    stopping: bool,
    _tick: Task<()>,
}

pub fn open(cx: &mut App) {
    let options = floating(size(px(340.0), px(52.0)), 52.0, Place::Bottom, false, cx);
    cx.open_window(options, |window, cx| {
        // On macOS a pop-up is already a panel that doesn't take focus.
        #[cfg(windows)]
        if let Some(h) = hwnd(window) {
            unsafe {
                let style = GetWindowLongPtrW(h, GWL_EXSTYLE) | WS_EX_NOACTIVATE.0 as isize;
                SetWindowLongPtrW(h, GWL_EXSTYLE, style);
            }
        }
        cx.new(|cx| {
            cx.observe_global_in::<Parlo>(window, |_, window, cx| {
                if matches!(cx.global::<Parlo>().pill, Pill::Hidden) {
                    window.remove_window();
                }
                cx.notify();
            })
            .detach();
            PillView {
                levels: VecDeque::from(vec![0.0; BARS]),
                stopping: false,
                _tick: cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor().timer(Duration::from_millis(40)).await;
                        if this.update(cx, |this: &mut PillView, cx| this.tick(cx)).is_err() {
                            break;
                        }
                    }
                }),
            }
        })
    })
    .detach();
}

impl PillView {
    fn tick(&mut self, cx: &mut Context<Self>) {
        let p = cx.global::<Parlo>();
        let Pill::Recording(since) = p.pill else { return };
        let level = p.recorder.as_ref().map_or(0.0, |r| r.level());
        // Loudness is logarithmic: map -55..-15 dB onto the bar height.
        let db = 20.0 * level.max(1e-6).log10();
        self.levels.pop_front();
        self.levels.push_back(((db + 55.0) / 40.0).clamp(0.0, 1.0));
        if since.elapsed() > LONGEST && !self.stopping {
            self.stopping = true;
            send(Event::MicKey);
        }
        cx.notify();
    }
}

impl Render for PillView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(window);
        let message = |glyph, color: Rgba, text: &str| {
            let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
            div()
                .flex()
                .items_center()
                .gap_3()
                .w_full()
                .child(icon(glyph, 14.0, color))
                .child(div().flex_1().min_w_0().truncate().child(SharedString::from(line)))
        };
        let body = match &cx.global::<Parlo>().pill {
            Pill::Hidden => div(),
            Pill::Recording(since) => {
                let s = since.elapsed().as_secs();
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .w_full()
                    .child(div().flex_none().size(px(9.0)).rounded_full().bg(t.danger))
                    .child(
                        div().flex_1().flex().items_center().gap(px(3.0)).h(px(26.0)).children(
                            self.levels.iter().map(|l| {
                                div().w(px(3.0)).h(px(3.0 + l * 22.0)).rounded_full().bg(t.accent)
                            }),
                        ),
                    )
                    .child(
                        div().flex_none().text_color(t.muted).child(format!("{}:{:02}", s / 60, s % 60)),
                    )
                    .child(
                        div()
                            .id("cancel")
                            .flex_none()
                            .p(px(6.0))
                            .rounded_full()
                            .hover(|s| s.bg(t.hover))
                            .child(icon(CLOSE, 10.0, t.muted))
                            .on_click(|_, _, cx| cancel_dictation(cx)),
                    )
            }
            Pill::Working => message(MIC, t.accent, "Transcribing…"),
            Pill::Done(text) => message(CHECK, t.accent, &format!("Copied: {text}")),
            Pill::Update(text) => message(CHECK, t.accent, text),
            Pill::Problem(text) => message(WARN, t.danger, text),
        };
        div()
            .size_full()
            .flex()
            .items_center()
            .px_4()
            .rounded(px(26.0))
            .border_1()
            .border_color(t.line)
            .bg(t.bg)
            .text_color(t.text)
            .text_size(px(14.0))
            .child(body)
    }
}
