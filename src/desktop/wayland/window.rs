//! The active window on KWin and the one under a point. Wayland keeps both from
//! clients, but KWin runs scripts for programs in the session and lets them
//! answer over D-Bus. Read-only: nothing here focuses, moves or clicks. Needs Plasma 6.

use futures::StreamExt;
use tokio::sync::mpsc as channel;
use zbus::{Connection, DynamicType, Message, MessageStream};

use super::*;

const KWIN: &str = "org.kde.KWin";
const SCRIPTING: (&str, &str) = ("/Scripting", "org.kde.kwin.Scripting");
const REPORT: &str = "org.deskdive.Windows";
const ANSWER: Duration = Duration::from_millis(400);

/// A window in the compositor's logical coordinates.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub(super) struct Window {
    id: String,
    title: String,
    app: String,
    pid: u32,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub(super) struct Sample {
    pub active: Option<Window>,
    /// Topmost window whose frame contains the requested point. None if that
    /// is DeskDive's own HUD.
    pub hit: Option<Window>,
}

type Point = Option<(f64, f64)>;
type Request = (Point, mpsc::SyncSender<Option<Sample>>);
type Failure = Box<dyn std::error::Error + Send + Sync>;

pub(super) struct Windows(channel::UnboundedSender<Request>);

impl Windows {
    pub(super) fn start() -> Result<Self, DesktopError> {
        let (requests, mut queue) = channel::unbounded_channel::<Request>();
        std::thread::Builder::new()
            .name("deskdive-kwin-windows".into())
            .spawn(move || {
                let runtime = capture_runtime().ok()?;
                let dir = std::env::var_os("XDG_RUNTIME_DIR")?;
                runtime.block_on(async move {
                    let bus = Connection::session().await.ok()?;
                    while let Some((point, reply)) = queue.recv().await {
                        let sample = query(&bus, Path::new(&dir), point).await;
                        if let Err(error) = &sample {
                            tracing::debug!("KWin window lookup: {error}");
                        }
                        let _ = reply.send(sample.ok());
                    }
                    Some(())
                })
            })
            .map_err(|e| DesktopError::Backend(e.to_string()))?;
        Ok(Self(requests))
    }

    /// Blocking. None when KWin does not answer in time.
    pub(super) fn sample(&self, point: Point) -> Option<Sample> {
        let (reply, answer) = mpsc::sync_channel(1);
        self.0.send((point, reply)).ok()?;
        answer.recv_timeout(4 * ANSWER).ok()?
    }
}

/// Removes the file on every path out of a query.
struct Script(PathBuf);

