//! The same admission, coordinate and process-boundary code runs on Linux CI.
//! The Vision framework call itself requires a macOS build.
#![cfg(unix)]

use deskdive::{
    control::{ControlConfig, EntryEvidenceRef, start_control},
    desktop::{
        self, DesktopError, EntryEvidence, EntryReason, EntrySource, EntryState, FakeDesktop,
        ObservationViewport, Rect, SemanticSnapshot, WindowIdentity, WindowInfo,
        semantic::{SemanticNode, SemanticProvider, SnapshotLimits},
    },
    host::{
        self, ClientId, ExternalHost, ExternalReply, ExternalRequest, HostCapabilities,
        HostObservation, LocalHost, ObservationAccess, ObserveResult,
    },
    models::routing::{RoutingConfig, build_models},
    overlay::FakeOverlay,
    surface::{self, SurfaceBindingRef, SurfaceKind},
};
use futures::future::BoxFuture;
use serde_json::json;
use std::{sync::Arc, time::Duration};
use tokio::{sync::RwLock, time::Instant};

#[path = "../src/desktop/semantic/ocr.rs"]
pub mod ocr;

const ROI: Rect = Rect {
    x: -170,
    y: 10,
    width: 80,
    height: 40,
};
const BOUNDS: Rect = Rect {
    x: -200,
    y: 0,
    width: 160,
    height: 80,
};

fn target() -> WindowIdentity {
    WindowIdentity {
        id: "91".into(),
        app: Some("org.example.Desk".into()),
        process_id: Some(42),
        lifetime: None,
    }
}

struct Sparse;

impl SemanticProvider for Sparse {
    fn snapshot<'a>(
        &'a self,
        binding: SurfaceBindingRef,
        topology_revision: u64,
        _: &'a [String],
        _: SnapshotLimits,
    ) -> BoxFuture<'a, Result<SemanticSnapshot, DesktopError>> {
        Box::pin(async move {
            Ok(SemanticSnapshot {
                binding,
                topology_revision,
                window: target(),
                sampled_mono_us: 10,
                nodes: vec![],
                truncated: false,
            })
        })
    }

    fn focused_entry(&self) -> BoxFuture<'_, Result<EntryEvidence, DesktopError>> {
        Box::pin(async {
            Ok(EntryEvidence {
                window: Some(target()),
                sample: EntryEvidenceRef {
                    sampled_mono_us: 10,
                    source: EntrySource::Ax,
                    state: EntryState::Clear,
                    reason: None,
                },
            })
        })
    }
}

struct Fixture {
    host: LocalHost,
    desktop: Arc<FakeDesktop>,
    caps: HostCapabilities,
    access: ObservationAccess,
    frame: HostObservation,
    viewport: ObservationViewport,
}

async fn start() -> (LocalHost, Arc<FakeDesktop>, HostCapabilities) {
    let desktop = Arc::new(
        FakeDesktop::with_monitors(vec![desktop::MonitorInfo {
            id: "left".into(),
            bounds: BOUNDS,
            scale_factor: 2.,
            primary: true,
            work_area: None,
        }])
        .unwrap(),
    );
    desktop.set_active_window(Some(WindowInfo {
        id: target().id,
        app: target().app,
        title: String::new(),
        editable: None,
        bounds: Some(BOUNDS),
    }));
    let control = start_control(
        ControlConfig::default(),
        desktop.clone(),
        Arc::new(FakeOverlay::new()),
        None,
        build_models(&RoutingConfig::default()).unwrap(),
    )
    .await
    .unwrap();
    let host = LocalHost::new(control).with_semantic_provider(Arc::new(Sparse));
    let ExternalReply::Registered(caps) =
        host.request(ExternalRequest::RegisterClient).await.unwrap()
    else {
        panic!("registration")
    };
    (host, desktop, caps)
}

fn observe(client: ClientId, since: Option<u64>) -> ExternalRequest {
    ExternalRequest::Observe {
        client,
        include_image: true,
        monitor_id: None,
        roi: Some(ROI),
        max_size: Some((40, 20)),
        since_observation_id: since,
    }
}

