//! A provider sign-in as it happens (`AiLoginPanel.svelte`), driven by `ai-login` events: the
//! browser link (the engine has already opened it), a device code, progress, notes with links, and
//! whatever the flow asks the listener to type or choose. Made for one sign-in; let go of before it
//! ends (another provider picked, Settings closed), it cancels it.

use std::time::Duration;

use gpui::{
    div, prelude::*, px, ClipboardItem, Context, Entity, EventEmitter, FontWeight, SharedString,
    Window,
};
use gpui_component::button::ButtonVariants as _;
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{ActiveTheme as _, Icon, Sizable as _};
use limusic_core::ai::translate::AiProvider;
use serde_json::Value;

use super::{form, hub, HubEvent};
use crate::i18n::{ft, ftf};
use crate::theme;
use crate::ui::tracks::Hi;
use crate::ui::{motion, nav, toast, widgets};

/// How it ended: signed in, or let go of.
pub(super) struct Finished(pub bool);

#[derive(Clone)]
struct Link {
    url: String,
    label: Option<String>,
}

#[derive(Clone)]
struct PromptOption {
    id: String,
    label: String,
    description: Option<String>,
}

/// One step of a sign-in (`AiLoginEvent` in ai.ts), and the engine's final `done`.
enum Step {
    AuthUrl {
        url: String,
        instructions: Option<String>,
    },
    DeviceCode {
        user_code: String,
        verification_uri: String,
    },
    Progress {
        message: String,
    },
    Info {
        message: String,
        links: Vec<Link>,
    },
    Prompt {
        prompt_id: String,
        kind: String,
        message: String,
        placeholder: Option<String>,
        options: Vec<PromptOption>,
    },
    PromptClosed {
        prompt_id: String,
    },
    Done {
        ok: bool,
        error: Option<String>,
    },
}

impl Step {
    fn of(v: &Value) -> Option<Self> {
        let s = |k: &str| v[k].as_str().map(str::to_owned);
        let list = |k: &str| v[k].as_array().cloned().unwrap_or_default();
        Some(match v["type"].as_str()? {
            "auth_url" => Step::AuthUrl { url: s("url")?, instructions: s("instructions") },
            "device_code" => Step::DeviceCode {
                user_code: s("userCode")?,
                verification_uri: s("verificationUri")?,
            },
            "progress" => Step::Progress { message: s("message").unwrap_or_default() },
            "info" => Step::Info {
                message: s("message").unwrap_or_default(),
                links: list("links")
                    .iter()
                    .filter_map(|l| {
                        Some(Link {
                            url: l["url"].as_str()?.to_owned(),
                            label: l["label"].as_str().map(str::to_owned),
                        })
                    })
                    .collect(),
            },
            "prompt" => Step::Prompt {
                prompt_id: s("promptId")?,
                kind: s("kind").unwrap_or_else(|| "text".into()),
                message: s("message").unwrap_or_default(),
                placeholder: s("placeholder"),
                options: list("options")
                    .iter()
                    .filter_map(|o| {
                        Some(PromptOption {
                            id: o["id"].as_str()?.to_owned(),
                            label: o["label"].as_str().unwrap_or_default().to_owned(),
                            description: o["description"].as_str().map(str::to_owned),
                        })
                    })
                    .collect(),
            },
            "prompt_closed" => Step::PromptClosed { prompt_id: s("promptId")? },
            "done" => Step::Done { ok: v["ok"].as_bool().unwrap_or(false), error: s("error") },
            _ => return None,
        })
    }
}

struct Prompt {
    id: String,
    kind: String,
    message: String,
    options: Vec<PromptOption>,
    /// The answer being typed (not for a choice).
    field: Option<Entity<InputState>>,
}

pub(super) struct LoginPanel {
    provider: AiProvider,
    login_id: Option<String>,
    auth_url: Option<(String, Option<String>)>,
    device: Option<(String, String)>,
    progress: String,
    notes: Vec<(String, Vec<Link>)>,
    prompts: Vec<Prompt>,
    /// The prompt whose answer is on its way.
    sending: Option<String>,
    error: Option<String>,
    /// "link" or "code", for two seconds after it was copied.
    copied: Option<&'static str>,
    /// No more events matter: done, failed, or given up on.
    over: bool,
    since: std::time::Instant,
    _subs: Vec<gpui::Subscription>,
}

impl EventEmitter<Finished> for LoginPanel {}

