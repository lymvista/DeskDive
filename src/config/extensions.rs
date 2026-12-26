use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PrivacySettings {
    pub excluded_apps: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SessionEventSettings {
    pub enabled: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CompanionSettings {
    pub enabled: bool,
    pub allow_prompts: bool,
    pub voice_gate: bool,
    pub allow_pointer_hint: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SurfaceSource {
    #[default]
    Native,
    External,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SurfaceSettings {
    pub source: SurfaceSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external: Option<ExternalSurfaceSettings>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalSurfaceSettings {
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub allow_control: bool,
    #[serde(default)]
    pub allow_text: bool,
}

impl std::fmt::Debug for ExternalSurfaceSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExternalSurfaceSettings")
            .field("args", &self.args.len())
            .field("allow_control", &self.allow_control)
            .field("allow_text", &self.allow_text)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FrameTapSettings {
    pub enabled: bool,
    pub max_fps: u8,
}

impl Default for FrameTapSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            max_fps: crate::surface::frame::DEFAULT_FPS,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct VoiceOutputSettings {
    pub enabled: bool,
    pub endpoint: Option<String>,
    pub model: Option<String>,
    pub voice: Option<String>,
    pub sample_rate: Option<u32>,
    #[serde(default, skip_serializing_if = "crate::control::is_false")]
    pub stream_sentences: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_name: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundConfirmMode {
    #[default]
    Destructive,
    Always,
}

impl BackgroundConfirmMode {
    pub fn is_default(&self) -> bool {
        *self == Self::Destructive
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BackgroundActionsConfig {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_apps: Vec<String>,
    #[serde(default, skip_serializing_if = "BackgroundConfirmMode::is_default")]
    pub confirm: BackgroundConfirmMode,
}

impl BackgroundActionsConfig {
    pub fn is_default(&self) -> bool {
        !self.enabled && self.allowed_apps.is_empty() && self.confirm.is_default()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisionImageFormat {
    #[default]
    Png,
    Jpeg,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroundingReplyFormat {
    #[default]
    Json,
    BarePair,
    AnswerTag,
    ToolCall,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroundingRefineMode {
    #[default]
    Off,
    Auto,
    Always,
}

#[cfg(test)]
mod tests {
    use crate::{
        config::{AppConfig, ConfigOriginTrust, SurfaceSource, load_default},
        control::ReviewPolicy,
    };
    use std::fs;

    const SECTIONS: [&str; 8] = [
        "logging",
        "privacy",
        "policy",
        "session_events",
        "companion",
        "surface",
        "frame_tap",
        "voice_output",
    ];

    #[test]
    fn account_default_requires_a_valid_source_when_present() {
        let home = tempfile::tempdir().unwrap();
        let load = || load_default(Some(home.path()), home.path());
        assert_eq!(
            load().unwrap(),
            (AppConfig::default(), ConfigOriginTrust::AccountDefault)
        );

        let dir = home.path().join(".config/deskdive");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("deskdive.toml");
        fs::write(&path, "[control]\nreview_policy = 'reduced'").unwrap();
        let (app, trust) = load().unwrap();
        assert_eq!(trust, ConfigOriginTrust::AccountDefault);
        assert_eq!(app.control.review_policy, ReviewPolicy::Reduced);
        fs::write(&path, "version = 2").unwrap();
        assert!(load().is_err());
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(load().is_err());
    }

    #[cfg(unix)]
    #[test]
    fn account_default_rejects_links_including_dangling_links() {
        use std::os::unix::fs::symlink;
        let home = tempfile::tempdir().unwrap();
        let load = || load_default(Some(home.path()), home.path());
        let dir = home.path().join(".config/deskdive");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("deskdive.toml");
        let target = home.path().join("other.toml");
        symlink(&target, &path).unwrap();
        assert!(load().is_err());
        fs::write(&target, "version = 1").unwrap();
        assert!(load().is_err());
        fs::remove_file(&path).unwrap();
        fs::remove_dir(&dir).unwrap();
        symlink(home.path(), &dir).unwrap();
        assert!(load().is_err());
    }

    #[test]
    fn optional_sections_preserve_legacy_defaults_and_v1_detection() {
        let app = AppConfig::from_toml_str("version = 1").unwrap();
        let saved = toml::to_string(&app).unwrap();
        assert_eq!(app.control.max_hold_ms, 250);
        assert_eq!(app.surface.source, SurfaceSource::Native);
        assert_eq!(app.frame_tap.max_fps, 15);
        assert!(!app.frame_tap.enabled && !app.session_events.enabled && !app.voice_output.enabled);
        assert!(!app.companion.enabled && !app.companion.voice_gate);
        assert!(!app.policy.require_verified_non_protected_entry);
        assert!(app.privacy.excluded_apps.is_empty());
        assert!(!saved.contains("max_hold_ms") && !saved.contains("hud_monitor"));
        for section in SECTIONS {
            assert!(!saved.contains(&format!("[{section}]")));
            assert_eq!(
                AppConfig::from_toml_str(&format!("[{section}]")).unwrap(),
                app
            );
            assert!(AppConfig::from_toml_str(&format!("[{section}]\ntypo = true")).is_err());
        }
    }

    #[test]
    fn extension_settings_round_trip_and_reject_invalid_limits() {
        let app = AppConfig::from_toml_str(
            r#"
            [privacy]
            excluded_apps = ["private"]
            [policy]
            require_verified_non_protected_entry = true
            [policy.external]
            program = "evaluator"
            [logging]
            level = "control=debug"
            format = "jsonl"
            file = "ops.log"
            max_file_bytes = 4096
            [session_events]
            enabled = true
            [companion]
            voice_gate = true
            [surface]
            source = "external"
            [surface.external]
            program = "adapter"
            args = ["--stdio"]
            [frame_tap]
            max_fps = 30
            [voice_output]
            enabled = true
            endpoint = "http://localhost/v1/audio/speech"
            [ui]
            hud_monitor = "secondary"
            [control]
            max_hold_ms = 1000
        "#,
        )
        .unwrap();
        assert!(!app.surface.external.as_ref().unwrap().allow_control);
        assert_eq!(
            AppConfig::from_toml_str(&toml::to_string(&app).unwrap()).unwrap(),
            app
        );
        for invalid in [
            "[control]\nmax_hold_ms=0",
            "[control]\nmax_hold_ms=1001",
            "[frame_tap]\nmax_fps=0",
            "[frame_tap]\nmax_fps=31",
            "[surface]\nsource='external'",
            "[surface]\nsource='unknown'",
            "[surface.external]\nprogram='x'\ntypo=true",
            "[policy.external]\nprogram='x'\ntypo=true",
        ] {
            assert!(AppConfig::from_toml_str(invalid).is_err(), "{invalid}");
        }
    }
}
