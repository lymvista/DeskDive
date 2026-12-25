use crate::{control::policy::ActionClass, models::ModelError};
use serde::{Deserialize, Deserializer, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PolicySettings {
    pub require_verified_non_protected_entry: bool,
    #[serde(deserialize_with = "app_ids", skip_serializing_if = "Vec::is_empty")]
    pub allowed_apps: Vec<String>,
    #[serde(deserialize_with = "app_ids", skip_serializing_if = "Vec::is_empty")]
    pub denied_apps: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub denied_actions: Vec<ActionClass>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub review_actions: Vec<ActionClass>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allowed_url_hosts: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external: Option<ExternalPolicy>,
}

pub(crate) fn prohibited_identity_char(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

impl PolicySettings {
    pub(super) fn validate(&self) -> Result<(), ModelError> {
        for id in self.allowed_apps.iter().chain(&self.denied_apps) {
            if id.is_empty()
                || id.trim() != id
                || id.contains(['*', '?'])
                || id.starts_with('^')
                || id.ends_with('$')
                || id.contains(prohibited_identity_char)
                || super::looks_secret(id)
            {
                return Err(super::invalid("Expected an exact application identifier"));
            }
        }
        if self
            .denied_actions
            .iter()
            .chain(&self.review_actions)
            .any(|action| !action.is_public_rule())
        {
            return Err(super::invalid("Invalid policy action"));
        }
        Ok(())
    }
}

fn app_ids<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    let mut ids = Vec::<String>::deserialize(deserializer)?;
    for id in &mut ids {
        // Keep control characters visible to validation, even at the edges.
        let trimmed = id.trim_matches(|c: char| c.is_whitespace() && !c.is_control());
        if trimmed.len() != id.len() {
            *id = trimmed.to_owned();
        }
    }
    Ok(ids)
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalPolicy {
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
}

impl std::fmt::Debug for ExternalPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExternalPolicy")
            .field("args", &self.args.len())
            .finish_non_exhaustive()
    }
}
