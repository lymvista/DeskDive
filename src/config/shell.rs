//! Invocation-only agent settings. No credentials or environment overlays.
use crate::connect::descriptor::{
    AttachmentTiming, Continuation, McpDelivery, ShellDescriptor, ShellKind, ShellTransport,
    shell_descriptor,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

super::local_id!(ProfileId);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptTarget {
    #[default]
    LocalBrain,
    AgentShell,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ShellSettings {
    pub selected: Option<String>,
    pub timeout_secs: u64,
}

impl Default for ShellSettings {
    fn default() -> Self {
        Self {
            selected: None,
            timeout_secs: 120,
        }
    }
}

impl std::fmt::Debug for ShellSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShellSettings")
            .field("timeout_secs", &self.timeout_secs)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Desktop {
    Required,
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum TextInput {
    Stdin,
    Argument,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShellProfile {
    pub(crate) kind: ShellKind,
    desktop: Desktop,
    pub(crate) transport: Option<ShellTransport>,
    pub(crate) executable: Option<PathBuf>,
    pub(crate) argv: Option<Vec<String>>,
    pub(crate) input: Option<TextInput>,
}

impl std::fmt::Debug for ShellProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShellProfile")
            .field("kind", &self.kind)
            .field("desktop", &self.desktop)
            .finish_non_exhaustive()
    }
}

impl ShellProfile {
    pub fn desktop_required(&self) -> bool {
        self.desktop == Desktop::Required
    }

    pub(crate) fn descriptor(&self) -> Result<ShellDescriptor, &'static str> {
        let mut descriptor = *shell_descriptor(self.kind).ok_or("Unknown agent")?;
        if self.kind != ShellKind::Custom {
            if self.transport.is_some()
                || self.executable.is_some()
                || self.argv.is_some()
                || self.input.is_some()
            {
                return Err("Built-in agents use fixed launch settings");
            }
            if self.desktop_required() && descriptor.mcp == McpDelivery::None {
                return Err("This agent requires desktop = 'off'");
            }
            return Ok(descriptor);
        }
        let Some(program) = self.executable.as_deref().filter(|p| p.is_absolute()) else {
            return Err("A custom agent requires an absolute executable");
        };
        let invalid = |arg: &str| arg.contains(['\0', '\r', '\n']) || super::looks_secret(arg);
        let argv = self.argv.as_deref().unwrap_or_default();
        let name = program
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if matches!(
            name.as_str(),
            "sh" | "bash" | "dash" | "zsh" | "ksh" | "fish" | "cmd" | "powershell" | "pwsh" | "npx"
        ) {
            return Err("Choose an installed agent executable");
        }
        if program.to_str().is_none_or(invalid)
            || program.extension().is_some_and(|ext| {
                ext.eq_ignore_ascii_case("bat") || ext.eq_ignore_ascii_case("cmd")
            })
            || argv.iter().any(|arg| {
                invalid(arg)
                    || matches!(
                        arg.split('=').next(),
                        Some(
                            "--api-key"
                                | "--password"
                                | "--token"
                                | "--auth-token"
                                | "--secret"
                                | "--access-token"
                        )
                    )
            })
        {
            return Err("Invalid agent executable or arguments");
        }
        let argument = match self.transport {
            Some(ShellTransport::Text) if !self.desktop_required() => {
                descriptor.transport = ShellTransport::Text;
                descriptor.mcp = McpDelivery::None;
                descriptor.attachment_timing = AttachmentTiming::None;
                descriptor.continuation = Continuation::OneShot;
                self.input == Some(TextInput::Argument)
            }
            Some(ShellTransport::AcpStdio) if self.input.is_none() => false,
            _ => return Err("Custom agents require ACP or text with desktop = 'off'"),
        };
        if argv.iter().filter(|arg| *arg == "{prompt}").count() != usize::from(argument)
            || argv
                .iter()
                .any(|arg| arg != "{prompt}" && arg.contains("{prompt}"))
        {
            return Err("Use one whole {prompt} argument only with input = 'argument'");
        }
        Ok(descriptor)
    }
}

pub(crate) fn validate(
    settings: &ShellSettings,
    profiles: &BTreeMap<String, ShellProfile>,
    target: PromptTarget,
) -> Result<(), String> {
    if !(1..=120).contains(&settings.timeout_secs) {
        return Err("shell.timeout_secs must be in 1..=120".into());
    }
    if let Some(selected) = &settings.selected {
        let id = ProfileId::try_from(selected.clone())?;
        if !profiles.contains_key(id.as_str()) {
            return Err("shell.selected must name a configured agent".into());
        }
    } else if target == PromptTarget::AgentShell {
        return Err("agent_shell requires shell.selected".into());
    }
    for (id, profile) in profiles {
        ProfileId::try_from(id.clone())?;
        profile.descriptor()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v1_rejects_invalid_destination_alias_or_privacy_settings() {
        use crate::config::AppConfig;
        for source in [
            "[shell]\ntimeout_secs = 0",
            "[shell]\ntimeout_secs = 121",
            "[routing]\nprompt_target = 'agent_shell'",
            "[shells.'bad id']\nkind = 'codex'\ndesktop = 'required'",
            "[aliases.apps.'bad id']\nlinux = 'code'",
            "[aliases.phrases]\nstop = { action = 'clear' }",
            "[ui]\nnative_ocr = 1",
            "[ui]\nvoice_transcript = 'true'",
            "[screenshots]\nmacos_stream_idle_secs = -1",
        ] {
            assert!(AppConfig::from_toml_str(source).is_err(), "{source}");
        }
    }

    #[test]
    fn only_explicit_valid_profiles_can_receive_a_prompt() {
        let mut settings = ShellSettings::default();
        let mut profiles = BTreeMap::new();
        assert_eq!(settings.timeout_secs, 120);
        assert!(validate(&settings, &profiles, PromptTarget::LocalBrain).is_ok());
        assert!(validate(&settings, &profiles, PromptTarget::AgentShell).is_err());
        settings.selected = Some("private".into());
        let mut check = |raw: &str| {
            profiles.insert("private".into(), toml::from_str(raw).unwrap());
            validate(&settings, &profiles, PromptTarget::AgentShell).is_ok()
        };
        assert!(check("kind='codex'\ndesktop='required'"));
        assert!(check("kind='cline'\ndesktop='off'"));
        assert!(!check("kind='cline'\ndesktop='required'"));
        assert!(!check("kind='codex'\ndesktop='required'\nargv=['--trust']"));
        assert!(
            toml::from_str::<ShellProfile>("kind='codex'\ndesktop='off'\nenv={KEY='value'}")
                .is_err()
        );
        let executable = std::env::current_exe().unwrap();
        let text = format!(
            "kind='custom'\ntransport='text'\nexecutable='{}'\ninput='argument'\n",
            executable.display()
        );
        assert!(check(&format!("{text}desktop='off'\nargv=['{{prompt}}']")));
        for args in [
            "[]",
            "['{{prompt}}']",
            "['start {prompt}']",
            "['{prompt}', '{prompt}']",
            "['sk-secret', '{prompt}']",
        ] {
            assert!(!check(&format!("{text}desktop='off'\nargv={args}")));
        }
        assert!(!check(&format!(
            "{text}desktop='required'\nargv=['{{prompt}}']"
        )));
        settings.timeout_secs = 0;
        profiles.clear();
        settings.selected = None;
        assert!(validate(&settings, &profiles, PromptTarget::LocalBrain).is_err());
        settings.timeout_secs = 121;
        assert!(validate(&settings, &profiles, PromptTarget::LocalBrain).is_err());
    }
}
