//! Fork: the AI translation settings, one JSON blob in the `ai_config` settings row (contract §4).

use serde::{Deserialize, Serialize};

use crate::db::Db;

const SETTING: &str = "ai_config";

/// Default shared cache URL used when `LIMUSIC_TRANSLATION_CACHE_URL` is not set at build time.
const DEFAULT_SHARED_URL: &str = "https://lyricism.neulus.com";
/// Shared cache URL override baked in at build time (`LIMUSIC_TRANSLATION_CACHE_URL`); an empty
/// value disables the built-in default.
const BUILT_IN_SHARED_URL: Option<&str> = option_env!("LIMUSIC_TRANSLATION_CACHE_URL");

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AiConfig {
    pub enabled: bool,
    pub auto: bool,
    pub provider: String,
    /// Model id within `provider`; empty = the provider's `defaultModel` (sidecar `providers`).
    pub model: String,
    /// Reasoning effort (`""` = auto/fastest, else `off`/`minimal`/`low`/`medium`/`high`/`xhigh`/`max`).
    pub reasoning_effort: String,
    /// Empty = the app's UI language (settings row `locale`).
    pub target_lang: String,
    /// The AI translation replaces one the lyrics provider (Netease) sent.
    pub prefer_over_provider: bool,
    pub sync_translations: bool,
    pub word_matcher: Option<WordMatcher>,
    pub shared_read: bool,
    pub shared_write: bool,
    /// A cached translation by another model is good enough.
    pub accept_other_models: bool,
    /// Empty = the build's `LIMUSIC_TRANSLATION_CACHE_URL`, or no shared cache.
    pub shared_url: String,
    pub shared_token: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WordMatcher {
    pub provider: String,
    pub model: Option<String>,
}

impl Default for AiConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            auto: true,
            provider: "openai-codex".into(),
            model: String::new(),
            reasoning_effort: String::new(),
            target_lang: String::new(),
            prefer_over_provider: true,
            sync_translations: true,
            word_matcher: None,
            shared_read: true,
            shared_write: true,
            accept_other_models: true,
            shared_url: String::new(),
            shared_token: String::new(),
        }
    }
}

impl AiConfig {
    pub fn active_word_matcher(&self) -> Option<&WordMatcher> {
        self.word_matcher.as_ref().filter(|_| self.sync_translations)
    }

    /// The saved config; defaults for a fresh install or an unreadable row.
    pub fn load(db: &Db) -> Self {
        db.get_setting(SETTING)
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, db: &Db) -> Result<(), String> {
        let json = serde_json::to_string(self).map_err(|e| e.to_string())?;
        db.set_setting(SETTING, &json);
        Ok(())
    }

    /// The language translations are made into: `targetLang`, else the UI language, else English.
    pub fn resolve_lang(&self, db: &Db) -> String {
        resolve_lang(&self.target_lang, db.get_setting("locale").as_deref())
    }

    /// The shared cache's base URL (no trailing slash), if there is one to talk to.
    pub fn shared_base(&self) -> Option<String> {
        let url = self.shared_url.trim();
        let url = if url.is_empty() {
            BUILT_IN_SHARED_URL.unwrap_or(DEFAULT_SHARED_URL).trim()
        } else {
            url
        };
        (!url.is_empty()).then(|| url.trim_end_matches('/').to_owned())
    }

    /// `provider/model` when the model is named; `None` when it is the provider's default.
    pub fn named_model(&self) -> Option<String> {
        (!self.model.is_empty()).then(|| format!("{}/{}", self.provider, self.model))
    }

    /// Checks a config from the UI and tidies it: trimmed ids, a normalized `targetLang`, a
    /// `sharedUrl` without a trailing slash.
    pub fn validated(mut self) -> Result<Self, String> {
        self.provider = self.provider.trim().to_owned();
        self.model = self.model.trim().to_owned();
        if !is_key_part(&self.provider) {
            return Err(format!("invalid provider id: {:?}", self.provider));
        }
        if !self.model.is_empty() && !is_key_part(&self.model) {
            return Err(format!("invalid model id: {:?}", self.model));
        }
        self.reasoning_effort = self.reasoning_effort.trim().to_ascii_lowercase();
        if !matches!(
            self.reasoning_effort.as_str(),
            "" | "off" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
        ) {
            return Err(format!("invalid reasoningEffort: {:?}", self.reasoning_effort));
        }
        let lang = self.target_lang.trim();
        self.target_lang = if lang.is_empty() {
            String::new()
        } else {
            super::lang::normalize(lang).ok_or_else(|| format!("invalid language: {lang:?}"))?
        };
        let url = self.shared_url.trim().trim_end_matches('/');
        if !url.is_empty() {
            let parsed = reqwest::Url::parse(url).map_err(|e| format!("invalid sharedUrl: {e}"))?;
            if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
                return Err("invalid sharedUrl: needs http(s)://host".into());
            }
        }
        self.shared_url = url.to_owned();
        self.shared_token = self.shared_token.trim().to_owned();
        if self.shared_token.chars().any(|c| c.is_control()) {
            return Err("invalid sharedToken".into());
        }
        Ok(self)
    }
}

