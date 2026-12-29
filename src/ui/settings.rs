use super::*;
use crate::{
    DEEPL, Parlo, apply_keep_loaded, check_for_update, clip, config, input, install_update, lang,
    models::{Kind, MODELS, Model},
    start_download,
    update::{self, State, VERSION},
};
use gpui::{AnyElement, Context, Stateful, TitlebarOptions, size};
use std::sync::atomic::Ordering::Relaxed;

#[cfg(target_os = "macos")]
use crate::permissions::{self, Mic, Permissions};

pub struct Settings {
    #[cfg(target_os = "macos")]
    permissions: Permissions,
}

pub fn open(cx: &mut App) {
    if let Some(h) = cx.global::<Parlo>().settings
        && h.update(cx, |_, window, _| {
            window.activate_window();
            take_focus(window);
        })
        .is_ok()
    {
        return;
    }
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(680.0), px(760.0)),
            cx,
        ))),
        titlebar: Some(TitlebarOptions { title: Some("Parlo".into()), ..Default::default() }),
        window_min_size: Some(size(px(520.0), px(400.0))),
        ..Default::default()
    };
    let opening = cx.open_window(options, |window, cx| {
        take_focus(window);
        cx.new(|cx| {
            cx.observe_global::<Parlo>(|_, cx| cx.notify()).detach();
            cx.on_release(|_, cx| {
                // Closing the window mid-capture gives the old shortcut back.
                if cx.global::<Parlo>().capturing {
                    cx.global_mut::<Parlo>().capturing = false;
                    input::capture(false);
                }
            })
            .detach();
            // System Settings doesn't tell when a permission changes.
            #[cfg(target_os = "macos")]
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
                    let now = Permissions::now();
                    let shown = this.update(cx, |this: &mut Settings, cx| {
                        if this.permissions != now {
                            this.permissions = now;
                            cx.notify();
                        }
                    });
                    if shown.is_err() {
                        break;
                    }
                }
            })
            .detach();
            Settings {
                #[cfg(target_os = "macos")]
                permissions: Permissions::now(),
            }
        })
    });
    cx.spawn(async move |cx| {
        if let Ok(h) = opening.await {
            cx.update(|cx| cx.global_mut::<Parlo>().settings = Some(h));
        }
    })
    .detach();
}

fn gigabytes(bytes: u64) -> String {
    if bytes < 1_000_000_000 {
        format!("{} MB", bytes / 1_000_000)
    } else {
        format!("{:.1} GB", bytes as f64 / 1e9)
    }
}

fn heading(t: Theme, title: &'static str, about: &'static str) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(div().text_size(px(18.0)).font_weight(gpui::FontWeight::SEMIBOLD).child(title))
        .child(div().text_color(t.muted).child(about))
}

fn button(t: Theme, id: impl Into<gpui::ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .px_3()
        .py(px(5.0))
        .rounded_md()
        .border_1()
        .border_color(t.line)
        .hover(|s| s.bg(t.hover))
        .child(label.into())
}

fn radio(t: Theme, on: bool) -> Div {
    div()
        .flex_none()
        .mt(px(2.0))
        .size(px(16.0))
        .rounded_full()
        .border_2()
        .border_color(if on { t.accent } else { t.muted })
        .flex()
        .items_center()
        .justify_center()
        .when(on, |d| d.child(div().size(px(8.0)).rounded_full().bg(t.accent)))
}

fn switch(
    t: Theme,
    id: &'static str,
    on: bool,
    label: &'static str,
    about: &'static str,
    flip: impl Fn(&mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap_4()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(label)
                .child(div().text_size(px(13.0)).text_color(t.muted).child(about)),
        )
        .child(
            div()
                .flex_none()
                .w(px(38.0))
                .h(px(22.0))
                .p(px(3.0))
                .rounded_full()
                .flex()
                .when(on, |d| d.justify_end())
                .bg(if on { t.accent } else { t.line })
                .child(div().size(px(16.0)).rounded_full().bg(if on { t.on_accent } else { t.card })),
        )
        .on_click(move |_, _, cx| flip(cx))
}

fn card(t: Theme) -> Div {
    div().flex().flex_col().rounded_lg().border_1().border_color(t.line).bg(t.card)
}

/// A selectable row: the model list and the DeepL option share it.
fn option_row(
    t: Theme,
    id: &'static str,
    first: bool,
    on: bool,
    name: &'static str,
    recommended: bool,
    lines: [&'static str; 2],
    action: AnyElement,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_start()
        .gap_3()
        .p_3()
        .when(!first, |d| d.border_t_1().border_color(t.line))
        .child(radio(t, on))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .child(name)
                        .when(recommended, |d| {
                            d.child(
                                div()
                                    .px_2()
                                    .rounded_full()
                                    .bg(t.accent)
                                    .text_color(t.on_accent)
                                    .text_size(px(11.0))
                                    .child("Recommended"),
                            )
                        }),
                )
                .children(
                    lines.map(|l| div().text_size(px(13.0)).text_color(t.muted).child(l)),
                ),
        )
        .child(action)
}