impl Fixture {
    async fn new() -> Self {
        let (host, desktop, caps) = start().await;
        let client = caps.client_scope;
        let ExternalReply::Image {
            result: ObserveResult::Full(frame),
            viewport,
        } = host.request(observe(client, None)).await.unwrap()
        else {
            panic!("complete image")
        };
        let access = host.control().observation_access(client).await.unwrap();
        Self {
            host,
            desktop,
            caps,
            access,
            frame,
            viewport,
        }
    }

    fn image(&self) -> ocr::Image<'_> {
        ocr::Image {
            client: self.caps.client_scope,
            instance_id: self.caps.instance_id,
            access: &self.access,
            viewport: &self.viewport,
            frame: &self.frame,
            roi: ROI,
            crop: Rect {
                x: 30,
                y: 10,
                width: 80,
                height: 40,
            },
            captured_at: self.access.clock_origin,
        }
    }
}

#[tokio::test]
async fn semantic_only_sparse_read_has_zero_pixels_no_image_id_and_no_ocr() {
    let (host, desktop, caps) = start().await;
    let reply = host
        .request(ExternalRequest::Observe {
            client: caps.client_scope,
            include_image: false,
            monitor_id: None,
            roi: None,
            max_size: None,
            since_observation_id: None,
        })
        .await
        .unwrap();
    assert!(matches!(reply, ExternalReply::Semantic(_)));
    let json = serde_json::to_string(&reply).unwrap();
    for field in ["image", "observation_id", "ocr"] {
        assert!(!json.contains(field));
    }
    assert!(desktop.observation_metadata().is_empty());
    assert_eq!(host.jpeg_encodes(), 0);
    host.control().stop().await.unwrap();
}

#[tokio::test]
async fn recognition_is_bound_to_the_one_delivered_crop_and_registered_recipient() {
    let f = Fixture::new().await;
    let image = f.image();
    assert!(image.matches(&f.caps, &f.access));
    assert_eq!(
        f.viewport.crop,
        Rect {
            x: 30,
            y: 10,
            width: 80,
            height: 40
        }
    );
    assert_eq!(f.viewport.delivered_raster, (40, 20));
    let jpeg = image::load_from_memory(&f.frame.image).unwrap();
    assert_eq!((jpeg.width(), jpeg.height()), f.viewport.delivered_raster);
    assert_eq!(f.desktop.observation_metadata().len(), 1);
    assert_eq!(f.host.jpeg_encodes(), 1);
    let client = f.caps.client_scope;
    let ExternalReply::Registered(other) = f
        .host
        .request(ExternalRequest::RegisterClient)
        .await
        .unwrap()
    else {
        panic!("other client")
    };
    assert!(!image.matches(&other, &f.access));
    assert!(
        f.host
            .request(ExternalRequest::Crop {
                client: other.client_scope,
                source: f.viewport.source,
                roi: ROI,
                max_size: None,
            })
            .await
            .is_err()
    );
    assert_eq!(f.desktop.observation_metadata().len(), 1);
    let unchanged = f
        .host
        .request(observe(client, Some(f.frame.observation_id)))
        .await
        .unwrap();
    assert!(matches!(
        unchanged,
        ExternalReply::Image {
            result: ObserveResult::Unchanged { .. },
            ..
        }
    ));
    assert!(!serde_json::to_string(&unchanged).unwrap().contains("ocr"));
    assert_eq!(f.host.jpeg_encodes(), 1);
    f.host.control().stop().await.unwrap();
}

