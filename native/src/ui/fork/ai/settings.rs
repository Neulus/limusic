//! Settings ▸ AI translation (`AiSettings.svelte`). Its own tab, like Scrobbling: a provider account
//! to sign in to, a model to pick and a cache server are too much for a corner of Playback. Every
//! change writes the whole config at once (`limusic_core::ai::set_config`).

use std::sync::Arc;
use std::time::Instant;

use gpui::{div, prelude::*, px, AnyElement, App, Context, Entity, FontWeight, Window};
use gpui_component::button::ButtonVariants as _;
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::switch::Switch;
use gpui_component::{ActiveTheme as _, Icon, Sizable as _};
use limusic_core::ai::config::{AiConfig, WordMatcher};
use limusic_core::ai::translate::{AiClassifierProvider, AiModel, AiProvider};
use limusic_core::ai::AiRuntime;
use limusic_core::state::AppState;

use super::form::{self, Choice, Row};
use super::login::{Finished, LoginPanel};
use super::{hub, save, Hub};
use crate::i18n::{ft, ftf};
use crate::theme;
use crate::ui::tracks::Hi;
use crate::ui::{motion, toast, widgets};

/// Offered whatever the UI language is; the app's own language is the first choice.
const TARGETS: [&str; 13] =
    ["ko", "en", "ja", "zh-Hans", "zh-Hant", "es", "fr", "de", "pt-BR", "ru", "vi", "id", "th"];
/// The "follow something else" choices, which save as empty.
const FOLLOW_APP: &str = ":app";
const DEFAULT_MODEL: &str = ":default";
const AUTO_REASONING: &str = ":auto";
const NO_WORD_MATCHER: &str = ":none";
const LEVELS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

#[derive(Clone, Copy)]
enum AccountRole {
    Translation,
    WordMatching,
}

struct AccountForm {
    api_key: Entity<InputState>,
    saving_key: bool,
    signing_out: bool,
}

impl AccountForm {
    fn new(window: &mut Window, cx: &mut Context<SettingsPage>) -> Self {
        let api_key = cx.new(|cx| {
            InputState::new(window, cx).masked(true).placeholder(ft("ai.api_key_placeholder"))
        });
        Self { api_key, saving_key: false, signing_out: false }
    }

    fn clear_key(&self, window: &mut Window, cx: &mut Context<SettingsPage>) {
        self.api_key.update(cx, |s, cx| s.set_value("", window, cx));
    }
}

pub struct SettingsPage {
    state: Arc<AppState>,
    hub: Entity<Hub>,
    runtime: Option<AiRuntime>,
    checking: bool,
    since: Instant,
    providers: Vec<AiProvider>,
    classifier_providers: Vec<AiClassifierProvider>,
    models: Vec<AiModel>,
    /// Whose models `models` are, so a slow answer for the previous provider is dropped.
    models_for: String,
    /// The sign-in under way, and for which provider.
    login: Option<(String, Entity<LoginPanel>)>,
    translation_account: AccountForm,
    word_matching_account: AccountForm,
    shared_url: Entity<InputState>,
    shared_token: Entity<InputState>,
    clearing: bool,
    /// The dropdown that is open.
    open_select: Option<&'static str>,
    _subs: Vec<gpui::Subscription>,
}

