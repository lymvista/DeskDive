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

/// Result of evaluating `[boundaries].private_apps` against an active window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowPrivacy {
    /// `private_apps` is empty, or the window identity was verified and does not match.
    Allowed,
    /// The window matched an entry in `private_apps` by `app_id` or `title`.
    Restricted,
    /// `private_apps` is non-empty, but active window identity could not be verified.
    Unverified,
}

fn strip_exe_suffix(s: &str) -> &str {
    match s.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && ext.eq_ignore_ascii_case("exe") => stem,
        _ => s,
    }
}

fn app_id_matches(pattern: &str, app_id: &str) -> bool {
    let p = pattern.trim();
    let a = app_id.trim();
    !p.is_empty()
        && !a.is_empty()
        && (p.eq_ignore_ascii_case(a)
            || strip_exe_suffix(p).eq_ignore_ascii_case(strip_exe_suffix(a)))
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

impl UserBoundaries {
    pub fn is_empty(&self) -> bool {
        self.private_apps.is_empty()
            && self.blocked_apps.is_empty()
            && self.blocked_regions.is_empty()
    }

    pub fn is_private_app(&self, app_id: &str) -> bool {
        self.private_apps
            .iter()
            .any(|pattern| app_id_matches(pattern, app_id))
    }

    /// Evaluates `[boundaries].private_apps` against `win`, distinguishing a matched private
    /// window (`Restricted`) from an unverified/missing window identity (`Unverified`, fail-closed).
    pub fn window_privacy(&self, win: Option<&ActiveWindowInfo>) -> WindowPrivacy {
        if self.private_apps.is_empty() {
            return WindowPrivacy::Allowed;
        }
        let Some(w) = win else {
            return WindowPrivacy::Unverified;
        };
        let app_id = w.app_id.as_deref().filter(|a| !a.trim().is_empty());
        if app_id.is_some_and(|app| self.is_private_app(app)) {
            return WindowPrivacy::Restricted;
        }
        if w.title.as_deref().is_some_and(|t| {
            let lower = t.to_ascii_lowercase();
            self.private_apps.iter().any(|p| {
                let needle = p.trim();
                !needle.is_empty() && lower.contains(&needle.to_ascii_lowercase())
            })
        }) {
            return WindowPrivacy::Restricted;
        }
        if app_id.is_none() {
            return WindowPrivacy::Unverified;
        }
        WindowPrivacy::Allowed
    }

    /// Returns `true` when `private_apps` is non-empty and the window matches a private app
    /// (by `app_id` or case-insensitive `title` substring), OR when `app_id` is unavailable
    /// (fail-closed so unattributed multi-app/title-only captures cannot leak private apps).
    pub fn is_window_private(&self, win: Option<&ActiveWindowInfo>) -> bool {
        self.window_privacy(win) != WindowPrivacy::Allowed
    }

    pub fn is_blocked_app(&self, app_id: &str) -> bool {
        self.blocked_apps
            .iter()
            .any(|pattern| app_id_matches(pattern, app_id))
    }

    pub fn is_blocked_point(&self, pt: NormalizedPoint) -> bool {
        self.blocked_regions
            .iter()
            .any(|region| region.contains_point(pt))
    }
}
