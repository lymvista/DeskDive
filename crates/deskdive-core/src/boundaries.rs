use crate::{Observation, SemanticsOutcome};
use serde::{Deserialize, Serialize};

/// Normalized point in `0.0..=1.0` coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct NormalizedPoint {
    pub x: f64,
    pub y: f64,
}

/// Normalized rectangle in `0.0..=1.0` coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct NormalizedRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl NormalizedRect {
    pub fn contains_point(self, pt: NormalizedPoint) -> bool {
        pt.x >= self.x
            && pt.x <= self.x + self.width
            && pt.y >= self.y
            && pt.y <= self.y + self.height
    }
}

/// Signed virtual-desktop pixel rectangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PixelRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// Metadata describing the currently focused window when known.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ActiveWindowInfo {
    pub app_id: Option<String>,
    pub title: Option<String>,
    pub surface_id: Option<String>,
    pub bounds: Option<PixelRect>,
}

/// Explicit user-configured boundary table, defaulting to empty.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UserBoundaries {
    #[serde(default)]
    pub private_apps: Vec<String>,
    #[serde(default)]
    pub blocked_apps: Vec<String>,
    #[serde(default)]
    pub blocked_regions: Vec<NormalizedRect>,
}

/// Explicit privacy classification distinguishing a matched private app from missing identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrivacyVerdict {
    Clear,
    MatchedPrivateApp,
    UnverifiedForeground,
}

impl UserBoundaries {
    pub fn is_empty(&self) -> bool {
        self.private_apps.is_empty()
            && self.blocked_apps.is_empty()
            && self.blocked_regions.is_empty()
    }

    pub fn is_private_app(&self, app_id: &str) -> bool {
        self.private_apps
            .iter()
            .any(|pattern| pattern.eq_ignore_ascii_case(app_id))
    }

    pub fn classify_window_privacy(&self, win: Option<&ActiveWindowInfo>) -> PrivacyVerdict {
        if self.private_apps.is_empty() {
            return PrivacyVerdict::Clear;
        }
        let Some(w) = win else {
            return PrivacyVerdict::UnverifiedForeground;
        };
        let Some(app) = w.app_id.as_deref().filter(|a| !a.trim().is_empty()) else {
            return PrivacyVerdict::UnverifiedForeground;
        };
        if self.is_private_app(app) {
            return PrivacyVerdict::MatchedPrivateApp;
        }
        if w.title.as_deref().is_some_and(|t| {
            let lower = t.to_ascii_lowercase();
            self.private_apps
                .iter()
                .any(|p| !p.is_empty() && lower.contains(&p.to_ascii_lowercase()))
        }) {
            PrivacyVerdict::MatchedPrivateApp
        } else {
            PrivacyVerdict::Clear
        }
    }

    /// Returns `true` when `private_apps` is non-empty and the window matches a private app
    /// (by `app_id` or case-insensitive `title` substring), OR when `app_id` is unavailable
    /// (fail-closed so unattributed multi-app/title-only captures cannot leak private apps).
    pub fn is_window_private(&self, win: Option<&ActiveWindowInfo>) -> bool {
        !matches!(self.classify_window_privacy(win), PrivacyVerdict::Clear)
    }

    fn mask_window(&self, win: &mut Option<ActiveWindowInfo>) -> bool {
        if !self.is_window_private(win.as_ref()) {
            return false;
        }
        if let Some(w) = win {
            w.title = None;
        }
        true
    }

    pub fn mask_observation(&self, obs: &mut Observation) {
        if self.mask_window(&mut obs.active_window) {
            obs.encoded = None;
            obs.changed_tiles.clear();
            obs.dhash = 0;
        }
    }

    pub fn mask_semantics(&self, sem: &mut SemanticsOutcome) -> bool {
        let private = self.mask_window(&mut sem.active_window);
        if private {
            sem.nodes.clear();
            sem.error = None;
        }
        private
    }

    pub fn is_blocked_app(&self, app_id: &str) -> bool {
        self.blocked_apps
            .iter()
            .any(|pattern| pattern.eq_ignore_ascii_case(app_id))
    }

    pub fn is_blocked_point(&self, pt: NormalizedPoint) -> bool {
        self.blocked_regions
            .iter()
            .any(|region| region.contains_point(pt))
    }
}