/// `target` normalized, else `locale` normalized, else `en`.
pub fn resolve_lang(target: &str, locale: Option<&str>) -> String {
    super::lang::normalize(target)
        .or_else(|| locale.and_then(super::lang::normalize))
        .unwrap_or_else(|| "en".into())
}

/// The shared cache's model/lang charset (contract §3): `[A-Za-z0-9._:/@+-]{1,128}`.
pub fn is_key_part(s: &str) -> bool {
    (1..=128).contains(&s.len())
        && s.chars().all(|c| c.is_ascii_alphanumeric() || "._:/@+-".contains(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_the_contract() {
        let c = AiConfig::default();
        assert!(!c.enabled && c.auto && c.prefer_over_provider);
        assert!(c.shared_read && c.shared_write && c.accept_other_models);
        assert_eq!(c.provider, "openai-codex");
        assert!(c.model.is_empty() && c.target_lang.is_empty() && c.shared_url.is_empty());
        if BUILT_IN_SHARED_URL.is_none() {
            assert_eq!(c.shared_base().as_deref(), Some(DEFAULT_SHARED_URL));
        }
        // A blob from an older build, missing fields, fills in the defaults.
        let partial: AiConfig = serde_json::from_str(r#"{"enabled":true}"#).unwrap();
        assert_eq!(partial, AiConfig { enabled: true, ..AiConfig::default() });
    }

    #[test]
    fn serde_round_trip_is_camel_case() {
        let c = AiConfig {
            enabled: true,
            model: "gpt-5.1-codex-mini".into(),
            target_lang: "ko".into(),
            shared_url: "https://cache.example".into(),
            ..AiConfig::default()
        };
        let json = serde_json::to_value(&c).unwrap();
        for key in [
            "enabled",
            "auto",
            "provider",
            "model",
            "reasoningEffort",
            "targetLang",
            "preferOverProvider",
            "wordMatcher",
            "syncTranslations",
            "sharedRead",
            "sharedWrite",
            "acceptOtherModels",
            "sharedUrl",
            "sharedToken",
        ] {
            assert!(json.get(key).is_some(), "missing {key}");
        }
        assert_eq!(serde_json::from_value::<AiConfig>(json).unwrap(), c);
    }

    #[test]
    fn validates_and_tidies() {
        let c = AiConfig {
            provider: " anthropic ".into(),
            model: "claude-haiku-4-5".into(),
            target_lang: "zh_hans".into(),
            shared_url: "https://cache.example/ ".into(),
            ..AiConfig::default()
        }
        .validated()
        .unwrap();
        assert_eq!(c.provider, "anthropic");
        assert_eq!(c.target_lang, "zh-Hans");
        assert_eq!(c.shared_url, "https://cache.example");
        assert_eq!(c.named_model().as_deref(), Some("anthropic/claude-haiku-4-5"));
        assert_eq!(c.shared_base().as_deref(), Some("https://cache.example"));

        let bad = |c: AiConfig| c.validated().is_err();
        assert!(bad(AiConfig { provider: "".into(), ..AiConfig::default() }));
        assert!(bad(AiConfig { model: "a b".into(), ..AiConfig::default() }));
        assert!(bad(AiConfig { target_lang: "not a lang".into(), ..AiConfig::default() }));
        assert!(bad(AiConfig { shared_url: "ftp://x".into(), ..AiConfig::default() }));
        assert!(bad(AiConfig { shared_token: "a\nb".into(), ..AiConfig::default() }));
        assert!(bad(AiConfig { reasoning_effort: "turbo".into(), ..AiConfig::default() }));
        assert_eq!(
            AiConfig { reasoning_effort: " HIGH ".into(), ..AiConfig::default() }
                .validated()
                .unwrap()
                .reasoning_effort,
            "high"
        );
    }

    #[test]
    fn language_follows_the_ui_when_unset() {
        assert_eq!(resolve_lang("", Some("ko")), "ko");
        assert_eq!(resolve_lang("", Some("zh_Hans")), "zh-Hans");
        assert_eq!(resolve_lang("", Some("pt-BR")), "pt-BR");
        assert_eq!(resolve_lang("ja", Some("ko")), "ja");
        assert_eq!(resolve_lang("", None), "en");
        assert_eq!(resolve_lang("", Some("")), "en");
    }
}
