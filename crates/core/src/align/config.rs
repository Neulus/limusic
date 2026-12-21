//! Fork: the lyrics aligner settings, one JSON blob in the `align_config` settings row.

use serde::{Deserialize, Serialize};

use crate::db::Db;

const SETTING: &str = "align_config";

/// The model a fresh config uses: <https://huggingface.co/neulus/affogato>.
const DEFAULT_MODEL: &str = "neulus/affogato";

/// Which lyrics get word timing from the aligner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Off,
    /// Only lyrics with no timing at all.
    Unsynced,
    /// Also line-synced lyrics.
    Line,
    /// Also lyrics that already have word timing (re-times them).
    All,
}

/// How much timing a lyric already has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Unsynced,
    Line,
    Word,
}

impl Mode {
    pub fn covers(self, kind: Kind) -> bool {
        match self {
            Mode::Off => false,
            Mode::Unsynced => kind == Kind::Unsynced,
            Mode::Line => kind != Kind::Word,
            Mode::All => true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AlignConfig {
    pub mode: Mode,
    /// Compare every provider's lyrics with the audio and use the one that fits best.
    pub pick_source: bool,
    /// A model directory, or a Hugging Face `owner/name[@revision]`. Empty: not set up.
    pub model: String,
    /// `auto` (fp16 on a graphics card, int8 on the processor), `fp32`, `fp16`, `int8`, `q4`.
    pub quant: String,
    /// `auto`, `cpu` or `gpu` (karaoke's `DevicePref` keys).
    pub device: String,
    /// Align once, then again with each line nudged toward where most of it landed: fewer words
    /// thrown far off, at about three times the (small) alignment cost.
    pub line_zones: bool,
}

impl Default for AlignConfig {
    fn default() -> Self {
        Self {
            mode: Mode::Off,
            pick_source: false,
            model: DEFAULT_MODEL.into(),
            quant: "auto".into(),
            device: "cpu".into(),
            line_zones: true,
        }
    }
}

impl AlignConfig {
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

    /// The aligner does anything at all.
    pub fn active(&self) -> bool {
        (self.mode != Mode::Off || self.pick_source) && !self.model.is_empty()
    }

    /// The alignment cache key: the model, and whether line zones shaped the timing, so turning
    /// them on or off re-times songs instead of showing the other decoder's result.
    pub fn align_key(&self) -> String {
        if self.line_zones {
            format!("{}#line-zones", self.model)
        } else {
            self.model.clone()
        }
    }

    pub fn zones(&self) -> Option<lyric_align::LineZones> {
        self.line_zones.then(lyric_align::LineZones::default)
    }

    pub fn device_pref(&self) -> karaoke::device::DevicePref {
        karaoke::device::DevicePref::from_key(&self.device)
            .unwrap_or(karaoke::device::DevicePref::Cpu)
    }

    pub fn validated(mut self) -> Result<Self, String> {
        self.model = self.model.trim().to_owned();
        if !self.model.is_empty() {
            lyric_align::ModelSource::parse(&self.model).map_err(|e| e.to_string())?;
        }
        self.quant = self.quant.trim().to_ascii_lowercase();
        if self.quant != "auto" && lyric_align::Quant::from_key(&self.quant).is_none() {
            return Err(format!("invalid quant: {:?}", self.quant));
        }
        let pref = karaoke::device::DevicePref::from_key(self.device.trim())
            .ok_or_else(|| format!("invalid device: {:?}", self.device))?;
        if !pref.supported() {
            return Err(format!("device {:?} is not available on this platform", self.device));
        }
        self.device = pref.key().to_owned();
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_cover_more_and_more_lyrics() {
        assert!(!Mode::Off.covers(Kind::Unsynced));
        assert!(Mode::Unsynced.covers(Kind::Unsynced) && !Mode::Unsynced.covers(Kind::Line));
        assert!(Mode::Line.covers(Kind::Line) && !Mode::Line.covers(Kind::Word));
        assert!(Mode::All.covers(Kind::Word));
    }

    #[test]
    fn validation_tidies_and_refuses() {
        let c = AlignConfig {
            model: "  owner/name ".into(),
            quant: "INT8".into(),
            ..Default::default()
        };
        let c = c.validated().unwrap();
        assert_eq!((c.model.as_str(), c.quant.as_str()), ("owner/name", "int8"));
        assert!(AlignConfig { model: "not a repo".into(), ..Default::default() }
            .validated()
            .is_err());
        assert!(AlignConfig { quant: "fp8".into(), ..Default::default() }.validated().is_err());
        assert!(AlignConfig { device: "tpu".into(), ..Default::default() }.validated().is_err());
    }

    #[test]
    fn json_round_trips_in_camel_case() {
        let json = r#"{"mode":"line","pickSource":true,"model":"o/n","quant":"q4","device":"cpu","lineZones":false}"#;
        let c: AlignConfig = serde_json::from_str(json).unwrap();
        assert_eq!(c.mode, Mode::Line);
        assert!(c.pick_source && !c.line_zones);
        assert_eq!(serde_json::to_string(&c).unwrap(), json);
    }

    #[test]
    fn line_zones_default_on_for_saved_configs_and_key_the_cache() {
        let c: AlignConfig = serde_json::from_str(r#"{"mode":"all","model":"o/n"}"#).unwrap();
        assert!(c.line_zones);
        assert_eq!(c.align_key(), "o/n#line-zones");
        assert_eq!(AlignConfig { line_zones: false, ..c }.align_key(), "o/n");
    }
}