impl Drop for Script {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

async fn call(
    bus: &Connection,
    (path, interface): (&str, &str),
    method: &str,
    body: &(impl Serialize + DynamicType),
) -> Result<Message, Failure> {
    let call = bus.call_method(Some(KWIN), path, Some(interface), method, body);
    Ok(tokio::time::timeout(ANSWER, call).await??)
}

async fn query(bus: &Connection, dir: &Path, point: Point) -> Result<Sample, Failure> {
    let client = bus.unique_name().ok_or("no bus name")?.to_string();
    let token = uuid::Uuid::new_v4().simple().to_string();
    let plugin = format!("deskdive-{token}");
    let script = Script(dir.join(format!("{plugin}.js")));
    std::fs::write(&script.0, source(&client, &token, point))?;
    let path = script.0.to_str().ok_or("invalid runtime directory")?;
    // Subscribe first. KWin can answer before run() returns.
    let mut messages = MessageStream::from(bus);
    // KWin may have registered the plugin even if its reply times out.
    // Propagate load errors inside the block so we still try to unload by name.
    let loaded = call(bus, SCRIPTING, "loadScript", &(path, plugin.as_str())).await;
    let run = async {
        let loaded = loaded?;
        let id: i32 = loaded.body().deserialize()?;
        let object = format!("/Scripting/Script{id}");
        call(bus, (&object, "org.kde.kwin.Script"), "run", &()).await?;
        while let Some(message) = messages.next().await {
            let message = message?;
            let header = message.header();
            // Only KWin may answer, and only this question.
            if header.interface().is_none_or(|i| i.as_str() != REPORT)
                || header.sender() != loaded.header().sender()
            {
                continue;
            }
            let (answered, sample): (String, String) = message.body().deserialize()?;
            if answered == token {
                return Ok(serde_json::from_str(&sample)?);
            }
        }
        Err("session bus closed".into())
    };
    let result = tokio::time::timeout(ANSWER, run).await;
    let _ = call(bus, SCRIPTING, "unloadScript", &(plugin.as_str(),)).await;
    result.unwrap_or_else(|_| Err("no answer".into()))
}

fn source(client: &str, token: &str, point: Point) -> String {
    let point = point.map_or("null".into(), |(x, y)| format!("{{ x: {x}, y: {y} }}"));
    let own = std::process::id();
    format!(
        r#"const point = {point};
const describe = w => w ? {{
    id: String(w.internalId), title: String(w.caption), app: String(w.resourceClass),
    pid: Math.max(0, w.pid), x: w.frameGeometry.x, y: w.frameGeometry.y,
    width: w.frameGeometry.width, height: w.frameGeometry.height
}} : null;
const shown = w => !w.minimized && !w.hidden && !w.deleted
    && (w.onAllDesktops || w.desktops.includes(workspace.currentDesktop));
const under = (g, p) => p.x >= g.x && p.x < g.x + g.width && p.y >= g.y && p.y < g.y + g.height;
// The HUD canvas covers a whole output and lets every click through.
const canvas = w => w.pid === {own}
    && w.frameGeometry.width >= w.output.geometry.width
    && w.frameGeometry.height >= w.output.geometry.height;
let active = workspace.activeWindow;
let hit = null;
const stack = workspace.stackingOrder;
for (let i = stack.length - 1; i >= 0; i--) {{
    const w = stack[i];
    if (!shown(w)) continue;
    if (point && !hit && !canvas(w) && under(w.frameGeometry, point)) hit = w;
    // With every window closed or minimized, the desktop itself is in front.
    if (!active && w.desktopWindow) active = w;
}}
if (hit && hit.pid === {own}) hit = null;
callDBus("{client}", "/", "{REPORT}", "Report", "{token}",
    JSON.stringify({{ active: describe(active), hit: describe(hit) }}));
"#
    )
}

impl Window {
    pub(super) fn identity(&self) -> WindowIdentity {
        WindowIdentity {
            id: self.id.clone(),
            app: Some(self.app.clone()).filter(|app| !app.is_empty()),
            process_id: (self.pid != 0).then_some(self.pid),
            lifetime: None,
        }
    }