#[tokio::test]
async fn wrong_scope_exclusion_retirement_or_unrelated_pixels_fail_closed() {
    let mut f = Fixture::new().await;
    let mut caps = f.caps.clone();
    caps.instance_id = uuid::Uuid::new_v4();
    assert!(!f.image().matches(&caps, &f.access));
    for change in 0..7 {
        let mut current = f.access.clone();
        match change {
            0 => current.generation_id += 1,
            1 => current.session_id.push('x'),
            2 => current.binding.reference.surface_id += 1,
            3 => current.binding.reference.binding_generation += 1,
            4 => current.topology_revision += 1,
            5 => current.excluded_apps.push("unrelated".into()),
            _ => current.binding.kind = SurfaceKind::ExternalCapture,
        }
        assert!(!f.image().matches(&f.caps, &current));
    }
    f.access.excluded_apps.push("org.example.Other".into());
    assert!(!f.image().matches(&f.caps, &f.access));
    f.access.excluded_apps.clear();
    f.viewport.crop.x += 1;
    assert!(!f.image().matches(&f.caps, &f.access));
    f.viewport.crop.x -= 1;
    f.frame.observation_id += 1;
    assert!(!f.image().matches(&f.caps, &f.access));
    f.frame.observation_id -= 1;
    f.frame.image.clear();
    assert!(!f.image().matches(&f.caps, &f.access));
    let client = f.caps.client_scope;
    f.host
        .request(ExternalRequest::RetireClient { client })
        .await
        .unwrap();
    assert!(f.host.control().observation_access(client).await.is_err());
    f.host.control().stop().await.unwrap();
}

#[tokio::test]
async fn sparse_controls_require_fresh_clear_ax_and_the_verified_foreground() {
    let f = Fixture::new().await;
    let image = f.image();
    let entry = Sparse.focused_entry().await.unwrap();
    let mut snapshot = Sparse
        .snapshot(
            f.access.binding.reference,
            f.access.topology_revision,
            &[],
            SnapshotLimits {
                nodes: 32,
                depth: 5,
                string_bytes: 128,
                timeout: ocr::BUDGET,
            },
        )
        .await
        .unwrap();
    assert!(image.eligible(&snapshot, &entry));
    for state in [
        EntryState::UnknownFocus,
        EntryState::Unavailable,
        EntryState::Protected,
    ] {
        let mut failed = entry.clone();
        failed.sample.state = state;
        assert!(!image.eligible(&snapshot, &failed));
    }
    for change in 0..5 {
        let mut failed = entry.clone();
        match change {
            0 => failed.window = None,
            1 => failed.window.as_mut().unwrap().id.push('x'),
            2 => failed.window.as_mut().unwrap().process_id = Some(99),
            3 => failed.sample.source = EntrySource::Uia,
            _ => failed.sample.reason = Some(EntryReason::AccessDenied),
        }
        assert!(!image.eligible(&snapshot, &failed));
    }
    snapshot.binding.binding_generation += 1;
    assert!(!image.eligible(&snapshot, &entry));
    snapshot.binding.binding_generation -= 1;
    let mut later = f.image();
    later.captured_at += Duration::from_micros(11);
    assert!(!later.eligible(&snapshot, &entry));
    for id in 0..4 {
        snapshot.nodes.push(SemanticNode {
            id,
            role: "AXButton".into(),
            name: Some("Save".into()),
            bounds: Some(ROI),
            protected: false,
            parent: None,
        });
        assert_eq!(image.eligible(&snapshot, &entry), id < 3);
    }
    for change in 0..4 {
        let mut partial = snapshot.clone();
        let node = &mut partial.nodes[3];
        match change {
            0 => node.name = Some("  ".into()),
            1 => node.protected = true,
            2 => node.bounds = None,
            _ => node.bounds = Some(Rect { x: -80, ..ROI }),
        }
        assert!(image.eligible(&partial, &entry));
    }
    // No helper entry point was registered in the test executable.
    assert!(
        ocr::recognize(&image, Instant::now() + ocr::BUDGET, Arc::default())
            .await
            .is_none()
    );
    f.host.control().stop().await.unwrap();
}

