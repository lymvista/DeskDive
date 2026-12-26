//! Restrictions on an individual proposed effect. Cleanup bypasses evaluation.
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::{AdmissionDecision, Effect, RefusalCode, ResolvedStep, StepRef, UnknownTextFocus};
use crate::{
    desktop::{EntryEvidence, TargetBinding, WindowIdentity},
    subprocess::Supervisor,
};

mod action;
mod entry;
pub mod external;
pub use action::{ActionClass, PolicyAction};
use entry::{EntryPlatform, ProtectedEntries};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyDecision {
    Pass,
    RequireReview {
        source: ReviewSource,
        reason: ReviewReason,
    },
    Deny(PolicyReason),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewSource {
    LocalPolicy,
    EntryEvidence,
    ExternalEvaluator,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewReason {
    ActionRestricted,
    UnknownFocus,
    EvaluatorRequested,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyReason {
    AppNotAllowed,
    UrlHostNotAllowed,
    ActionNotAllowed,
    IdentityUnavailable,
    ProtectedEntry,
    EntryEvidenceRequired,
    ExternalDenied,
    EvaluatorUnavailable,
    Expired,
}

impl PolicyReason {
    pub const fn message_key(self) -> crate::i18n::MsgKey {
        match self {
            Self::AppNotAllowed => crate::i18n::MsgKey::PolicyAppNotAllowed,
            Self::UrlHostNotAllowed => crate::i18n::MsgKey::PolicyUrlHostNotAllowed,
            Self::ActionNotAllowed => crate::i18n::MsgKey::PolicyActionNotAllowed,
            Self::IdentityUnavailable => crate::i18n::MsgKey::PolicyIdentityUnavailable,
            Self::ProtectedEntry => crate::i18n::MsgKey::PolicyProtectedEntry,
            Self::EntryEvidenceRequired => crate::i18n::MsgKey::PolicyEntryEvidenceRequired,
            Self::ExternalDenied => crate::i18n::MsgKey::PolicyExternalDenied,
            Self::EvaluatorUnavailable => crate::i18n::MsgKey::PolicyEvaluatorUnavailable,
            Self::Expired => crate::i18n::MsgKey::PolicyExpired,
        }
    }

    pub const fn refusal_code(self) -> RefusalCode {
        match self {
            Self::ProtectedEntry => RefusalCode::ProtectedEntry,
            Self::EntryEvidenceRequired => RefusalCode::EntryEvidenceRequired,
            Self::EvaluatorUnavailable => RefusalCode::PolicyUnavailable,
            Self::Expired => RefusalCode::StaleContext,
            Self::AppNotAllowed
            | Self::UrlHostNotAllowed
            | Self::ActionNotAllowed
            | Self::IdentityUnavailable
            | Self::ExternalDenied => RefusalCode::PolicyDenied,
        }
    }
}

impl PolicyDecision {
    /// The evaluator verdict carries no free-form data.
    #[allow(non_upper_case_globals)]
    pub const RequireReview: Self = Self::RequireReview {
        source: ReviewSource::ExternalEvaluator,
        reason: ReviewReason::EvaluatorRequested,
    };

    fn combine(self, other: Self) -> Self {
        match (self, other) {
            (Self::Deny(reason), _) | (_, Self::Deny(reason)) => Self::Deny(reason),
            (review @ Self::RequireReview { .. }, _) | (_, review @ Self::RequireReview { .. }) => {
                review
            }
            _ => Self::Pass,
        }
    }

    /// Restrict the result of Owner's SafetyAdmission. Only Owner can supply a
    /// local review id. None means trusted Confirmation is unavailable.
    pub fn restrict(
        self,
        base: AdmissionDecision,
        review_id: Option<u64>,
    ) -> Result<AdmissionDecision, RefusalCode> {
        use AdmissionDecision::*;
        match (base, self) {
            (Allow | Review { .. }, Self::Deny(reason)) => Err(reason.refusal_code()),
            (Allow, Self::RequireReview { .. }) => review_id
                .map(|review_id| Review { review_id })
                .ok_or(RefusalCode::ConfirmationUnavailable),
            (Review { .. }, _) if review_id.is_none() => Err(RefusalCode::ConfirmationUnavailable),
            (base, _) => Ok(base),
        }
    }
}

/// The decision is valid only for the same step, target and revision.
pub struct PolicyGate {
    pub settings: crate::config::PolicySettings,
    pub revision: u64,
}

/// Additional Owner rules. Changes to these or PolicySettings require a new revision.
#[derive(Default)]
pub struct PolicyConfig {
    pub denied_apps: Vec<String>,
    pub denied_actions: Vec<ActionClass>,
    pub review_actions: Vec<ActionClass>,
}

/// Keep one per Owner session, across proposals and policy revisions.
#[derive(Default)]
pub struct PolicyState {
    pub config: PolicyConfig,
    pub unknown_text_focus: UnknownTextFocus,
    platform: EntryPlatform,
    protected: ProtectedEntries,
}

impl PolicyState {
    pub(crate) fn for_desktop(
        unknown_text_focus: UnknownTextFocus,
        source: crate::desktop::EntrySource,
    ) -> Self {
        Self {
            unknown_text_focus,
            platform: match source {
                crate::desktop::EntrySource::Ax => EntryPlatform::MacOs,
                crate::desktop::EntrySource::Uia => EntryPlatform::Windows,
                _ => EntryPlatform::Linux,
            },
            ..Self::default()
        }
    }
}

/// One resolved step, including each individual Action Block step. Owner supplies
/// the earliest applicable evidence, binding and policy deadline.
#[derive(Clone, PartialEq)]
pub struct PolicyRequest {
    pub step: StepRef,
    pub action: PolicyAction,
    pub target: TargetBinding,
    /// Resolved `focus_window` target or `drag` destination (`to`), `None` for `OpenUrl`.
    pub destination: Option<WindowIdentity>,
    pub entry: Option<EntryEvidence>,
    pub expires_at: Instant,
}

fn identity(value: &str) -> Option<&str> {
    let id = value.trim();
    (!id.is_empty() && !value.contains(crate::config::policy::prohibited_identity_char))
        .then_some(id)
}

fn window_app(window: &WindowIdentity) -> Option<&str> {
    identity(&window.id)?;
    identity(window.app.as_deref()?)
}

impl PolicyRequest {
    fn app(&self) -> Option<&str> {
        let evidence = &self.target.evidence;
        let window = match &self.action {
            PolicyAction::PressButton { binding, .. } => return identity(&binding.application),
            PolicyAction::Native(ResolvedStep::LaunchApp(app)) => return identity(app),
            PolicyAction::Native(ResolvedStep::OpenUrl(_)) => return None,
            PolicyAction::Native(ResolvedStep::FocusWindow(_)) => self.destination.as_ref(),
            _ if self.action.targets_point() => evidence.hit.as_ref(),
            _ => evidence.foreground.as_ref(),
        }?;
        window_app(window)
    }

    fn url_host(&self) -> Option<String> {
        let PolicyAction::Native(ResolvedStep::OpenUrl(url)) = &self.action else {
            return None;
        };
        super::native::http_url(url)?.host_str().map(str::to_owned)
    }
}

#[must_use]
pub struct BoundDecision {
    request: PolicyRequest,
    revision: u64,
    decision: PolicyDecision,
}

impl BoundDecision {
    pub(crate) fn request(&self) -> &PolicyRequest {
        &self.request
    }

    /// A verdict for reporting. Recheck against live evidence before dispatch.
    pub fn decision(&self) -> PolicyDecision {
        if !self.request.action.bypasses_policy() && Instant::now() >= self.expires_at() {
            self.decision
                .combine(PolicyDecision::Deny(PolicyReason::Expired))
        } else {
            self.decision
        }
    }

    pub fn expires_at(&self) -> Instant {
        self.request.expires_at
    }
}

impl PolicyGate {
    pub(super) fn permits_app(&self, state: &PolicyState, app: &str) -> bool {
        identity(app) == Some(app)
            && matches!(
                self.denies_app(state, ActionClass::ReadOnly, app),
                Ok(false)
            )
            && (self.settings.allowed_apps.is_empty()
                || self.settings.allowed_apps.iter().any(|rule| rule == app))
    }

    pub(super) fn has_app_rules(&self, state: &PolicyState) -> bool {
        !self.settings.allowed_apps.is_empty()
            || !self.settings.denied_apps.is_empty()
            || !state.config.denied_apps.is_empty()
    }

    fn denies_app(
        &self,
        state: &PolicyState,
        class: ActionClass,
        app: &str,
    ) -> Result<bool, PolicyReason> {
        use crate::desktop::win32_plan::{AppTarget, app_target};

        let mut rules = self
            .settings
            .denied_apps
            .iter()
            .chain(&state.config.denied_apps);
        if state.platform != EntryPlatform::Windows {
            return Ok(rules.any(|rule| rule == app));
        }
        // Registered application IDs can contain backslashes. Only an explicit
        // executable path has a filename distinct from its application ID.
        let filename = if class == ActionClass::LaunchApp {
            match app_target(app).map_err(|_| PolicyReason::IdentityUnavailable)? {
                AppTarget::Name(name) => name,
                AppTarget::Executable(path) => path.rsplit(['\\', '/']).next().unwrap_or(path),
            }
        } else {
            app
        };
        let stem = filename
            .rsplit_once('.')
            .filter(|(_, ext)| ext.eq_ignore_ascii_case("exe"));
        Ok(rules.any(|rule| {
            app.eq_ignore_ascii_case(rule)
                || filename.eq_ignore_ascii_case(rule)
                || stem.is_some_and(|(name, _)| name.eq_ignore_ascii_case(rule))
        }))
    }

    /// Apply local restrictions now. The returned future owns its inputs and
    /// can run outside Owner's intervention loop without borrowing state.
    pub fn evaluate(
        &self,
        state: &mut PolicyState,
        request: PolicyRequest,
        supervisor: Option<Arc<dyn Supervisor>>,
        cancel: CancellationToken,
    ) -> impl Future<Output = BoundDecision> + Send + 'static + use<> {
        let revision = self.revision;
        let (local, evaluator) = match request.action.classification() {
            None => (PolicyDecision::Pass, None),
            Some(kind @ (_, class)) => match self.local(state, &request, class) {
                Err(reason) => (PolicyDecision::Deny(reason), None),
                Ok(local) => (
                    local,
                    self.settings.external.clone().map(|config| (config, kind)),
                ),
            },
        };
        async move {
            let decision = if let Some((config, kind)) = evaluator {
                let verdict = external::evaluate(
                    supervisor.as_deref(),
                    config,
                    &request,
                    kind,
                    revision,
                    &cancel,
                )
                .await;
                local.combine(verdict)
            } else {
                local
            };
            BoundDecision {
                request,
                revision,
                decision,
            }
        }
    }

    /// Compare against the original step and deadline at both review checks and
    /// immediately before dispatch. A changed snapshot requires fresh admission.
    pub fn recheck(
        &self,
        state: &mut PolicyState,
        bound: &BoundDecision,
        live: &PolicyRequest,
    ) -> Result<PolicyDecision, RefusalCode> {
        let Some(kind @ (_, class)) = live.action.classification() else {
            return Ok(PolicyDecision::Pass);
        };
        let original = &bound.request;
        if self.revision != bound.revision
            || original.step != live.step
            || original.action.classification() != Some(kind)
            || original.expires_at != live.expires_at
            || Instant::now() >= original.expires_at
        {
            return Err(RefusalCode::StaleContext);
        }
        if original.target != live.target
            || original.destination != live.destination
            || original.action != live.action
        {
            return Err(RefusalCode::StaleTarget);
        }
        // Apply the current floor even to equal samples. A different probe
        // may have established protection while confirmation was pending.
        let local = self
            .local(state, live, class)
            .map_err(PolicyReason::refusal_code)?;
        // A fresh sample has a different monotonic timestamp. Compare the
        // actual findings only, after updating positive protection above.
        let finding = |e: &Option<EntryEvidence>| {
            e.as_ref().map(|v| {
                (
                    v.window.clone(),
                    v.sample.source,
                    v.sample.state,
                    v.sample.reason,
                )
            })
        };
        if finding(&original.entry) != finding(&live.entry) {
            return Err(RefusalCode::StaleTarget);
        }
        Ok(bound.decision.combine(local))
    }

    fn local(
        &self,
        state: &mut PolicyState,
        request: &PolicyRequest,
        class: ActionClass,
    ) -> Result<PolicyDecision, PolicyReason> {
        if Instant::now() >= request.expires_at {
            return Err(PolicyReason::Expired);
        }
        if request.target.observation.surface_id != request.target.evidence.binding.surface_id {
            return Err(PolicyReason::IdentityUnavailable);
        }
        // Record positive protection even if a missing identity takes precedence.
        let entry = state.check_entry(request, self.settings.require_verified_non_protected_entry);
        let mut apps = [None; 2];
        let mut host = None;
        if class == ActionClass::OpenUrl {
            host = Some(
                request
                    .url_host()
                    .ok_or(PolicyReason::IdentityUnavailable)?,
            );
        } else if self.has_app_rules(state) {
            apps[0] = Some(request.app().ok_or(PolicyReason::IdentityUnavailable)?);
            if class == ActionClass::Drag {
                apps[1] = Some(
                    request
                        .destination
                        .as_ref()
                        .and_then(window_app)
                        .ok_or(PolicyReason::IdentityUnavailable)?,
                );
            }
        }
        let entry = entry?;
        let config = &state.config;
        for app in apps.into_iter().flatten() {
            if self.denies_app(state, class, app)? {
                return Err(PolicyReason::AppNotAllowed);
            }
        }
        if self.settings.denied_actions.contains(&class) || config.denied_actions.contains(&class) {
            return Err(PolicyReason::ActionNotAllowed);
        }
        let allowed = &self.settings.allowed_apps;
        if !allowed.is_empty()
            && apps
                .into_iter()
                .flatten()
                .any(|app| !allowed.iter().any(|rule| rule == app))
        {
            return Err(PolicyReason::AppNotAllowed);
        }
        let hosts = &self.settings.allowed_url_hosts;
        if let Some(host) = host
            && !hosts.is_empty()
            && !hosts
                .iter()
                .any(|allowed| allowed.eq_ignore_ascii_case(&host))
        {
            return Err(PolicyReason::UrlHostNotAllowed);
        }
        if matches!(
            request.action,
            PolicyAction::PressButton {
                require_review: true,
                ..
            }
        ) || self.settings.review_actions.contains(&class)
            || config.review_actions.contains(&class)
        {
            return Ok(PolicyDecision::RequireReview {
                source: ReviewSource::LocalPolicy,
                reason: ReviewReason::ActionRestricted,
            });
        }
        Ok(entry)
    }
}
