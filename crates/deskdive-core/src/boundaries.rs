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