impl LoginPanel {
    pub(super) fn new(provider: AiProvider, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let hub = hub(cx);
        let sub = cx.subscribe_in(&hub, window, |this, _, ev: &HubEvent, window, cx| {
            if let HubEvent::Login(v) = ev {
                this.on_step(v, window, cx);
            }
        });
        let mut this = LoginPanel {
            provider,
            login_id: None,
            auth_url: None,
            device: None,
            progress: String::new(),
            notes: Vec::new(),
            prompts: Vec::new(),
            sending: None,
            error: None,
            copied: None,
            over: false,
            since: std::time::Instant::now(),
            _subs: vec![sub],
        };
        this.start(cx);
        this
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        self.over = false;
        self.login_id = None;
        self.auth_url = None;
        self.device = None;
        self.progress.clear();
        self.notes.clear();
        self.prompts.clear();
        self.error = None;
        let app = nav::state(cx).app.clone();
        match limusic_core::ai::login(&app, &self.provider.id, "oauth") {
            Ok(id) => self.login_id = Some(id),
            Err(e) => {
                self.over = true;
                if e.to_lowercase().contains("cancel") {
                    cx.emit(Finished(false));
                } else {
                    self.error = Some(e);
                }
            }
        }
        cx.notify();
    }

    fn on_step(&mut self, v: &Value, window: &mut Window, cx: &mut Context<Self>) {
        if self.over || v["loginId"].as_str() != self.login_id.as_deref() {
            return;
        }
        let Some(step) = Step::of(v) else { return };
        match step {
            Step::AuthUrl { url, instructions } => self.auth_url = Some((url, instructions)),
            Step::DeviceCode { user_code, verification_uri } => {
                self.device = Some((user_code, verification_uri))
            }
            Step::Progress { message } => self.progress = message,
            Step::Info { message, links } => self.notes.push((message, links)),
            Step::Prompt { prompt_id, kind, message, placeholder, options } => {
                self.prompts.retain(|p| p.id != prompt_id);
                let field = (kind != "select").then(|| {
                    let hint = placeholder.clone().unwrap_or_else(|| {
                        if kind == "manual_code" {
                            ft("login.manual_code_placeholder")
                        } else {
                            String::new()
                        }
                    });
                    let masked = kind == "secret";
                    let field =
                        cx.new(|cx| InputState::new(window, cx).masked(masked).placeholder(hint));
                    let id = prompt_id.clone();
                    self._subs.push(cx.subscribe(&field, move |this, _, ev: &InputEvent, cx| {
                        match ev {
                            InputEvent::Change => cx.notify(),
                            InputEvent::PressEnter { .. } => this.answer(&id, None, cx),
                            _ => {}
                        }
                    }));
                    field
                });
                self.prompts.push(Prompt { id: prompt_id, kind, message, options, field });
            }
            Step::PromptClosed { prompt_id } => self.prompts.retain(|p| p.id != prompt_id),
            Step::Done { ok, error } => {
                self.over = true;
                if ok {
                    toast::success(cx, ftf("ai.signed_in", &[("provider", &self.provider.name)]));
                    cx.emit(Finished(true));
                } else if error.as_deref().is_some_and(|e| e.to_lowercase().contains("cancel")) {
                    cx.emit(Finished(false));
                } else {
                    self.error = Some(error.unwrap_or_else(|| ft("login.unknown")));
                }
            }
        }
        cx.notify();
    }