    /// Bounds cover the visible part on the monitor that holds the centre.
    pub(super) fn info(self, monitors: &[WaylandMonitor]) -> WindowInfo {
        let bounds = monitors.iter().find_map(|m| {
            let (b, l) = (m.info.bounds, m.logical);
            let axis =
                |start: f64, length: f64, (from, units): (i32, u32), (at, px): (i32, u32)| {
                    let (from, units) = (f64::from(from), f64::from(units));
                    if !(from..from + units).contains(&(start + length / 2.)) {
                        return None;
                    }
                    let edge =
                        |v: f64| ((v - from).clamp(0., units) / units * f64::from(px)).round();
                    let (near, far) = (edge(start), edge(start + length));
                    (far > near).then_some((at + near as i32, (far - near) as u32))
                };
            let (x, width) = axis(self.x, self.width, (l.x, l.width), (b.x, b.width))?;
            let (y, height) = axis(self.y, self.height, (l.y, l.height), (b.y, b.height))?;
            Some(Rect {
                x,
                y,
                width,
                height,
            })
        });
        WindowInfo {
            id: self.id,
            title: self.title,
            app: Some(self.app).filter(|app| !app.is_empty()),
            editable: None,
            bounds,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(json: &str) -> Window {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn lookups_convert_between_capture_pixels_and_the_logical_layout() {
        let output = |name: &str, x, scale: f64| LogicalOutput {
            name: name.into(),
            logical: Rect {
                x,
                y: 0,
                width: 1000,
                height: 500,
            },
            native: ((1000. * scale) as u32, (500. * scale) as u32),
            scale,
        };
        let monitors = place_monitors(vec![output("A", 0, 1.), output("B", 1000, 2.)]).unwrap();
        let second = monitors[1].info.bounds.x;
        assert_eq!(logical_point(&monitors, (0, 0)), Some((0.5, 0.5)));
        let point = logical_point(&monitors, (second + 200, 201));
        assert_eq!(point, Some((1100.25, 100.75)));
        assert_eq!(logical_point(&monitors, (-1, 0)), None);
        let bounds = |x: i32, width: u32| {
            let window = window(&format!(
                r#"{{"id":"1","title":"","app":"","pid":0,"x":{x},"y":100,"width":{width},"height":100}}"#
            ));
            assert_eq!(window.identity().process_id, None);
            let bounds = window.info(&monitors).bounds;
            bounds.map(|b| (b.x, b.y, b.width, b.height))
        };
        // Clipped to the monitor that holds the window's centre.
        assert_eq!(bounds(-50, 200), Some((0, 100, 150, 100)));
        assert_eq!(bounds(1100, 200), Some((second + 200, 200, 400, 200)));
        assert_eq!(bounds(9000, 10), None);
    }

    #[cfg(feature = "tray")] // zbus/service
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn only_kwins_answer_to_this_query_counts_and_nothing_stays_loaded() {
        use tokio::io::{AsyncBufReadExt, BufReader};
        use zbus::{connection::Builder, object_server::SignalEmitter};

        const FORGED: &str = r#"{"active":null,"hit":null}"#;
        const WINDOW: &str = r#"{"id":"{1}","title":"Notes","app":"org.kde.kwrite","pid":42,
            "x":1,"y":2,"width":3,"height":4}"#;

        #[derive(Clone)]
        struct KWin(Arc<Mutex<(String, Vec<String>)>>, bool);

        #[zbus::interface(name = "org.kde.kwin.Scripting")]
        impl KWin {
            #[zbus(name = "loadScript")]
            async fn load_script(&self, path: &str, plugin: &str) -> i32 {
                let source = std::fs::read_to_string(path).unwrap();
                *self.0.lock().unwrap() = (source, vec![plugin.into()]);
                if self.1 {
                    // KWin registered the script but the caller never saw the ID in time.
                    tokio::time::sleep(ANSWER + Duration::from_millis(100)).await;
                }
                7
            }
            #[zbus(name = "unloadScript")]
            fn unload_script(&self, plugin: &str) {
                self.0.lock().unwrap().1.retain(|p| p != plugin);
            }
        }

        struct Runner(KWin, Connection, bool);

        #[zbus::interface(name = "org.kde.kwin.Script")]
        impl Runner {
            #[zbus(name = "run")]
            async fn run(&self, #[zbus(signal_emitter)] kwin: SignalEmitter<'_>) {
                let source = self.0.0.lock().unwrap().0.clone();
                let call = source.rsplit_once("callDBus(").unwrap().1;
                let quoted: Vec<_> = call.split('"').collect();
                let (client, token) = (quoted[1], quoted[9]);
                let report = async |bus: &Connection, token: &str, body: &str| {
                    let message = Message::method_call("/", "Report")
                        .destination(client)
                        .interface(REPORT)
                        .build(&(token, body))
                        .unwrap();
                    bus.send(&message).await.unwrap();
                };
                // Another program knows the token, KWin answers an old question.
                report(&self.1, token, FORGED).await;
                report(kwin.connection(), "stale", FORGED).await;
                if self.2 {
                    let answer = format!(r#"{{"active":{WINDOW},"hit":null}}"#);
                    report(kwin.connection(), token, &answer).await;
                }
            }
        }

        let mut daemon = match tokio::process::Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
        {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            child => child.unwrap(),
        };
        let mut address = String::new();
        let mut stdout = BufReader::new(daemon.stdout.take().unwrap());
        stdout.read_line(&mut address).await.unwrap();
        let connect = async || Builder::address(address.trim()).build().await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        for (answers, slow_load) in [(true, false), (false, false), (false, true)] {
            let kwin = KWin(Default::default(), slow_load);
            let runner = Runner(kwin.clone(), connect().await, answers);
            let service = Builder::address(address.trim())
                .serve_at("/Scripting", kwin.clone())
                .serve_at("/Scripting/Script7", runner)
                .name(KWIN)
                .build()
                .await
                .unwrap();
            let sample = query(&connect().await, dir.path(), Some((5., 6.))).await;
            let active = Some(window(WINDOW));
            assert_eq!(sample.ok(), answers.then_some(Sample { active, hit: None }));
            let (source, loaded) = kwin.0.lock().unwrap().clone();
            assert!(source.starts_with("const point = { x: 5, y: 6 };"));
            assert!(loaded.is_empty(), "slow_load={slow_load}");
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
            service.close().await.unwrap();
        }
    }
}
