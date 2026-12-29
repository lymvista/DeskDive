//! Read-only compositor metadata. No dispatchers, pointer probes or X11 state.
use super::{
    CheckResult, LogicalOutput, Rect, TargetBinding, VisibleWindow, WaylandMonitor, WindowIdentity,
    WindowInfo, is_password_manager, output_within, place_monitors,
};
use serde::{Deserialize, de::DeserializeOwned};
use std::{collections::HashMap, process::Command, time::Duration};

pub(super) fn detected() -> bool {
    std::env::var("HYPRLAND_INSTANCE_SIGNATURE").is_ok_and(|s| !s.trim().is_empty())
        || std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|s| {
            s.split(':')
                .any(|d| d.trim().eq_ignore_ascii_case("Hyprland"))
        })
}

fn query<T: DeserializeOwned>(request: &str) -> Option<T> {
    let result = output_within(
        Command::new("hyprctl").args(["-j", request]),
        Duration::from_millis(500),
    )
    .ok()?;
    if !result.status.success() {
        return None;
    }
    serde_json::from_slice(&result.stdout).ok()
}

#[derive(Clone, Deserialize)]
struct Monitor {
    name: String,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    scale: f64,
    transform: u8,
    disabled: Option<bool>,
    #[serde(rename = "activeWorkspace")]
    active_workspace: Option<MonitorWorkspace>,
    #[serde(rename = "specialWorkspace")]
    special_workspace: Option<MonitorWorkspace>,
}

#[derive(Clone, Deserialize)]
struct MonitorWorkspace {
    id: Option<i64>,
}

impl Monitor {
    fn output(self) -> Option<LogicalOutput> {
        if self.name.trim().is_empty() || !self.scale.is_finite() || self.scale <= 0. {
            return None;
        }
        let native = match self.transform {
            0 | 2 | 4 | 6 => (self.width, self.height),
            1 | 3 | 5 | 7 => (self.height, self.width),
            _ => return None,
        };
        let logical = |n| (f64::from(n) / self.scale).round() as u32;
        Some(LogicalOutput {
            name: self.name,
            logical: Rect {
                x: self.x,
                y: self.y,
                width: logical(native.0),
                height: logical(native.1),
            },
            native,
            scale: self.scale,
        })
    }
}

/// Native fallback for sessions without a usable xdg-output snapshot. Never
/// mix a partial reply with another layout or infer a primary from focus.
pub(super) fn monitors() -> Option<Vec<WaylandMonitor>> {
    let reply: Vec<Monitor> = query("monitors")?;
    let outputs = reply
        .into_iter()
        .filter(|o| o.disabled != Some(true))
        .map(Monitor::output)
        .collect::<Option<Vec<_>>>()?;
    let mut monitors = place_monitors(outputs).ok()?;
    for monitor in &mut monitors {
        monitor.info.primary = false;
    }
    Some(monitors)
}

#[derive(Deserialize)]
struct ActiveWindow {
    address: String,
    title: String,
    #[serde(flatten)]
    client: Client,
}