    /// Sends a prompt's answer: `choice` for a select, else what its field holds.
    fn answer(&mut self, prompt_id: &str, choice: Option<String>, cx: &mut Context<Self>) {
        let Some(p) = self.prompts.iter().find(|p| p.id == prompt_id) else { return };
        if self.sending.is_some() {
            return;
        }
        let value = match (choice, &p.field) {
            (Some(c), _) => c,
            (None, Some(f)) => {
                let v = f.read(cx).value().to_string();
                if v.trim().is_empty() {
                    return;
                }
                if p.kind == "secret" {
                    v
                } else {
                    v.trim().to_owned()
                }
            }
            (None, None) => return,
        };
        let id = prompt_id.to_owned();
        self.sending = Some(id.clone());
        cx.notify();
        let pid = id.clone();
        let job =
            limusic_core::rt::spawn(
                async move { limusic_core::ai::login_respond(&pid, &value).await },
            );
        cx.spawn(async move |this, cx| {
            let done = job.await.unwrap_or_else(|e| Err(e.to_string()));
            let _ = this.update(cx, |this, cx| {
                this.sending = None;
                match done {
                    Ok(()) => this.prompts.retain(|p| p.id != id),
                    Err(e) => toast::error(cx, e),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Gives the sign-in up: the engine is told, and the panel closes.
    fn cancel(&mut self, cx: &mut Context<Self>) {
        self.abandon();
        cx.emit(Finished(false));
    }

    fn abandon(&mut self) {
        if std::mem::replace(&mut self.over, true) {
            return;
        }
        if let Some(id) = self.login_id.clone() {
            limusic_core::rt::spawn(async move {
                let _ = limusic_core::ai::login_cancel(&id).await;
            });
        }
    }

    fn copy(&mut self, what: &'static str, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.copied = Some(what);
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let _ = this.update(cx, |this, cx| {
                if this.copied == Some(what) {
                    this.copied = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

impl Drop for LoginPanel {
    fn drop(&mut self) {
        self.abandon();
    }
}

/// An extra-small button with an icon (`size="xs"`).
fn small(
    id: impl Into<gpui::ElementId>,
    name: &'static str,
    label: String,
    secondary: bool,
) -> gpui_component::button::Button {
    let b = widgets::button(id).small().icon(Icon::new(Hi(name))).label(label).flex_none();
    if secondary {
        b.secondary()
    } else {
        b.outline()
    }
}

impl Render for LoginPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let (muted, danger, border) = (theme.muted_foreground, theme.danger, theme.border);
        let note = |text: String| {
            div().text_xs().line_height(px(19.5)).text_color(muted).min_w_0().child(text)
        };
        let busy = self.error.is_none();
        if busy {
            window.request_animation_frame();
        }
        let head = div()
            .flex()
            .items_center()
            .gap_2()
            .when(busy, |d| {
                d.child(div().size_4().flex_none().child(motion::loader(
                    self.since,
                    16.,
                    theme.primary,
                    motion::still(cx),
                )))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child(ftf("login.title", &[("provider", &self.provider.name)])),
            );

        let auth = self.auth_url.clone().map(|(url, instructions)| {
            let (open, copy) = (url.clone(), url.clone());
            let copied = self.copied == Some("link");
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(note(instructions.unwrap_or_else(|| ft("login.browser_opened"))))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            small("login-open", "LinkSquare02Icon", ft("login.open_page"), true)
                                .on_click(move |_, _, cx| cx.open_url(&open)),
                        )
                        .child(
                            small(
                                "login-copy",
                                "Copy01Icon",
                                ft(if copied { "login.link_copied" } else { "login.copy_link" }),
                                false,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| this.copy("link", copy.clone(), cx),
                            )),
                        ),
                )
                .child(
                    div()
                        .truncate()
                        .font_family(theme.mono_font_family.clone())
                        .text_size(px(11.))
                        .text_color(muted)
                        .child(url),
                )
        });

        let device = self.device.clone().map(|(code, uri)| {
            let copy = code.clone();
            let copied = self.copied == Some("code");
            div().flex().flex_col().gap_2().child(note(ft("login.device_code"))).child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .rounded(theme::radius_md())
                            .border_1()
                            .border_color(border)
                            .bg(theme.background)
                            .px_3()
                            .py_1p5()
                            .font_family(theme.mono_font_family.clone())
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(code),
                    )
                    .child(
                        small(
                            "login-copy-code",
                            "Copy01Icon",
                            ft(if copied { "login.code_copied" } else { "login.copy_code" }),
                            false,
                        )
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.copy("code", copy.clone(), cx)),
                        ),
                    )
                    .child(
                        small(
                            "login-verify",
                            "LinkSquare02Icon",
                            ft("login.open_verification"),
                            true,
                        )
                        .on_click(move |_, _, cx| cx.open_url(&uri)),
                    ),
            )
        });

        let notes = self.notes.iter().enumerate().map(|(i, (message, links))| {
            div().flex().flex_col().gap_1p5().child(note(message.clone())).when(
                !links.is_empty(),
                |d| {
                    d.child(div().flex().flex_wrap().gap_2().children(
                        links.iter().enumerate().map(|(j, l)| {
                            let url = l.url.clone();
                            small(
                                SharedString::from(format!("login-note-{i}-{j}")),
                                "LinkSquare02Icon",
                                l.label.clone().filter(|s| !s.is_empty()).unwrap_or(l.url.clone()),
                                false,
                            )
                            .max_w(px(240.))
                            .on_click(move |_, _, cx| cx.open_url(&url))
                        }),
                    ))
                },
            )
        });

        let prompts = self.prompts.iter().map(|p| {
            let sending = self.sending.as_deref() == Some(p.id.as_str());
            let body = match &p.field {
                None => div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(p.options.iter().enumerate().map(|(n, o)| {
                        let (pid, choice) = (p.id.clone(), o.id.clone());
                        let key = SharedString::from(format!("login-option-{}-{n}", p.id));
                        let (label, desc) = (o.label.clone(), o.description.clone());
                        motion::hovered(key.clone(), {
                            let weak = cx.entity().downgrade();
                            move |h, _, cx| {
                                let theme = cx.theme();
                                let el = div()
                                    .id(key)
                                    .rounded(theme::radius_md())
                                    .border_1()
                                    .border_color(theme.border)
                                    .bg(motion::mix(theme.background, theme.muted, h.t))
                                    .px_3()
                                    .py_2()
                                    .when(sending, |d| d.opacity(0.5))
                                    .when(!sending, |d| {
                                        d.cursor_pointer().on_click(move |_, _, cx| {
                                            let (pid, choice) = (pid.clone(), choice.clone());
                                            let _ = weak.update(cx, |this, cx| {
                                                this.answer(&pid, Some(choice), cx)
                                            });
                                        })
                                    })
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(label.clone()),
                                    )
                                    .children(desc.clone().map(|d| {
                                        div().text_xs().text_color(theme.muted_foreground).child(d)
                                    }));
                                h.track(el).into_any_element()
                            }
                        })
                    }))
                    .into_any_element(),
                Some(field) => {
                    let ready = !field.read(cx).value().trim().is_empty();
                    let pid = p.id.clone();
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(field)
                                    .rounded(theme::radius_4xl())
                                    .min_h(px(32.))
                                    .text_xs()
                                    .when(p.kind != "text", |i| {
                                        i.font_family(theme.mono_font_family.clone())
                                    }),
                            ),
                        )
                        .child(
                            form::primary(
                                SharedString::from(format!("login-send-{}", p.id)),
                                ft("common.continue"),
                                sending || !ready,
                            )
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.answer(&pid, None, cx)),
                            ),
                        )
                        .into_any_element()
                }
            };
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().text_xs().line_height(px(19.5)).child(p.message.clone()))
                .child(body)
        });

        let foot = if let Some(error) = &self.error {
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .items_start()
                        .gap_1p5()
                        .text_xs()
                        .text_color(danger)
                        .child(
                            widgets::icon("Alert02Icon")
                                .size(px(14.))
                                .flex_none()
                                .mt(px(1.))
                                .text_color(danger),
                        )
                        .child(div().min_w_0().child(ftf("login.failed", &[("error", error)]))),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            form::primary("login-retry", ft("login.try_again"), false)
                                .on_click(cx.listener(|this, _, _, cx| this.start(cx))),
                        )
                        .child(
                            widgets::button("login-close")
                                .custom(widgets::ghost(theme.foreground, cx))
                                .label(ft("common.close"))
                                .px_3()
                                .on_click(cx.listener(|_, _, _, cx| cx.emit(Finished(false)))),
                        ),
                )
        } else {
            let waiting =
                self.auth_url.is_none() && self.device.is_none() && self.prompts.is_empty();
            let line = if waiting {
                Some(if self.progress.is_empty() {
                    ft("login.waiting")
                } else {
                    self.progress.clone()
                })
            } else {
                (!self.progress.is_empty()).then(|| self.progress.clone())
            };
            div().flex().flex_col().gap_3().children(line.map(note)).child(
                div().child(
                    widgets::button("login-cancel")
                        .custom(widgets::ghost(theme.foreground, cx))
                        .label(ft("common.cancel"))
                        .px_3()
                        .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                ),
            )
        };

        div()
            .flex()
            .flex_col()
            .gap_3()
            .rounded(theme::radius_lg())
            .border_1()
            .border_color(border)
            .bg(theme.muted.opacity(0.3))
            .p_3()
            .child(head)
            .children(auth)
            .children(device)
            .children(notes)
            .children(prompts)
            .child(foot)
    }
}