#[test]
fn normalized_vision_rows_are_bounded_top_left_pixels_with_no_semantic_authority() {
    let row = json!({"text":"Zürich", "bounds":[0.25,0.5,0.25,0.25]});
    let reply = json!({"width":40,"height":20,"rows":vec![row;61],"truncated":false});
    let bytes = serde_json::to_vec(&reply).unwrap();
    let rows = ocr::Ocr::decode(&bytes, (40, 20)).unwrap();
    assert!(!format!("{rows:?}").contains("Zürich"));
    let data = json!({"ocr":rows});
    assert_eq!(data["ocr"]["source"], "ocr");
    assert_eq!(data["ocr"]["truncated"], true);
    let rows = data["ocr"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 60);
    assert_eq!(
        rows[0],
        json!({"text":"Zürich","bounds":{"x":10,"y":5,"width":10,"height":5}})
    );
    assert!(ocr::Ocr::decode(&bytes, (20, 40)).is_none());
    for bounds in [[-1., 0., 1., 1.], [0., 0., 0., 1.], [0.9, 0., 1., 1.]] {
        let invalid =
            json!({"width":40,"height":20,"rows":[{"text":"a","bounds":bounds}],"truncated":false});
        assert!(ocr::Ocr::decode(&serde_json::to_vec(&invalid).unwrap(), (40, 20)).is_none());
    }
}

#[cfg(target_os = "macos")]
#[test]
fn macos_vision_row_encoder_filters_noisy_observations_and_clamps_bounds() {
    use std::ffi::{CString, c_char};

    #[repr(C)]
    struct DDVisionRow {
        text: *const c_char,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    }

    unsafe extern "C" {
        fn dd_vision_encode_rows(
            width: usize,
            height: usize,
            items: *const DDVisionRow,
            count: usize,
            output: *mut u8,
            capacity: usize,
        ) -> usize;
    }

    let encode = |specs: &[(String, [f64; 4])]| -> serde_json::Value {
        let texts: Vec<CString> = specs
            .iter()
            .map(|(text, _)| CString::new(text.as_str()).unwrap())
            .collect();
        let rows: Vec<DDVisionRow> = texts
            .iter()
            .zip(specs)
            .map(|(text, (_, [x, y, width, height]))| DDVisionRow {
                text: text.as_ptr(),
                x: *x,
                y: *y,
                width: *width,
                height: *height,
            })
            .collect();
        let mut buf = vec![0u8; 64 * 1024];
        let len = unsafe {
            dd_vision_encode_rows(
                400,
                200,
                rows.as_ptr(),
                rows.len(),
                buf.as_mut_ptr(),
                buf.len(),
            )
        };
        assert!(len > 0 && len <= buf.len());
        let decoded = ocr::Ocr::decode(&buf[..len], (400, 200))
            .expect("encoded macOS Vision rows must satisfy Ocr::decode");
        json!(decoded)
    };

    // Whitespace-only, control-char, NaN, and out-of-bounds observations must not poison valid rows.
    let mixed = encode(&[
        ("   ".into(), [0.1, 0.1, 0.2, 0.2]),
        ("bad\ttext".into(), [0.1, 0.1, 0.2, 0.2]),
        ("bad\nline".into(), [0.1, 0.1, 0.2, 0.2]),
        ("outside".into(), [1.5, 0.0, 0.2, 0.2]),
        ("nan".into(), [f64::NAN, 0.0, 0.2, 0.2]),
        ("Save".into(), [0.25, 0.5, 0.25, 0.25]),
        ("Edge".into(), [5.551_115_123_125_783e-17, 0.0, 1.0, 1.0]),
    ]);
    assert_eq!(mixed["truncated"], false);
    assert_eq!(mixed["rows"].as_array().unwrap().len(), 2);
    assert_eq!(mixed["rows"][0]["text"], "Save");
    assert_eq!(mixed["rows"][1]["text"], "Edge");

    // Trailing invalid observations after 60 valid rows must not set truncated = true.
    let mut exact: Vec<(String, [f64; 4])> = (0..60)
        .map(|i| (format!("row-{i}"), [0.1, 0.1, 0.2, 0.2]))
        .collect();
    exact.push(("   ".into(), [0.1, 0.1, 0.2, 0.2]));
    exact.push(("out".into(), [2.0, 2.0, 0.1, 0.1]));
    let not_truncated = encode(&exact);
    assert_eq!(not_truncated["rows"].as_array().unwrap().len(), 60);
    assert_eq!(not_truncated["truncated"], false);

    // A 61st valid observation sets truncated = true.
    exact.push(("row-60".into(), [0.1, 0.1, 0.2, 0.2]));
    let truncated = encode(&exact);
    assert_eq!(truncated["rows"].as_array().unwrap().len(), 60);
    assert_eq!(truncated["truncated"], true);
}