#[derive(Clone, Deserialize)]
struct Workspace {
    id: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Workspaces {
    active_workspace: Workspace,
    special_workspace: Option<Workspace>,
}

impl Workspaces {
    fn shows(&self, id: i64) -> bool {
        self.active_workspace.id == id
            || self.special_workspace.as_ref().is_some_and(|w| w.id == id)
    }
}

#[derive(Deserialize)]
struct Client {
    address: Option<String>,
    class: Option<String>,
    mapped: Option<bool>,
    hidden: Option<bool>,
    visible: Option<bool>,
    at: Option<(i32, i32)>,
    size: Option<(u32, u32)>,
    workspace: Option<Workspace>,
    pinned: Option<bool>,
    floating: Option<bool>,
    pid: Option<u32>,
    #[serde(rename = "focusHistoryID")]
    focus_history_id: Option<i64>,
}

impl Client {
    fn logical(&self) -> Option<Rect> {
        let (x, y) = self.at?;
        let (width, height) = self.size?;
        Some(Rect {
            x,
            y,
            width,
            height,
        })
    }
}

// Read native app IDs without inspecting titles. A compositor that cannot
// enumerate clients still supplies the independent foreground sample.
pub(super) fn password_manager_visible(monitors: &[WaylandMonitor], source: Rect) -> bool {
    let Some(clients) = query::<Vec<Client>>("clients") else {
        return false;
    };
    let workspaces = std::cell::LazyCell::new(|| query::<Vec<Workspaces>>("monitors"));
    clients.iter().any(|client| {
        let Some(app) = client
            .class
            .as_deref()
            .filter(|app| is_password_manager(app))
        else {
            return false;
        };
        let off_workspace = client.pinned != Some(true)
            && client.workspace.as_ref().is_some_and(|workspace| {
                workspaces.as_ref().is_some_and(|outputs| {
                    !outputs.is_empty() && !outputs.iter().any(|output| output.shows(workspace.id))
                })
            });
        let window = VisibleWindow {
            app,
            bounds: None,
            visible: client.mapped != Some(false),
            minimized: client.hidden == Some(true),
            cloaked: off_workspace,
        };
        // Windows can straddle outputs with different scale factors. Check
        // each logical overlap against that output's physical source.
        match client.logical() {
            Some(bounds) if bounds.width > 0 && bounds.height > 0 && !monitors.is_empty() => {
                monitors.iter().any(|m| {
                    m.logical.overlap_area(bounds) > 0
                        && VisibleWindow {
                            bounds: Some(m.info.bounds),
                            ..window
                        }
                        .protects(source)
                })
            }
            _ => window.protects(source),
        }
    })
}

pub(super) fn active_window(monitors: &[WaylandMonitor]) -> Option<WindowInfo> {
    let window: ActiveWindow = query("activewindow")?;
    let address = u64::from_str_radix(window.address.strip_prefix("0x")?, 16).ok()?;
    let client = window.client;
    if address == 0 || client.mapped == Some(false) || client.hidden == Some(true) {
        return None;
    }
    let bounds = client.logical().and_then(|region| {
        let mut matches = monitors
            .iter()
            .filter_map(|m| m.logical.project_region(region, m.info.bounds));
        let bounds = matches.next()?;
        matches.next().is_none().then_some(bounds)
    });
    Some(WindowInfo {
        id: window.address,
        title: window.title,
        app: client.class.filter(|name| !name.trim().is_empty()),
        editable: None,
        bounds,
    })
}

#[derive(Deserialize)]
struct CursorPos {
    x: i32,
    y: i32,
}

#[derive(Deserialize)]
struct LayerSurface {
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    namespace: Option<String>,
}

#[derive(Deserialize)]
struct LayerMonitor {
    levels: HashMap<String, Vec<LayerSurface>>,
}

struct Snapshot {
    monitors: Vec<WaylandMonitor>,
    clients: Vec<Client>,
    active: ActiveWindow,
    layers: HashMap<String, LayerMonitor>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Hit {
    Window(WindowIdentity),
    Occluded,
    Unknown,
}

fn parse_address(address: &str) -> Option<u64> {
    u64::from_str_radix(address.strip_prefix("0x")?, 16)
        .ok()
        .filter(|id| *id != 0)
}

fn identity(address: &str, class: Option<&str>, pid: Option<u32>) -> Option<WindowIdentity> {
    parse_address(address)?;
    Some(WindowIdentity {
        id: address.to_owned(),
        app: class
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(ToOwned::to_owned),
        process_id: pid,
        lifetime: Some(address.to_owned()),
    })
}

fn client_visible(client: &Client, monitors: &[Monitor]) -> bool {
    if client.mapped == Some(false) || client.hidden == Some(true) || client.visible == Some(false)
    {
        return false;
    }
    if client.pinned == Some(true) {
        return true;
    }
    let Some(workspace) = client.workspace.as_ref() else {
        return false;
    };
    monitors.iter().any(|monitor| {
        monitor
            .active_workspace
            .as_ref()
            .and_then(|active| active.id)
            == Some(workspace.id)
            || monitor
                .special_workspace
                .as_ref()
                .and_then(|special| special.id)
                == Some(workspace.id)
    })
}

fn contains_logical(client: &Client, x: i32, y: i32) -> bool {
    client.logical().is_some_and(|bounds| bounds.contains(x, y))
}

fn layer_contains(layer: &LayerSurface, x: i32, y: i32) -> bool {
    Rect {
        x: layer.x,
        y: layer.y,
        width: layer.w,
        height: layer.h,
    }
    .contains(x, y)
}

fn lock_namespace(namespace: &str) -> bool {
    let name = namespace.to_ascii_lowercase();
    ["lock", "hyprlock", "swaylock", "gtklock"]
        .iter()
        .any(|needle| name.contains(needle))
}

fn popup_namespace(namespace: &str) -> bool {
    let name = namespace.to_ascii_lowercase();
    ["popup", "menu", "tooltip", "dropdown"]
        .iter()
        .any(|needle| name.contains(needle))
}

fn layers_at(layers: &HashMap<String, LayerMonitor>, x: i32, y: i32) -> Hit {
    let mut saw_unknown = false;
    for monitor in layers.values() {
        for level in ["3", "2"] {
            let Some(surfaces) = monitor.levels.get(level) else {
                saw_unknown = true;
                continue;
            };
            for surface in surfaces {
                if surface.w == 0 || surface.h == 0 {
                    saw_unknown = true;
                    continue;
                }
                if !layer_contains(surface, x, y) {
                    continue;
                }
                let namespace = surface.namespace.as_deref().unwrap_or("");
                if namespace.trim().is_empty() || lock_namespace(namespace) {
                    return Hit::Unknown;
                }
                if popup_namespace(namespace) || level == "3" || level == "2" {
                    return Hit::Occluded;
                }
            }
        }
    }
    if saw_unknown {
        Hit::Unknown
    } else {
        Hit::Window(WindowIdentity {
            id: String::new(),
            app: None,
            process_id: None,
            lifetime: None,
        })
    }
}

fn window_hit(clients: &[Client], monitors: &[Monitor], x: i32, y: i32) -> Hit {
    let mut hits: Vec<&Client> = clients
        .iter()
        .filter(|client| client_visible(client, monitors) && contains_logical(client, x, y))
        .collect();
    if hits.is_empty() {
        return Hit::Unknown;
    }
    hits.sort_by(|a, b| {
        b.floating
            .unwrap_or(false)
            .cmp(&a.floating.unwrap_or(false))
            .then(
                a.focus_history_id
                    .unwrap_or(i64::MAX)
                    .cmp(&b.focus_history_id.unwrap_or(i64::MAX)),
            )
    });
    let top = hits[0];
    if hits.get(1).is_some_and(|other| {
        other.floating.unwrap_or(false) == top.floating.unwrap_or(false)
            && other.focus_history_id == top.focus_history_id
    }) {
        return Hit::Unknown;
    }
    match top
        .address
        .as_deref()
        .and_then(|address| identity(address, top.class.as_deref(), top.pid))
    {
        Some(id) => Hit::Window(id),
        None => Hit::Unknown,
    }
}

fn physical_to_logical(monitors: &[WaylandMonitor], x: i32, y: i32) -> Option<(i32, i32)> {
    let monitor = monitors
        .iter()
        .find(|monitor| monitor.info.bounds.contains(x, y))?;
    if monitor.info.bounds.width == 0 || monitor.info.bounds.height == 0 {
        return None;
    }
    let dx = x.abs_diff(monitor.info.bounds.x);
    let dy = y.abs_diff(monitor.info.bounds.y);
    let lx = monitor.logical.x
        + ((u64::from(dx) * u64::from(monitor.logical.width))
            / u64::from(monitor.info.bounds.width)) as i32;
    let ly = monitor.logical.y
        + ((u64::from(dy) * u64::from(monitor.logical.height))
            / u64::from(monitor.info.bounds.height)) as i32;
    Some((lx, ly))
}

fn identities_match(expected: &WindowIdentity, live: &WindowIdentity) -> CheckResult {
    if expected.id.trim().is_empty() || live.id.trim().is_empty() {
        return CheckResult::Unavailable;
    }
    if expected.id != live.id {
        return CheckResult::Changed;
    }
    if expected
        .app
        .as_ref()
        .is_some_and(|app| live.app.as_ref() != Some(app))
        || expected
            .process_id
            .is_some_and(|pid| live.process_id != Some(pid))
        || expected
            .lifetime
            .as_ref()
            .is_some_and(|lifetime| live.lifetime.as_ref() != Some(lifetime))
    {
        return CheckResult::Changed;
    }
    CheckResult::Matched
}

fn evaluate(snapshot: &Snapshot, raw_monitors: &[Monitor], target: &TargetBinding) -> CheckResult {
    if snapshot
        .layers
        .values()
        .flat_map(|monitor| monitor.levels.values())
        .flatten()
        .any(|layer| layer.namespace.as_deref().is_some_and(lock_namespace))
    {
        return CheckResult::Unavailable;
    }
    let Some(live) = identity(
        &snapshot.active.address,
        snapshot.active.client.class.as_deref(),
        snapshot.active.client.pid,
    ) else {
        return CheckResult::Unavailable;
    };
    if !client_visible(&snapshot.active.client, raw_monitors) {
        return CheckResult::Unavailable;
    }
    let Some(expected) = target.evidence.foreground.as_ref() else {
        return CheckResult::Unavailable;
    };
    match identities_match(expected, &live) {
        CheckResult::Matched => {}
        other => return other,
    }
    let Some((x, y)) = target.anchor else {
        return CheckResult::Matched;
    };
    let Some((lx, ly)) = physical_to_logical(&snapshot.monitors, x, y) else {
        return CheckResult::Unavailable;
    };
    match layers_at(&snapshot.layers, lx, ly) {
        Hit::Unknown => return CheckResult::Unavailable,
        Hit::Occluded => return CheckResult::Changed,
        Hit::Window(_) => {}
    }
    match window_hit(&snapshot.clients, raw_monitors, lx, ly) {
        Hit::Unknown => CheckResult::Unavailable,
        Hit::Occluded => CheckResult::Changed,
        Hit::Window(hit) => {
            if hit.id != live.id {
                return CheckResult::Changed;
            }
            match target.evidence.hit.as_ref() {
                Some(expected_hit) => identities_match(expected_hit, &hit),
                None => CheckResult::Unavailable,
            }
        }
    }
}

fn snapshot() -> Option<(Snapshot, Vec<Monitor>)> {
    let raw_monitors: Vec<Monitor> = query("monitors")?;
    let outputs = raw_monitors
        .iter()
        .filter(|monitor| monitor.disabled != Some(true))
        .cloned()
        .map(Monitor::output)
        .collect::<Option<Vec<_>>>()?;
    let mut monitors = place_monitors(outputs).ok()?;
    for monitor in &mut monitors {
        monitor.info.primary = false;
    }
    Some((
        Snapshot {
            monitors,
            clients: query("clients")?,
            active: query("activewindow")?,
            layers: query("layers")?,
        },
        raw_monitors,
    ))
}

/// Read-only Hyprland preflight. Timeouts, partial JSON and unknown occlusion
/// fail closed. This does not inject input.
pub(super) fn preflight(target: &TargetBinding) -> CheckResult {
    if !detected() {
        return CheckResult::Unavailable;
    }
    let Some((snapshot, raw_monitors)) = snapshot() else {
        return CheckResult::Unavailable;
    };
    evaluate(&snapshot, &raw_monitors, target)
}

/// Doctor probe: confirm a live Hyprland snapshot can name focus and the
/// window under the current pointer. Occlusion fails closed.
pub(super) fn probe() -> Result<&'static str, &'static str> {
    if !detected() {
        return Err("Hyprland is not the active compositor");
    }
    let Some((snapshot, raw_monitors)) = snapshot() else {
        return Err("Hyprland query timed out or returned partial JSON");
    };
    if snapshot
        .layers
        .values()
        .flat_map(|monitor| monitor.levels.values())
        .flatten()
        .any(|layer| layer.namespace.as_deref().is_some_and(lock_namespace))
    {
        return Err("lockscreen layer is present");
    }
    let Some(live) = identity(
        &snapshot.active.address,
        snapshot.active.client.class.as_deref(),
        snapshot.active.client.pid,
    ) else {
        return Err("focused window identity is unavailable");
    };
    if !client_visible(&snapshot.active.client, &raw_monitors) {
        return Err("focused window is not on an active workspace");
    }
    let cursor: CursorPos =
        query("cursorpos").ok_or("Hyprland cursor query timed out or returned partial JSON")?;
    match layers_at(&snapshot.layers, cursor.x, cursor.y) {
        Hit::Unknown => return Err("layer occlusion cannot be verified"),
        Hit::Occluded => return Err("a top or overlay layer covers the pointer"),
        Hit::Window(_) => {}
    }
    match window_hit(&snapshot.clients, &raw_monitors, cursor.x, cursor.y) {
        Hit::Window(hit) if hit.id == live.id => {
            Ok("read-only hyprctl focus and pointer hit verified")
        }
        Hit::Window(_) => Err("pointer hit does not match the focused window"),
        Hit::Occluded | Hit::Unknown => Err("pointer hit cannot be verified"),
    }
}

pub(super) fn snapshot_ready() -> bool {
    snapshot().is_some_and(|(snapshot, raw)| {
        identity(
            &snapshot.active.address,
            snapshot.active.client.class.as_deref(),
            snapshot.active.client.pid,
        )
        .is_some()
            && client_visible(&snapshot.active.client, &raw)
            && query::<CursorPos>("cursorpos").is_some()
    })
}

#[cfg(test)]
fn snapshot_from_json(
    monitors: &str,
    clients: &str,
    active: &str,
    layers: &str,
) -> Option<(Snapshot, Vec<Monitor>)> {
    let raw_monitors: Vec<Monitor> = serde_json::from_str(monitors).ok()?;
    let outputs = raw_monitors
        .iter()
        .filter(|monitor| monitor.disabled != Some(true))
        .cloned()
        .map(Monitor::output)
        .collect::<Option<Vec<_>>>()?;
    let mut placed = place_monitors(outputs).ok()?;
    for monitor in &mut placed {
        monitor.info.primary = false;
    }
    Some((
        Snapshot {
            monitors: placed,
            clients: serde_json::from_str(clients).ok()?,
            active: serde_json::from_str(active).ok()?,
            layers: serde_json::from_str(layers).ok()?,
        },
        raw_monitors,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::{ObservationRef, SurfaceEvidence, WindowGeometry};
    use crate::surface::SurfaceBindingRef;
    use std::num::NonZeroU64;

    const MONITORS: &str = r#"[
        {"name":"DP-4","x":0,"y":0,"width":3840,"height":2160,"scale":1.5,"transform":0,
         "activeWorkspace":{"id":2},"specialWorkspace":{"address":"","name":""}},
        {"name":"DP-11","x":2560,"y":0,"width":3840,"height":2160,"scale":1.5,"transform":0,
         "activeWorkspace":{"id":3},"specialWorkspace":{"address":"","name":""}},
        {"name":"eDP-2","x":1280,"y":1440,"width":2560,"height":1600,"scale":1.0,"transform":0,
         "activeWorkspace":{"id":1},"specialWorkspace":{"address":"","name":""}}
    ]"#;

    const LAYERS_CLEAR: &str = r#"{
        "DP-4":{"levels":{"0":[],"1":[],"2":[],"3":[]}},
        "DP-11":{"levels":{"0":[],"1":[],"2":[],"3":[]}},
        "eDP-2":{"levels":{"0":[],"1":[],"2":[],"3":[]}}
    }"#;

    fn pin(id: &str, anchor: Option<(i32, i32)>) -> TargetBinding {
        let identity = WindowIdentity {
            id: id.into(),
            app: Some("editor".into()),
            process_id: Some(12),
            lifetime: Some(id.into()),
        };
        TargetBinding {
            observation: ObservationRef {
                surface_id: 1,
                observation_id: NonZeroU64::new(1).unwrap(),
            },
            evidence: SurfaceEvidence {
                binding: SurfaceBindingRef {
                    surface_id: 1,
                    binding_generation: 1,
                },
                topology_revision: 0,
                layout_revision: 0,
                source_revision: 0,
                foreground: Some(identity.clone()),
                geometry: Some(WindowGeometry {
                    outer_bounds: Rect {
                        x: 3840,
                        y: 0,
                        width: 3840,
                        height: 2160,
                    },
                    visible_frame_bounds: None,
                }),
                hit: anchor.map(|_| identity),
            },
            anchor,
        }
    }

    fn clients_one() -> &'static str {
        r#"[{
            "address":"0xabc","class":"editor","mapped":true,"hidden":false,"visible":true,
            "at":[2566,"ignore"],"size":[1270,1394],"workspace":{"id":3},"pinned":false,
            "floating":false,"pid":12,"focusHistoryID":0
        }]"#
    }

    fn active_one() -> &'static str {
        r#"{
            "address":"0xabc","class":"editor","mapped":true,"hidden":false,"visible":true,
            "at":[2566,39],"size":[1270,1394],"workspace":{"id":3},"pinned":false,
            "floating":false,"pid":12,"focusHistoryID":0,"title":"Editor"
        }"#
    }

    #[test]
    fn mixed_scale_anchor_matches_the_focused_window() {
        let clients = r#"[{
            "address":"0xabc","class":"editor","mapped":true,"hidden":false,"visible":true,
            "at":[2566,39],"size":[1270,1394],"workspace":{"id":3},"pinned":false,
            "floating":false,"pid":12,"focusHistoryID":0
        }]"#;
        let (snapshot, raw) =
            snapshot_from_json(MONITORS, clients, active_one(), LAYERS_CLEAR).unwrap();
        // DP-11 logical (2566, 39) at scale 1.5 maps near physical (3849, 59).
        assert_eq!(
            evaluate(&snapshot, &raw, &pin("0xabc", Some((3849, 59)))),
            CheckResult::Matched
        );
    }

    #[test]
    fn inactive_workspace_fails_closed() {
        let clients = r#"[{
            "address":"0xabc","class":"editor","mapped":true,"hidden":false,"visible":true,
            "at":[2566,39],"size":[1270,1394],"workspace":{"id":9},"pinned":false,
            "floating":false,"pid":12,"focusHistoryID":0
        }]"#;
        let active = r#"{
            "address":"0xabc","class":"editor","mapped":true,"hidden":false,"visible":true,
            "at":[2566,39],"size":[1270,1394],"workspace":{"id":9},"pinned":false,
            "floating":false,"pid":12,"focusHistoryID":0,"title":"Editor"
        }"#;
        let (snapshot, raw) = snapshot_from_json(MONITORS, clients, active, LAYERS_CLEAR).unwrap();
        assert_eq!(
            evaluate(&snapshot, &raw, &pin("0xabc", None)),
            CheckResult::Unavailable
        );
    }

    #[test]
    fn floating_window_wins_the_hit_over_a_tiled_window() {
        let clients = r#"[
            {"address":"0xabc","class":"editor","mapped":true,"hidden":false,"visible":true,
             "at":[2566,39],"size":[1270,1394],"workspace":{"id":3},"pinned":false,
             "floating":false,"pid":12,"focusHistoryID":1},
            {"address":"0xdef","class":"editor","mapped":true,"hidden":false,"visible":true,
             "at":[2566,39],"size":[400,300],"workspace":{"id":3},"pinned":false,
             "floating":true,"pid":12,"focusHistoryID":0}
        ]"#;
        let (snapshot, raw) =
            snapshot_from_json(MONITORS, clients, active_one(), LAYERS_CLEAR).unwrap();
        assert_eq!(
            evaluate(&snapshot, &raw, &pin("0xabc", Some((3849, 59)))),
            CheckResult::Changed
        );
    }

    #[test]
    fn top_layer_occlusion_is_a_mismatch() {
        let clients = r#"[{
            "address":"0xabc","class":"editor","mapped":true,"hidden":false,"visible":true,
            "at":[2566,39],"size":[1270,1394],"workspace":{"id":3},"pinned":false,
            "floating":false,"pid":12,"focusHistoryID":0
        }]"#;
        let layers = r#"{
            "DP-11":{"levels":{"0":[],"1":[],"2":[
                {"address":"0x1","x":2568,"y":3,"w":2544,"h":30,"namespace":"waybar"}
            ],"3":[]}}
        }"#;
        let (snapshot, raw) = snapshot_from_json(MONITORS, clients, active_one(), layers).unwrap();
        // Physical (3900, 15) on DP-11 maps into the top bar after scale.
        assert_eq!(
            evaluate(&snapshot, &raw, &pin("0xabc", Some((3900, 15)))),
            CheckResult::Changed
        );
    }

    #[test]
    fn lockscreen_and_popup_fail_closed() {
        let clients = r#"[{
            "address":"0xabc","class":"editor","mapped":true,"hidden":false,"visible":true,
            "at":[2566,39],"size":[1270,1394],"workspace":{"id":3},"pinned":false,
            "floating":false,"pid":12,"focusHistoryID":0
        }]"#;
        let lock = r#"{
            "DP-11":{"levels":{"0":[],"1":[],"2":[],"3":[
                {"address":"0x2","x":2560,"y":0,"w":2560,"h":1440,"namespace":"hyprlock"}
            ]}}
        }"#;
        let (snapshot, raw) = snapshot_from_json(MONITORS, clients, active_one(), lock).unwrap();
        assert_eq!(
            evaluate(&snapshot, &raw, &pin("0xabc", Some((3849, 59)))),
            CheckResult::Unavailable
        );
        let popup = r#"{
            "DP-11":{"levels":{"0":[],"1":[],"2":[],"3":[
                {"address":"0x3","x":2600,"y":80,"w":200,"h":120,"namespace":"gtk-layer-menu"}
            ]}}
        }"#;
        let (snapshot, raw) = snapshot_from_json(MONITORS, clients, active_one(), popup).unwrap();
        assert_eq!(
            evaluate(&snapshot, &raw, &pin("0xabc", Some((3900, 120)))),
            CheckResult::Changed
        );
    }

    #[test]
    fn partial_json_and_focus_drift_fail_closed() {
        assert!(snapshot_from_json("{}", "[]", active_one(), LAYERS_CLEAR).is_none());
        assert!(snapshot_from_json(MONITORS, "[{}]", active_one(), LAYERS_CLEAR).is_some());
        let clients = r#"[{
            "address":"0xabc","class":"editor","mapped":true,"hidden":false,"visible":true,
            "at":[2566,39],"size":[1270,1394],"workspace":{"id":3},"pinned":false,
            "floating":false,"pid":12,"focusHistoryID":0
        }]"#;
        let (snapshot, raw) =
            snapshot_from_json(MONITORS, clients, active_one(), LAYERS_CLEAR).unwrap();
        assert_eq!(
            evaluate(&snapshot, &raw, &pin("0x999", None)),
            CheckResult::Changed
        );
        assert!(serde_json::from_str::<ActiveWindow>(r#"{"address":"0xabc"}"#).is_err());
    }

    #[test]
    fn empty_special_workspace_without_id_still_parses() {
        assert!(snapshot_from_json(MONITORS, "[]", active_one(), LAYERS_CLEAR).is_some());
    }

    #[test]
    fn unused_partial_client_fixture_is_rejected_when_geometry_is_missing() {
        let _ = clients_one();
        assert!(
            snapshot_from_json(
                MONITORS,
                r#"[{"address":"0xabc","class":"editor","workspace":{"id":3}}]"#,
                active_one(),
                LAYERS_CLEAR
            )
            .is_some()
        );
        let (snapshot, raw) = snapshot_from_json(
            MONITORS,
            r#"[{"address":"0xabc","class":"editor","workspace":{"id":3}}]"#,
            active_one(),
            LAYERS_CLEAR,
        )
        .unwrap();
        assert_eq!(
            evaluate(&snapshot, &raw, &pin("0xabc", Some((3849, 59)))),
            CheckResult::Unavailable
        );
    }
}