impl SettingsPage {
    pub fn new(state: Arc<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let hub = hub(cx);
        // Read again on every open (`loadAiConfig(true)`).
        let config = AiConfig::load(&state.db);
        let (url, token) = (config.shared_url.clone(), config.shared_token.clone());
        hub.update(cx, |h, cx| {
            h.config = config;
            cx.notify();
        });
        let translation_account = AccountForm::new(window, cx);
        let word_matching_account = AccountForm::new(window, cx);
        let shared_url = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(ft("ai.shared_url_placeholder"))
                .default_value(url)
        });
        let shared_token = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(ft("ai.shared_token_placeholder"))
                .default_value(token)
        });
        let mut subs = vec![cx.observe(&hub, |_, _, cx| cx.notify())];
        for (account, role) in [
            (&translation_account, AccountRole::Translation),
            (&word_matching_account, AccountRole::WordMatching),
        ] {
            subs.push(cx.subscribe_in(
                &account.api_key,
                window,
                move |this: &mut Self, _, ev: &InputEvent, window, cx| match ev {
                    InputEvent::Change => cx.notify(),
                    InputEvent::PressEnter { .. } => this.save_api_key(role, window, cx),
                    _ => {}
                },
            ));
        }
        for field in [&shared_url, &shared_token] {
            subs.push(cx.subscribe(field, |this: &mut Self, _, ev: &InputEvent, cx| match ev {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => this.save_shared(cx),
                _ => {}
            }));
        }
        let mut this = SettingsPage {
            state,
            hub,
            runtime: None,
            checking: false,
            since: Instant::now(),
            providers: Vec::new(),
            classifier_providers: Vec::new(),
            models: Vec::new(),
            models_for: String::new(),
            login: None,
            translation_account,
            word_matching_account,
            shared_url,
            shared_token,
            clearing: false,
            open_select: None,
            _subs: subs,
        };
        this.check_runtime(cx);
        this
    }

    fn config(&self, cx: &App) -> AiConfig {
        self.hub.read(cx).config.clone()
    }

    fn provider_for(&self, role: AccountRole, cfg: &AiConfig) -> Option<&AiProvider> {
        match role {
            AccountRole::Translation => self.providers.iter().find(|p| p.id == cfg.provider),
            AccountRole::WordMatching => self.classifier_provider(cfg).map(|c| &c.provider),
        }
    }

    fn classifier_provider(&self, cfg: &AiConfig) -> Option<&AiClassifierProvider> {
        let matcher = cfg.word_matcher.as_ref()?;
        self.classifier_providers.iter().find(|c| c.provider.id == matcher.provider)
    }

    fn account(&self, role: AccountRole) -> &AccountForm {
        match role {
            AccountRole::Translation => &self.translation_account,
            AccountRole::WordMatching => &self.word_matching_account,
        }
    }

    fn account_mut(&mut self, role: AccountRole) -> &mut AccountForm {
        match role {
            AccountRole::Translation => &mut self.translation_account,
            AccountRole::WordMatching => &mut self.word_matching_account,
        }
    }

    fn check_runtime(&mut self, cx: &mut Context<Self>) {
        self.checking = true;
        self.since = Instant::now();
        cx.notify();
        let job = limusic_core::rt::spawn(limusic_core::ai::runtime());
        cx.spawn(async move |this, cx| {
            let rt = job.await.unwrap_or_else(|e| AiRuntime {
                available: false,
                version: None,
                pi_ai: None,
                error: Some(e.to_string()),
            });
            let _ = this.update(cx, |this, cx| {
                this.checking = false;
                let ok = rt.available;
                this.runtime = Some(rt);
                if ok {
                    this.load_providers(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn load_providers(&mut self, cx: &mut Context<Self>) {
        let job = limusic_core::rt::spawn(async {
            (limusic_core::ai::providers().await, limusic_core::ai::classifier_providers().await)
        });
        cx.spawn(async move |this, cx| {
            let (chat, classifier) =
                job.await.unwrap_or_else(|e| (Err(e.to_string()), Ok(Vec::new())));
            let _ = this.update(cx, |this, cx| {
                this.providers.clear();
                this.classifier_providers.clear();
                match (chat, classifier) {
                    (Err(e), _) => toast::error(cx, e),
                    (Ok(chat), classifier) => {
                        this.providers = chat;
                        match classifier {
                            Ok(classifier) => this.classifier_providers = classifier,
                            Err(e) => toast::error(cx, e),
                        }
                        let provider = this.config(cx).provider;
                        this.load_models(provider, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn load_models(&mut self, provider: String, cx: &mut Context<Self>) {
        self.models_for = provider.clone();
        self.models.clear();
        cx.notify();
        if !self.providers.iter().any(|p| p.id == provider) {
            return;
        }
        let p = provider.clone();
        let job = limusic_core::rt::spawn(async move { limusic_core::ai::models(&p).await });
        cx.spawn(async move |this, cx| {
            let got = job.await.unwrap_or_else(|e| Err(e.to_string()));
            let _ = this.update(cx, |this, cx| {
                if this.models_for != provider {
                    return;
                }
                match got {
                    Ok(list) => this.models = list,
                    Err(e) => toast::error(cx, e),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn set_provider(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if id == self.config(cx).provider {
            return;
        }
        self.translation_account.clear_key(window, cx);
        save(
            |c| {
                c.provider = id.clone();
                c.model.clear();
            },
            cx,
        );
        self.drop_unused_login(cx);
        self.load_models(id, cx);
    }

    fn set_word_matcher(&mut self, choice: String, window: &mut Window, cx: &mut Context<Self>) {
        let provider = (choice != NO_WORD_MATCHER).then_some(choice);
        if provider == self.config(cx).word_matcher.map(|m| m.provider) {
            return;
        }
        self.word_matching_account.clear_key(window, cx);
        save(
            |c| c.word_matcher = provider.map(|provider| WordMatcher { provider, model: None }),
            cx,
        );
        self.drop_unused_login(cx);
    }

    fn drop_unused_login(&mut self, cx: &App) {
        let cfg = self.config(cx);
        let matcher = cfg.word_matcher.map(|m| m.provider);
        self.login.take_if(|(id, _)| *id != cfg.provider && Some(&*id) != matcher.as_ref());
    }

    fn sign_in(&mut self, role: AccountRole, window: &mut Window, cx: &mut Context<Self>) {
        let cfg = self.config(cx);
        let Some(p) = self.provider_for(role, &cfg).cloned() else { return };
        let id = p.id.clone();
        let panel = cx.new(|cx| LoginPanel::new(p, window, cx));
        self._subs.push(cx.subscribe(&panel, |this, _, ev: &Finished, cx| {
            this.login = None;
            if ev.0 {
                this.load_providers(cx);
            }
            cx.notify();
        }));
        self.login = Some((id, panel));
        cx.notify();
    }

    fn save_api_key(&mut self, role: AccountRole, window: &mut Window, cx: &mut Context<Self>) {
        let cfg = self.config(cx);
        let Some(p) = self.provider_for(role, &cfg).cloned() else { return };
        let key = self.account(role).api_key.read(cx).value().trim().to_owned();
        if key.is_empty() || self.account(role).saving_key {
            return;
        }
        self.account_mut(role).saving_key = true;
        cx.notify();
        let pid = p.id.clone();
        let job =
            limusic_core::rt::spawn(async move { limusic_core::ai::set_api_key(&pid, &key).await });
        let provider = p.name;
        cx.spawn_in(window, async move |this, cx| {
            let done = job.await.unwrap_or_else(|e| Err(e.to_string()));
            let _ = this.update_in(cx, |this, window, cx| {
                this.account_mut(role).saving_key = false;
                match done {
                    Ok(()) => {
                        this.account(role).clear_key(window, cx);
                        toast::success(cx, ftf("ai.api_key_saved", &[("provider", &provider)]));
                        this.load_providers(cx);
                    }
                    Err(e) => toast::error(cx, e),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn sign_out(&mut self, role: AccountRole, cx: &mut Context<Self>) {
        let cfg = self.config(cx);
        let Some(p) = self.provider_for(role, &cfg).cloned() else { return };
        self.account_mut(role).signing_out = true;
        cx.notify();
        let pid = p.id.clone();
        let job = limusic_core::rt::spawn(async move { limusic_core::ai::logout(&pid).await });
        cx.spawn(async move |this, cx| {
            let done = job.await.unwrap_or_else(|e| Err(e.to_string()));
            let _ = this.update(cx, |this, cx| {
                this.account_mut(role).signing_out = false;
                match done {
                    Ok(()) => {
                        toast::success(cx, ftf("ai.signed_out", &[("provider", &p.name)]));
                        this.load_providers(cx);
                    }
                    Err(e) => toast::error(cx, e),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_shared(&mut self, cx: &mut Context<Self>) {
        let url = self.shared_url.read(cx).value().trim().to_owned();
        let token = self.shared_token.read(cx).value().trim().to_owned();
        let cfg = self.config(cx);
        if url == cfg.shared_url && token == cfg.shared_token {
            return;
        }
        let saved = save(
            |c| {
                c.shared_url = url;
                c.shared_token = token;
            },
            cx,
        );
        if saved {
            toast::success(cx, ft("ai.shared_saved"));
        }
    }

    fn clear_cache(&mut self, cx: &mut Context<Self>) {
        self.clearing = true;
        cx.notify();
        let st = self.state.clone();
        let job = limusic_core::rt::spawn_blocking(move || limusic_core::ai::clear_cache(&st));
        cx.spawn(async move |this, cx| {
            let done = job.await.unwrap_or_else(|e| Err(e.to_string()));
            let _ = this.update(cx, |this, cx| {
                this.clearing = false;
                match done {
                    Ok(n) => toast::success(cx, ftf("ai.cleared", &[("count", &n.to_string())])),
                    Err(e) => toast::error(cx, e),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// A dropdown of this page; one is open at a time.
    fn select(
        &self,
        id: &'static str,
        choices: Vec<Choice>,
        current: &str,
        pick: impl Fn(&mut Self, String, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (open_view, pick_view) = (cx.entity().downgrade(), cx.entity().downgrade());
        form::select(
            id,
            choices,
            current,
            self.open_select == Some(id),
            move |open, cx| {
                let _ = open_view.update(cx, |this, cx| {
                    this.open_select = open.then_some(id);
                    cx.notify();
                });
            },
            move |value, window, cx| {
                let _ = pick_view.update(cx, |this, cx| pick(this, value, window, cx));
            },
            window,
            cx,
        )
    }

    fn switch(&self, id: &'static str, on: bool, set: fn(&mut AiConfig, bool)) -> impl IntoElement {
        Switch::new(id).checked(on).on_change(move |v, _, cx| {
            let v = *v;
            save(|c| set(c, v), cx);
        })
    }

    fn account_text(p: &AiProvider) -> String {
        if !p.configured {
            let out = ftf("ai.account_signed_out", &[("provider", &p.name)]);
            return match &p.oauth_label {
                Some(l) => format!("{out} · {}", ftf("ai.sign_in_with", &[("label", l)])),
                None => out,
            };
        }
        let who = ftf("ai.account_signed_in", &[("provider", &p.name)]);
        match &p.source {
            Some(s) => format!("{who} · {}", ftf("ai.account_source", &[("source", s)])),
            None => who,
        }
    }

    fn runtime_text(&self) -> String {
        match &self.runtime {
            None => ft("ai.runtime_checking"),
            Some(r) if !r.available => ft("ai.runtime_unavailable"),
            Some(r) => ftf(
                "ai.runtime_ok",
                &[
                    ("version", r.version.as_deref().unwrap_or("?")),
                    ("piAi", r.pi_ai.as_deref().unwrap_or("?")),
                ],
            ),
        }
    }

    /// The language's own name, and its English one where they differ.
    fn lang_name(id: &str) -> String {
        match crate::i18n::locales().into_iter().find(|(l, ..)| *l == id) {
            Some((_, native, english)) if native == english => native.to_owned(),
            Some((_, native, english)) => format!("{native} · {english}"),
            None => id.to_owned(),
        }
    }

    fn translation_group(
        &self,
        cfg: &AiConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let mut rows = vec![Row::new(ft("ai.enable"))
            .desc(ft("ai.enable_hint"))
            .tall()
            .control(self.switch("ai-enabled", cfg.enabled, |c, v| c.enabled = v))];
        if cfg.enabled {
            let app_id = crate::i18n::current(self.state.db.get_setting("locale").as_deref());
            let app = crate::i18n::locales()
                .into_iter()
                .find(|(l, ..)| *l == app_id)
                .map_or_else(|| app_id.to_owned(), |(_, native, _)| native.to_owned());
            let mut targets =
                vec![Choice::new(FOLLOW_APP, ftf("ai.target_app", &[("language", &app)]))];
            let saved = (!cfg.target_lang.is_empty()
                && !TARGETS.contains(&cfg.target_lang.as_str()))
            .then(|| cfg.target_lang.clone());
            for id in TARGETS.iter().map(|s| s.to_string()).chain(saved) {
                targets.push(Choice::new(id.clone(), Self::lang_name(&id)));
            }
            let value = if cfg.target_lang.is_empty() { FOLLOW_APP } else { &cfg.target_lang };
            let target = self.select(
                "ai-target",
                targets,
                value,
                |_, v, _, cx| {
                    save(|c| c.target_lang = if v == FOLLOW_APP { String::new() } else { v }, cx);
                },
                window,
                cx,
            );
            rows.push(
                Row::new(ft("ai.auto")).desc(ft("ai.auto_hint")).tall().control(self.switch(
                    "ai-auto",
                    cfg.auto,
                    |c, v| c.auto = v,
                )),
            );
            rows.push(Row::new(ft("ai.target")).desc(ft("ai.target_hint")).control(target));
            rows.push(Row::new(ft("ai.prefer")).desc(ft("ai.prefer_hint")).tall().control(
                self.switch("ai-prefer", cfg.prefer_over_provider, |c, v| {
                    c.prefer_over_provider = v
                }),
            ));
        }
        form::group(ft("ai.sections.translation"), rows, cx)
    }

    fn sync_group(&self, cfg: &AiConfig, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let mut rows = vec![Row::new(ft("ai.sync")).desc(ft("ai.sync_hint")).tall().control(
            self.switch("ai-sync", cfg.sync_translations, |c, v| c.sync_translations = v),
        )];
        if cfg.sync_translations {
            let mut choices = vec![Choice::new(NO_WORD_MATCHER, ft("ai.word_matcher_none"))];
            choices.extend(self.classifier_providers.iter().map(|c| provider_choice(&c.provider)));
            let current = cfg.word_matcher.as_ref().map_or(NO_WORD_MATCHER, |m| &m.provider);
            let provider = self.select(
                "ai-word-matcher",
                choices,
                current,
                |this, v, window, cx| this.set_word_matcher(v, window, cx),
                window,
                cx,
            );
            rows.push(
                Row::new(ft("ai.word_matcher"))
                    .desc(ft("ai.word_matcher_hint"))
                    .tall()
                    .control(provider),
            );
            if let Some(classifier) = self.classifier_provider(cfg) {
                if classifier.provider.id != cfg.provider {
                    rows.push(self.account_row(
                        AccountRole::WordMatching,
                        &classifier.provider,
                        cx,
                    ));
                }
                let row = Row::new(ft("ai.word_matcher_model"));
                if classifier.models.is_empty() {
                    rows.push(row.desc(ft("ai.word_matcher_no_models")));
                } else {
                    let saved = cfg.word_matcher.as_ref().and_then(|m| m.model.as_deref());
                    let listed =
                        classifier.models.iter().map(|m| model_choice(&m.id, &m.name)).collect();
                    let model = self.select(
                        "ai-word-matcher-model",
                        model_choices(&classifier.provider, listed, saved),
                        saved.unwrap_or(DEFAULT_MODEL),
                        |_, v, _, cx| {
                            let model = (v != DEFAULT_MODEL).then_some(v);
                            save(
                                |c| {
                                    if let Some(matcher) = &mut c.word_matcher {
                                        matcher.model = model;
                                    }
                                },
                                cx,
                            );
                        },
                        window,
                        cx,
                    );
                    rows.push(row.control(model));
                }
            }
        }
        form::group(ft("ai.sections.sync"), rows, cx)
    }

    fn account_row(&self, role: AccountRole, p: &AiProvider, cx: &mut Context<Self>) -> Row {
        let theme = cx.theme().clone();
        let account = self.account(role);
        let control = if p.configured {
            Some(
                form::outline(
                    ("ai-sign-out", role as usize),
                    ft("ai.sign_out"),
                    account.signing_out,
                )
                .on_click(cx.listener(move |this, _, _, cx| this.sign_out(role, cx)))
                .into_any_element(),
            )
        } else if p.oauth && self.login.as_ref().is_none_or(|(id, _)| *id != p.id) {
            Some(
                form::primary(("ai-sign-in", role as usize), ft("ai.sign_in"), false)
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.sign_in(role, window, cx)),
                    )
                    .into_any_element(),
            )
        } else {
            None
        };
        let login = self.login.as_ref().filter(|(id, _)| *id == p.id).map(|(_, l)| l.clone());
        let key_form = (p.api_key && !p.configured).then(|| {
            let ready = !account.api_key.read(cx).value().trim().is_empty();
            div()
                .child(
                    div()
                        .mb_1p5()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .child(ft(if p.oauth { "ai.api_key_or" } else { "ai.api_key" })),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(&account.api_key)
                                    .rounded(theme::radius_4xl())
                                    .min_h(px(32.))
                                    .text_xs()
                                    .font_family(theme.mono_font_family.clone()),
                            ),
                        )
                        .child(
                            form::primary(
                                ("ai-key-save", role as usize),
                                ft("common.save"),
                                account.saving_key || !ready,
                            )
                            .on_click(cx.listener(
                                move |this, _, window, cx| this.save_api_key(role, window, cx),
                            )),
                        ),
                )
                .child(
                    div()
                        .mt_1p5()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(ft("ai.api_key_hint")),
                )
        });
        let below = (login.is_some() || key_form.is_some()).then(|| {
            div().flex().flex_col().gap_3().children(login).children(key_form).into_any_element()
        });
        let row = Row::new(ft("ai.account")).desc(Self::account_text(p)).tall().below_opt(below);
        match control {
            Some(control) => row.control(control),
            None => row,
        }
    }

    fn provider_group(
        &self,
        cfg: &AiConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let choices = self.providers.iter().map(provider_choice).collect();
        let current = self.provider_for(AccountRole::Translation, cfg);
        let provider = self.select(
            "ai-provider",
            choices,
            &cfg.provider,
            |this, v, window, cx| this.set_provider(v, window, cx),
            window,
            cx,
        );
        let mut rows = vec![Row::new(ft("ai.provider"))
            .desc(ft(if self.providers.is_empty() {
                "ai.provider_none"
            } else {
                "ai.provider_hint"
            }))
            .tall()
            .control(provider)];
        if let Some(p) = current {
            rows.push(self.account_row(AccountRole::Translation, p, cx));

            let saved = (!cfg.model.is_empty()).then_some(cfg.model.as_str());
            let listed = self.models.iter().map(|m| Choice {
                note: m.reasoning.then(|| ft("ai.model_reasoning")),
                ..model_choice(&m.id, &m.name)
            });
            let models = model_choices(p, listed.collect(), saved);
            let value = saved.unwrap_or(DEFAULT_MODEL);
            let model = self.select(
                "ai-model",
                models,
                value,
                |_, v, _, cx| {
                    save(|c| c.model = if v == DEFAULT_MODEL { String::new() } else { v }, cx);
                },
                window,
                cx,
            );
            rows.push(Row::new(ft("ai.model")).desc(ft("ai.model_hint")).control(model));

            // Reasoning: the levels the model names, else the usual five for one that reasons.
            let active_id = if cfg.model.is_empty() {
                p.default_model.clone().unwrap_or_default()
            } else {
                cfg.model.clone()
            };
            let active = self.models.iter().find(|m| m.id == active_id);
            let mut levels: Vec<String> = match active {
                Some(m) if !m.thinking_levels.is_empty() => m.thinking_levels.clone(),
                Some(m) if m.reasoning => LEVELS[..5].iter().map(|s| s.to_string()).collect(),
                _ => Vec::new(),
            };
            if levels.len() > 1 || !cfg.reasoning_effort.is_empty() {
                if !cfg.reasoning_effort.is_empty() && !levels.contains(&cfg.reasoning_effort) {
                    levels.push(cfg.reasoning_effort.clone());
                }
                let mut choices = vec![Choice::new(AUTO_REASONING, ft("ai.reasoning_auto"))];
                for l in levels {
                    let label = if LEVELS.contains(&l.as_str()) {
                        ft(&format!("ai.reasoning_{l}"))
                    } else {
                        l.clone()
                    };
                    choices.push(Choice::new(l, label));
                }
                let value = if cfg.reasoning_effort.is_empty() {
                    AUTO_REASONING
                } else {
                    &cfg.reasoning_effort
                };
                let effort = self.select(
                    "ai-reasoning",
                    choices,
                    value,
                    |_, v, _, cx| {
                        save(
                            |c| {
                                c.reasoning_effort =
                                    if v == AUTO_REASONING { String::new() } else { v }
                            },
                            cx,
                        );
                    },
                    window,
                    cx,
                );
                rows.push(
                    Row::new(ft("ai.reasoning_effort"))
                        .desc(ft("ai.reasoning_effort_hint"))
                        .tall()
                        .control(effort),
                );
            }
        }
        form::group(ft("ai.sections.provider"), rows, cx)
    }

    fn shared_group(&self, cfg: &AiConfig, cx: &mut Context<Self>) -> gpui::Div {
        let theme = cx.theme().clone();
        let mut rows = vec![Row::new(ft("ai.shared_read"))
            .desc(ft("ai.shared_read_hint"))
            .tall()
            .control(self.switch("ai-shared-read", cfg.shared_read, |c, v| c.shared_read = v))];
        if cfg.shared_read {
            rows.push(
                Row::new(ft("ai.accept_other")).desc(ft("ai.accept_other_hint")).tall().control(
                    self.switch("ai-accept-other", cfg.accept_other_models, |c, v| {
                        c.accept_other_models = v
                    }),
                ),
            );
        }
        rows.push(
            Row::new(ft("ai.shared_write")).desc(ft("ai.shared_write_hint")).tall().control(
                self.switch("ai-shared-write", cfg.shared_write, |c, v| c.shared_write = v),
            ),
        );
        let url = self.shared_url.read(cx).value().trim().to_owned();
        let token = self.shared_token.read(cx).value().trim().to_owned();
        let same = url == cfg.shared_url && token == cfg.shared_token;
        let field = |input: &Entity<InputState>| {
            Input::new(input)
                .rounded(theme::radius_4xl())
                .min_h(px(32.))
                .text_xs()
                .font_family(theme.mono_font_family.clone())
        };
        let shared_form = div().flex().flex_col().gap_2().child(field(&self.shared_url)).child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex_1().min_w_0().child(field(&self.shared_token)))
                .child(
                    form::outline("ai-shared-save", ft("common.save"), same)
                        .on_click(cx.listener(|this, _, _, cx| this.save_shared(cx))),
                ),
        );
        rows.push(
            Row::new(ft("ai.shared_server")).desc(ft("ai.shared_server_hint")).below(shared_form),
        );
        form::group(ft("ai.sections.shared"), rows, cx)
    }

    fn status_group(&self, cx: &mut Context<Self>) -> gpui::Div {
        let muted = cx.theme().muted_foreground;
        let runtime_control = if self.checking {
            div()
                .size_5()
                .child(motion::loader(self.since, 20., cx.theme().primary, motion::still(cx)))
                .into_any_element()
        } else {
            widgets::icon_button(
                "ai-runtime-check",
                "RefreshIcon",
                15.,
                ft("ai.runtime_retry"),
                muted,
                cx,
                cx.listener(|this, _, _, cx| this.check_runtime(cx)),
            )
            .into_any_element()
        };
        let clear = form::outline(
            "ai-clear",
            ft(if self.clearing { "common.loading" } else { "ai.clear_button" }),
            self.clearing,
        )
        .custom(widgets::danger(cx))
        .on_click(cx.listener(|this, _, _, cx| this.clear_cache(cx)));
        form::group(
            ft("ai.sections.status"),
            vec![
                Row::new(ft("ai.runtime")).desc(self.runtime_text()).control(runtime_control),
                Row::new(ft("ai.clear")).desc(ft("ai.clear_hint")).tall().control(clear),
            ],
            cx,
        )
    }

    /// The runtime is not running: why, and a way to look again.
    fn missing(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let rt = self.runtime.as_ref().filter(|r| !r.available)?;
        let theme = cx.theme();
        let (danger, muted) = (theme.danger, theme.muted_foreground);
        Some(
            div()
                .flex()
                .items_start()
                .gap(px(10.))
                .rounded(theme::radius_xl())
                .border_1()
                .border_color(danger.opacity(0.4))
                .bg(danger.opacity(0.08))
                .px_4()
                .py_3()
                .child(
                    widgets::icon("Alert02Icon").size_4().flex_none().mt(px(1.)).text_color(danger),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .text_xs()
                                .line_height(px(19.5))
                                .text_color(danger)
                                .child(ft("ai.runtime_missing")),
                        )
                        .children(rt.error.clone().map(|e| {
                            div()
                                .mt_1()
                                .font_family(theme.mono_font_family.clone())
                                .text_size(px(11.))
                                .text_color(muted)
                                .child(e)
                        })),
                )
                .child(
                    widgets::button("ai-runtime-retry")
                        .outline()
                        .small()
                        .flex_none()
                        .icon(Icon::new(Hi("RefreshIcon")))
                        .label(ft("ai.runtime_retry"))
                        .when(self.checking, |b| {
                            use gpui_component::Disableable as _;
                            b.disabled(true).cursor_default()
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.check_runtime(cx))),
                )
                .into_any_element(),
        )
    }
}

fn provider_choice(p: &AiProvider) -> Choice {
    let state = ft(if p.configured { "ai.provider_signed_in" } else { "ai.provider_not_set_up" });
    let note = if p.subscription {
        format!("{} · {state}", ft("ai.provider_subscription"))
    } else {
        state
    };
    Choice { note: Some(note), ..Choice::new(p.id.clone(), p.name.clone()) }
}

fn model_choice(id: &str, name: &str) -> Choice {
    let is_named = !name.is_empty() && name != id;
    Choice::new(id, if is_named { format!("{name} ({id})") } else { id.to_owned() })
}

fn model_choices(p: &AiProvider, listed: Vec<Choice>, saved: Option<&str>) -> Vec<Choice> {
    let default = match &p.default_model {
        Some(m) => ftf("ai.model_default", &[("model", m)]),
        None => ft("ai.model_default_plain"),
    };
    let unlisted = saved.filter(|saved| !listed.iter().any(|choice| choice.value == *saved));
    std::iter::once(Choice::new(DEFAULT_MODEL, default))
        .chain(unlisted.map(|id| Choice::new(id, id)))
        .chain(listed)
        .collect()
}

impl Render for SettingsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let cfg = self.config(cx);
        let mut page = form::page().children(self.missing(cx));
        page = page.child(self.translation_group(&cfg, window, cx));
        if cfg.enabled {
            page = page
                .child(self.provider_group(&cfg, window, cx))
                .child(self.sync_group(&cfg, window, cx))
                .child(self.shared_group(&cfg, cx));
        }
        page.child(self.status_group(cx))
    }
}