fn model_row(t: Theme, p: &Parlo, m: &'static Model, first: bool) -> Stateful<Div> {
    let installed = m.installed();
    let on = installed && p.chosen(m.kind) == m.id;
    let action = if let Some(d) = p.downloads.get(m.id) {
        let (done, cancel) = (d.have as f32 / m.size as f32, d.cancel.clone());
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .child(
                div()
                    .w(px(90.0))
                    .h(px(6.0))
                    .rounded_full()
                    .bg(t.line)
                    .child(div().h_full().w(gpui::relative(done)).rounded_full().bg(t.accent)),
            )
            .child(div().w(px(36.0)).text_size(px(13.0)).child(format!("{:.0}%", done * 100.0)))
            .child(
                button(t, ("cancel", m.size), "Cancel")
                    .on_click(move |_, _, _| cancel.store(true, Relaxed)),
            )
            .into_any_element()
    } else if !installed {
        button(t, ("download", m.size), format!("Download {}", gigabytes(m.size)))
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                start_download(m, cx);
            })
            .into_any_element()
    } else if !on {
        button(t, ("remove", m.size), "Remove")
            .text_color(t.muted)
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                m.remove();
                cx.refresh_windows();
            })
            .into_any_element()
    } else {
        div().text_size(px(13.0)).text_color(t.muted).child("In use").into_any_element()
    };
    option_row(t, m.id, first, on, m.name, m.recommended, [m.about, m.stats], action)
        .when(installed && !on, |d| d.hover(|s| s.bg(t.hover)))
        .on_click(move |_, _, cx| {
            if m.installed() {
                cx.global_mut::<Parlo>().choose(m.kind, m.id);
            }
        })
}

fn deepl_row(t: Theme, p: &Parlo) -> Stateful<Div> {
    let has_key = p.has_deepl_key;
    let action = if has_key {
        button(t, "forget-key", "Remove key").text_color(t.muted).on_click(|_, _, cx| {
            cx.stop_propagation();
            config::set_deepl_key(None);
            let p = cx.global_mut::<Parlo>();
            p.has_deepl_key = false;
            if p.cfg.translate_model == DEEPL {
                p.choose(Kind::Translate, "hymt3-7b");
            }
        })
    } else {
        button(t, "paste-key", "Paste API key").on_click(|_, _, cx| {
            cx.stop_propagation();
            let key = clip::read().unwrap_or_default().trim().to_string();
            let plausible = (20..=80).contains(&key.len())
                && key.chars().all(|c| c.is_ascii_alphanumeric() || "-:_".contains(c));
            let p = cx.global_mut::<Parlo>();
            if plausible {
                config::set_deepl_key(Some(&key));
                p.has_deepl_key = true;
                p.notice = None;
                p.choose(Kind::Translate, DEEPL);
            } else {
                p.notice = Some("Copy your DeepL API key first, then press Paste API key.".into());
            }
        })
    };
    let on = has_key && p.cfg.translate_model == DEEPL;
    let lines = [
        "Sends the selected text to DeepL. Needs your own API key and internet.",
        if cfg!(windows) { "The key is kept in Windows Credential Manager" } else { "The key is kept in your keychain" },
    ];
    option_row(t, DEEPL, false, on, "DeepL", false, lines, action.into_any_element())
        .when(has_key && !on, |d| d.hover(|s| s.bg(t.hover)))
        .on_click(|_, _, cx| {
            if cx.global::<Parlo>().has_deepl_key {
                cx.global_mut::<Parlo>().choose(Kind::Translate, DEEPL);
            }
        })
}

/// None for a build run from cargo's target folder, which never updates.
fn update_card(t: Theme, p: &Parlo) -> Option<Div> {
    update::installed()?;
    let status = match &p.update {
        State::Idle => format!("Parlo {VERSION}"),
        State::Busy => "Looking for a new version…".into(),
        State::Current => format!("Parlo {VERSION} is the latest version"),
        State::Ready(v) => format!("Parlo {v} is ready. Installing it takes a second."),
        State::Failed(e) => e.clone(),
    };
    let failed = matches!(p.update, State::Failed(_));
    let action = match p.update {
        State::Busy => None,
        State::Ready(_) => Some(button(t, "install-update", "Restart and update").on_click(|_, _, cx| install_update(cx))),
        _ => Some(button(t, "check-update", "Check now").on_click(|_, _, cx| check_for_update(cx))),
    };
    let about = if cfg!(windows) {
        "Looks for new versions on GitHub and installs them while you’re not using Parlo."
    } else {
        "Looks for new versions on GitHub and tells you when one is ready."
    };
    let auto = switch(t, "auto-update", p.cfg.auto_update, "Update automatically", about, |cx| {
        let p = cx.global_mut::<Parlo>();
        p.cfg.auto_update = !p.cfg.auto_update;
        p.cfg.save();
    });
    let status = div()
        .flex_1()
        .min_w_0()
        .text_size(px(13.0))
        .text_color(if failed { t.danger } else { t.muted })
        .child(status);
    let row = div().flex().items_center().gap_4().min_h(px(32.0)).child(status).children(action);
    Some(card(t).p_3().gap_3().child(auto).child(row))
}