#[tokio::test]
async fn supervisor_reaps_crash_timeout_and_cancelled_helper_before_handoff() {
    use tokio::process::Command;
    let gate = Arc::new(RwLock::new(()));
    let run = |script: &str, budget| {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        ocr::supervise(
            command,
            b"one\nimage",
            Instant::now() + budget,
            gate.clone(),
        )
    };
    assert_eq!(ocr::BUDGET, Duration::from_millis(300));
    assert_eq!(run("cat", ocr::BUDGET).await.unwrap(), b"one\nimage");
    assert!(run("printf prefix; exit 7", ocr::BUDGET).await.is_none());
    assert!(
        run("sleep 2; printf late", Duration::from_millis(25))
            .await
            .is_none()
    );
    let mut pending = Box::pin(run("sleep 2", ocr::BUDGET));
    assert!(futures::poll!(&mut pending).is_pending());
    assert!(gate.try_write().is_err());
    drop(pending);
    drop(
        tokio::time::timeout(ocr::BUDGET, gate.write())
            .await
            .unwrap(),
    );
    let _retired = gate.write().await;
    assert!(run("cat", ocr::BUDGET).await.is_none());
}

#[cfg(target_os = "macos")]
#[tokio::test]
#[ignore = "requires the integrated macOS Vision helper on macOS"]
async fn same_binary_vision_worker_accepts_a_clean_jpeg_in_budget() {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_deskdive"));
    command.arg("--deskdive-vision-helper");
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
        .encode_image(&image::RgbImage::new(640, 480))
        .unwrap();
    let start = Instant::now();
    let output = ocr::supervise(command, &jpeg, start + ocr::BUDGET, Arc::default())
        .await
        .unwrap();
    let rows = ocr::Ocr::decode(&output, (640, 480)).unwrap();
    assert!(start.elapsed() < ocr::BUDGET);
    assert_eq!(
        json!(rows),
        json!({"source":"ocr", "rows":[], "truncated":false})
    );
}

#[tokio::test]
async fn only_owner_authorized_clean_client_replies_can_reach_vision() {
    // The recipient is fixed by Owner::delivered. This path never accepts a
    // caller-provided FrameDelivery, including a Frame Tap or a review image.
    let owner = include_str!("../src/control/owner/external.rs");
    let delivery = owner
        .split_once("fn delivered(")
        .unwrap()
        .1
        .split_once("fn publish_semantic(")
        .unwrap()
        .0;
    assert!(delivery.contains("blocked(self.status.state)"));
    assert!(delivery.contains("recipient: FrameRecipient::Client(client)"));
    assert!(delivery.contains("view: FrameView::Clean,"));
    assert!(!delivery.contains("FrameRecipient::FrameTap"));
    let blocked = include_str!("../src/control/mod.rs")
        .split_once("fn blocked(")
        .unwrap()
        .1
        .split_once('}')
        .unwrap()
        .0;
    assert!(blocked.contains("SessionState::Reviewing"));
    let host_source = include_str!("../src/host/observation.rs");
    let image = host_source
        .split_once("async fn image(")
        .unwrap()
        .1
        .split_once("async fn recognize(")
        .unwrap()
        .0;
    let (_, authorized) = image.split_once(".delivered_view(").unwrap();
    let (_, full) = authorized.split_once("ObserveResult::Full(frame)").unwrap();
    assert!(full.contains("self.recognize(control, &image)"));
    assert!(full.contains("attach(frame, rows)"));
    let native = include_str!("../src/desktop/semantic/ocr_macos.m");
    assert!(native.contains("VNRequestTextRecognitionLevelFast"));
    assert!(native.contains("usesLanguageCorrection = NO"));
    assert!(!native.contains("ScreenCaptureKit"));
    let (host, desktop, caps) = start().await;
    host.control().pause().await.unwrap();
    assert!(
        host.request(observe(caps.client_scope, None))
            .await
            .is_err()
    );
    assert!(desktop.observation_metadata().is_empty());
    assert_eq!(host.jpeg_encodes(), 0);
    host.control().stop().await.unwrap();
}