fn wallpaper_card(t: Theme, p: &Parlo) -> Div {
    use crate::wallpaper::{Job, WALLPAPER};
    card(t).p_3().child(switch(
        t,
        "wallpaper",
        p.cfg.daily_wallpaper,
        "Daily wallpaper",
        "Puts Bing’s image of the day on your desktop and lock screen.",
        |cx| {
            let p = cx.global_mut::<Parlo>();
            p.cfg.daily_wallpaper = !p.cfg.daily_wallpaper;
            p.cfg.save();
            p.notice = None;
            let job = if p.cfg.daily_wallpaper { Job::TurnOn } else { Job::Stop };
            let _ = WALLPAPER.send(job);
        },
    ))
}

/// Shown until macOS has granted both permissions.
#[cfg(target_os = "macos")]
fn permissions_card(t: Theme, now: Permissions) -> Option<Div> {
    let row = |id: &'static str, name: &'static str, about: &'static str, action: &'static str, ask: fn()| {
        div()
            .flex()
            .items_center()
            .gap_4()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(name)
                    .child(div().text_size(px(13.0)).text_color(t.muted).child(about)),
            )
            .child(button(t, id, action).on_click(move |_, _, _| ask()))
    };
    let accessibility = (!now.accessibility).then(|| {
        row(
            "allow-accessibility",
            "Accessibility",
            "Lets the shortcuts work in every app, and pastes for you. Turn on Parlo in the list.",
            "Open System Settings",
            permissions::open_accessibility,
        )
    });
    let microphone = (now.microphone != Mic::Allowed).then(|| {
        let action = if now.microphone == Mic::NotAsked { "Allow" } else { "Open System Settings" };
        row(
            "allow-microphone",
            "Microphone",
            "Only listens while you dictate. The audio stays on this Mac.",
            action,
            permissions::ask_microphone,
        )
    });
    if accessibility.is_none() && microphone.is_none() {
        return None;
    }
    let title = div().font_weight(gpui::FontWeight::SEMIBOLD).child("Parlo needs your permission");
    Some(card(t).border_color(t.danger).p_3().gap_3().child(title).children(accessibility).children(microphone))
}

impl Render for Settings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(window);
        let p = cx.global::<Parlo>();
        let models = |kind| {
            MODELS
                .iter()
                .filter(move |m| m.kind == kind)
                .enumerate()
                .map(|(i, m)| model_row(t, p, m, i == 0))
                .collect::<Vec<_>>()
        };
        #[cfg(target_os = "macos")]
        let permissions = permissions_card(t, self.permissions);
        #[cfg(not(target_os = "macos"))]
        let permissions: Option<Div> = None;
        let capturing = p.capturing;
        let shortcut = div()
            .flex()
            .items_center()
            .gap_3()
            .p_3()
            .child(
                div().flex_1().min_w_0().child("Shortcut").child(
                    div()
                        .text_size(px(13.0))
                        .text_color(if p.hotkey_ok || capturing { t.muted } else { t.danger })
                        .child(if capturing {
                            if cfg!(windows) {
                                "Press the key you want, or Esc to keep the current one"
                            } else {
                                "Hold ⌘, ⌃ or ⌥ and press a key, or press a function key. Esc keeps the current one."
                            }
                        } else if p.hotkey_ok {
                            "Press once to start, again to stop"
                        } else if cfg!(windows) {
                            "Another app is using this shortcut. Close it or pick a different key."
                        } else {
                            "Works once Parlo has the Accessibility permission"
                        }),
                ),
            )
            .child(
                div().font_weight(gpui::FontWeight::MEDIUM).child(if capturing {
                    "…".to_string()
                } else {
                    input::label(p.cfg.hotkey)
                }),
            )
            .child(
                button(t, "rebind", if capturing { "Cancel" } else { "Change" }).on_click(
                    move |_, _, cx| {
                        cx.global_mut::<Parlo>().capturing = !capturing;
                        input::capture(!capturing);
                    },
                ),
            );
        let languages = lang::LANGS.iter().map(|&(code, name, _)| {
            let on = p.cfg.languages.iter().any(|l| l == code);
            div()
                .id(code)
                .px(px(10.0))
                .py(px(3.0))
                .rounded_full()
                .border_1()
                .border_color(if on { t.accent } else { t.line })
                .when(on, |d| d.bg(t.accent).text_color(t.on_accent))
                .when(!on, |d| d.hover(|s| s.bg(t.hover)))
                .child(name)
                .on_click(move |_, _, cx| {
                    let p = cx.global_mut::<Parlo>();
                    if !on {
                        p.cfg.languages.push(code.into());
                    } else if p.cfg.languages.len() > 2 {
                        // Two is the minimum: one to read, one to translate into.
                        p.cfg.languages.retain(|l| l != code);
                    }
                    p.cfg.save();
                })
        });

        div()
            .id("settings")
            .size_full()
            .overflow_y_scroll()
            .bg(t.bg)
            .text_color(t.text)
            .text_size(px(14.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .p_6()
                    .children(p.notice.clone().map(|n| {
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .p_3()
                            .rounded_lg()
                            .border_1()
                            .border_color(t.danger)
                            .child(icon(WARN, 15.0, t.danger))
                            .child(div().flex_1().min_w_0().child(n))
                    }))
                    .children(permissions)
                    .child(heading(
                        t,
                        "Dictation",
                        if p.cfg.auto_paste && !p.cfg.keep_in_clipboard {
                            "Press the mic key, speak, press it again. The text appears where you’re typing."
                        } else {
                            "Press the mic key, speak, press it again. The text is in your clipboard."
                        },
                    ))
                    .child(card(t).child(shortcut))
                    .child(card(t).children(models(Kind::Speech)))
                    .child(card(t).p_3().gap_4().child(switch(
                        t,
                        "fillers",
                        p.cfg.remove_fillers,
                        "Leave out filler words",
                        "Drops “um”, repeats and false starts. Cohere models only.",
                        |cx| {
                            let p = cx.global_mut::<Parlo>();
                            p.cfg.remove_fillers = !p.cfg.remove_fillers;
                            p.cfg.save();
                        },
                    ))
                    .child(switch(
                        t,
                        "auto-paste",
                        p.cfg.auto_paste,
                        "Paste automatically",
                        "Pastes the text where you’re typing.",
                        |cx| {
                            let p = cx.global_mut::<Parlo>();
                            p.cfg.auto_paste = !p.cfg.auto_paste;
                            p.cfg.save();
                        },
                    ))
                    .children(p.cfg.auto_paste.then(|| switch(
                        t,
                        "keep-in-clipboard",
                        p.cfg.keep_in_clipboard,
                        "Keep the text in the clipboard",
                        "Turn off to put back what you had copied before, right after pasting.",
                        |cx| {
                            let p = cx.global_mut::<Parlo>();
                            p.cfg.keep_in_clipboard = !p.cfg.keep_in_clipboard;
                            p.cfg.save();
                        },
                    ))))
                    .child(div().h_2())
                    .child(heading(
                        t,
                        "Translation",
                        if cfg!(windows) {
                            "Select text anywhere, hold Ctrl and press C twice."
                        } else {
                            "Select text anywhere, hold ⌘ and press C twice."
                        },
                    ))
                    .child(card(t).children(models(Kind::Translate)).child(deepl_row(t, p)))
                    .child(
                        card(t)
                            .p_3()
                            .gap_3()
                            .child(
                                div().child("Languages").child(
                                    div()
                                        .text_size(px(13.0))
                                        .text_color(t.muted)
                                        .child("Offered in the popup. Parlo remembers your last pick for each source language."),
                                ),
                            )
                            .child(div().flex().flex_wrap().gap_2().children(languages)),
                    )
                    .child(div().h_2())
                    .child(wallpaper_card(t, p))
                    .child(card(t).p_3().gap_4().child(switch(
                        t,
                        "autostart",
                        p.autostart,
                        "Start when I sign in",
                        "No model is loaded until you use it, and it’s let go after 20 idle minutes.",
                        |cx| {
                            let p = cx.global_mut::<Parlo>();
                            p.autostart = !p.autostart;
                            config::set_autostart(p.autostart);
                        },
                    ))
                    .child(switch(
                        t,
                        "keep",
                        p.cfg.keep_loaded,
                        "Keep models loaded",
                        "Skips the short wait after a break, but holds on to about 7 GB of video memory.",
                        |cx| {
                            let p = cx.global_mut::<Parlo>();
                            p.cfg.keep_loaded = !p.cfg.keep_loaded;
                            p.cfg.save();
                            apply_keep_loaded(cx);
                        },
                    )))
                    .children(update_card(t, p)),
            )
    }
}
