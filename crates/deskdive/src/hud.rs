//! Main-thread isolated HUD overlay (`winit 0.30.13`) + `tray-icon 0.29.0` (`ksni` on Linux)
//! + `cosmic-text 0.19` label rasterization over `deskdive-platform::overlay::rasterize_overlay_shapes`.
//!
//! Headless runs (`--observation-json` or no `--hud` or no display server) skip `winit` and
//! `tray-icon` initialization completely.

use crate::cli::{Cli, Commands};
use cosmic_text::{Attrs, Buffer, Color as CosmicColor, FontSystem, Metrics, Shaping, SwashCache};
use deskdive_adapters::OverlayRenderReceipt;
use deskdive_core::{Cancel, OverlayShape, ViewportTransform};
use deskdive_platform::overlay::{
    NativeOverlayTarget, OverlayPresenter, TRAY_ICON_HEIGHT, TRAY_ICON_WIDTH,
    compile_time_tray_icon_rgba, rasterize_overlay_shapes,
};
use std::io::IsTerminal;
use std::process::ExitCode;
#[cfg(target_os = "linux")]
use std::sync::Arc;
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;
use std::time::Duration;
use tray_icon::{Icon as TrayRgbaIcon, TrayIcon, TrayIconBuilder};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{Icon as WindowRgbaIcon, Window, WindowId, WindowLevel};

pub enum HudCommand {
    Render {
        transform: ViewportTransform,
        shapes: Vec<OverlayShape>,
        ack: tokio::sync::oneshot::Sender<OverlayRenderReceipt>,
    },
    #[cfg(target_os = "linux")]
    AcquireCaptureHide {
        id: u64,
        ack: SyncSender<Result<(), String>>,
    },
    #[cfg(target_os = "linux")]
    ReleaseCaptureHide {
        id: u64,
    },
    Clear,
    Shutdown,
}

#[derive(Clone)]
pub struct HudHandle {
    proxy: Option<EventLoopProxy<HudCommand>>,
    unsupported_reason: Option<String>,
    #[cfg(target_os = "linux")]
    next_hide_id: Arc<AtomicU64>,
}

impl HudHandle {
    pub fn headless() -> Self {
        Self {
            proxy: None,
            unsupported_reason: None,
            #[cfg(target_os = "linux")]
            next_hide_id: Arc::new(AtomicU64::new(1)),
        }
    }

    #[cfg(target_os = "linux")]
    pub fn unsupported(reason: impl Into<String>) -> Self {
        Self {
            proxy: None,
            unsupported_reason: Some(reason.into()),
            next_hide_id: Arc::new(AtomicU64::new(1)),
        }
    }

    #[cfg(target_os = "linux")]
    pub fn is_live(&self) -> bool {
        self.proxy.is_some()
    }

    fn send_render(
        &self,
        transform: ViewportTransform,
        shapes: Vec<OverlayShape>,
    ) -> Result<tokio::sync::oneshot::Receiver<OverlayRenderReceipt>, OverlayRenderReceipt> {
        let Some(proxy) = &self.proxy else {
            return Err(OverlayRenderReceipt {
                presented: false,
                error: if shapes.is_empty() {
                    None
                } else {
                    self.unsupported_reason.clone()
                },
            });
        };
        let (tx, rx) = tokio::sync::oneshot::channel();
        if proxy
            .send_event(HudCommand::Render {
                transform,
                shapes,
                ack: tx,
            })
            .is_err()
        {
            return Err(OverlayRenderReceipt {
                presented: false,
                error: Some("HUD event loop closed".into()),
            });
        }
        Ok(rx)
    }

    pub fn render_shapes_blocking(
        &self,
        transform: ViewportTransform,
        shapes: Vec<OverlayShape>,
    ) -> OverlayRenderReceipt {
        let mut rx = match self.send_render(transform, shapes) {
            Ok(rx) => rx,
            Err(r) => return r,
        };
        let deadline = std::time::Instant::now() + Duration::from_millis(500);
        loop {
            match rx.try_recv() {
                Ok(r) => return r,
                Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                    return OverlayRenderReceipt {
                        presented: false,
                        error: Some("HUD event loop closed".into()),
                    };
                }
                Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {
                    if std::time::Instant::now() >= deadline {
                        return OverlayRenderReceipt {
                            presented: false,
                            error: Some("HUD present timed out".into()),
                        };
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }

    pub async fn render_shapes_async(
        &self,
        transform: ViewportTransform,
        shapes: Vec<OverlayShape>,
        cancel: &Cancel,
    ) -> OverlayRenderReceipt {
        if cancel.is_cancelled() {
            return OverlayRenderReceipt {
                presented: false,
                error: Some("HUD present cancelled".into()),
            };
        }
        let rx = match self.send_render(transform, shapes) {
            Ok(rx) => rx,
            Err(r) => return r,
        };
        tokio::select! {
            biased;
            _ = cancel.cancelled() => OverlayRenderReceipt {
                presented: false,
                error: Some("HUD present cancelled".into()),
            },
            res = tokio::time::timeout(Duration::from_millis(500), rx) => match res {
                Ok(Ok(r)) => r,
                Ok(Err(_)) => OverlayRenderReceipt {
                    presented: false,
                    error: Some("HUD event loop closed".into()),
                },
                Err(_) => OverlayRenderReceipt {
                    presented: false,
                    error: Some("HUD present timed out".into()),
                },
            },
        }
    }

    #[cfg(target_os = "linux")]
    pub fn acquire_capture_hide(&self) -> Result<u64, String> {
        let Some(proxy) = &self.proxy else {
            return Err("HUD event loop closed".into());
        };
        let id = self.next_hide_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        proxy
            .send_event(HudCommand::AcquireCaptureHide { id, ack: tx })
            .map_err(|_| "HUD event loop closed".to_string())?;
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(Ok(())) => Ok(id),
            Ok(Err(e)) => Err(e),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                let _ = proxy.send_event(HudCommand::ReleaseCaptureHide { id });
                Err("HUD capture hide timed out".into())
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                Err("HUD event loop closed".into())
            }
        }
    }

    #[cfg(target_os = "linux")]
    pub fn release_capture_hide(&self, id: u64) {
        if let Some(proxy) = &self.proxy {
            let _ = proxy.send_event(HudCommand::ReleaseCaptureHide { id });
        }
    }

    pub fn clear(&self) {
        if let Some(proxy) = &self.proxy {
            let _ = proxy.send_event(HudCommand::Clear);
        }
    }
}

/// Rasterizes overlay shapes (`tiny-skia`) and text labels (`cosmic-text`) into RGBA8 bytes.
pub fn rasterize_hud_overlay(
    width: u32,
    height: u32,
    origin_x: i32,
    origin_y: i32,
    shapes: &[OverlayShape],
) -> Option<Vec<u8>> {
    let w = width.max(1);
    let h = height.max(1);
    let mut pixmap = rasterize_overlay_shapes(w, h, origin_x, origin_y, shapes)?;
    let has_labels = shapes
        .iter()
        .any(|s| matches!(s, OverlayShape::Label { .. }));
    if has_labels {
        let mut font_system = FontSystem::new();
        let mut swash_cache = SwashCache::new();
        let metrics = Metrics::new(14.0, 20.0);
        let attrs = Attrs::new();
        let text_color = CosmicColor::rgb(0xF8, 0xFA, 0xFC);
        let data = pixmap.data_mut();
        for shape in shapes {
            if let OverlayShape::Label { at, text } = shape {
                let base_x = ((at.x as f32) * (w as f32)).round() as i32 + 8;
                let base_y = ((at.y as f32) * (h as f32)).round() as i32 + 3;
                let mut buffer = Buffer::new(&mut font_system, metrics);
                {
                    let mut borrowed = buffer.borrow_with(&mut font_system);
                    borrowed.set_size(Some(304.0), Some(22.0));
                    borrowed.set_text(text, &attrs, Shaping::Basic, None);
                    borrowed.draw(&mut swash_cache, text_color, |gx, gy, gw, gh, color| {
                        let px_x = base_x + gx;
                        let px_y = base_y + gy;
                        if px_x < 0 || px_y < 0 || gw == 0 || gh == 0 {
                            return;
                        }
                        let a = f32::from(color.a()) / 255.0;
                        if a <= 0.0 {
                            return;
                        }
                        for dy in 0..(gh as i32) {
                            let yy = px_y + dy;
                            if yy < 0 || yy >= h as i32 {
                                continue;
                            }
                            for dx in 0..(gw as i32) {
                                let xx = px_x + dx;
                                if xx < 0 || xx >= w as i32 {
                                    continue;
                                }
                                let idx = ((yy as usize) * (w as usize) + (xx as usize)) * 4;
                                if idx + 3 < data.len() {
                                    let inv = 1.0 - a;
                                    let out_a = (a * 255.0 + f32::from(data[idx + 3]) * inv)
                                        .round()
                                        .clamp(0.0, 255.0)
                                        as u8;
                                    let r = (f32::from(color.r()) * a + f32::from(data[idx]) * inv)
                                        .round()
                                        .clamp(0.0, f32::from(out_a))
                                        as u8;
                                    let g = (f32::from(color.g()) * a
                                        + f32::from(data[idx + 1]) * inv)
                                        .round()
                                        .clamp(0.0, f32::from(out_a))
                                        as u8;
                                    let b = (f32::from(color.b()) * a
                                        + f32::from(data[idx + 2]) * inv)
                                        .round()
                                        .clamp(0.0, f32::from(out_a))
                                        as u8;
                                    data[idx] = r;
                                    data[idx + 1] = g;
                                    data[idx + 2] = b;
                                    data[idx + 3] = out_a;
                                }
                            }
                        }
                    });
                }
            }
        }
    }
    Some(pixmap.take())
}

pub fn has_graphical_display() -> bool {
    #[cfg(target_os = "linux")]
    {
        std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
            || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

fn cli_supports_live_hud(cli: &Cli) -> bool {
    let (supports_hud, has_fixture) = match &cli.command {
        Some(Commands::Run(run)) => (true, run.task.observation_json.is_some()),
        Some(Commands::Plan(task) | Commands::Guide(task)) => {
            (true, task.observation_json.is_some())
        }
        Some(Commands::Mcp(mcp)) => (!mcp.print_config, mcp.observation_json.is_some()),
        Some(
            Commands::Agent(_)
            | Commands::Connect(_)
            | Commands::Disconnect(_)
            | Commands::Stop
            | Commands::Resume
            | Commands::Doctor(_)
            | Commands::SelfCheck
            | Commands::Record(_),
        ) => (false, false),
        None => (!std::io::stdin().is_terminal(), false),
    };
    supports_hud && !has_fixture
}

type PendingRender = (
    ViewportTransform,
    Vec<OverlayShape>,
    tokio::sync::oneshot::Sender<OverlayRenderReceipt>,
);

struct HudApp {
    monitor_label: Option<String>,
    window: Option<Window>,
    tray_icon: Option<TrayIcon>,
    presenter: OverlayPresenter,
    active_shapes: Vec<OverlayShape>,
    active_frame: Option<(ViewportTransform, Vec<u8>)>,
    pending_capture_renders: Vec<PendingRender>,
    last_geometry: Option<(i32, i32, u32, u32, u32, u32)>,
    clickthrough_ok: bool,
    surface_visible: bool,
    active_capture_hides: Vec<u64>,
    ready_tx: Option<SyncSender<()>>,
    initialized: bool,
}

impl HudApp {
    fn new(monitor_label: Option<String>, ready_tx: SyncSender<()>) -> Self {
        Self {
            monitor_label,
            window: None,
            tray_icon: None,
            presenter: OverlayPresenter::new(),
            active_shapes: Vec::new(),
            active_frame: None,
            pending_capture_renders: Vec::new(),
            last_geometry: None,
            clickthrough_ok: true,
            surface_visible: false,
            active_capture_hides: Vec::new(),
            ready_tx: Some(ready_tx),
            initialized: false,
        }
    }

    fn present_frame(&mut self, vt: &ViewportTransform, rgba: &[u8]) -> OverlayRenderReceipt {
        let Some(win) = &self.window else {
            return OverlayRenderReceipt {
                presented: false,
                error: Some("HUD window unavailable".into()),
            };
        };
        if !self.clickthrough_ok {
            return OverlayRenderReceipt {
                presented: false,
                error: Some("HUD overlay click-through unavailable".into()),
            };
        }
        let target = match native_overlay_target(win) {
            Ok(t) => t,
            Err(e) => {
                return OverlayRenderReceipt {
                    presented: false,
                    error: Some(e),
                };
            }
        };
        let (lw, lh) = vt.logical_size();
        let geom = (
            vt.virtual_x,
            vt.virtual_y,
            vt.width.max(1),
            vt.height.max(1),
            lw,
            lh,
        );
        if self.last_geometry != Some(geom) {
            #[cfg(target_os = "macos")]
            {
                let _ = win.request_inner_size(LogicalSize::new(f64::from(lw), f64::from(lh)));
                win.set_outer_position(winit::dpi::LogicalPosition::new(
                    f64::from(vt.virtual_x),
                    f64::from(vt.virtual_y),
                ));
            }
            #[cfg(target_os = "linux")]
            {
                win.set_outer_position(winit::dpi::PhysicalPosition::new(
                    vt.virtual_x,
                    vt.virtual_y,
                ));
                let _ = win.request_inner_size(winit::dpi::PhysicalSize::new(geom.2, geom.3));
            }
        }
        match unsafe {
            self.presenter
                .present(target, geom.0, geom.1, geom.2, geom.3, rgba)
        } {
            Ok(()) => {
                self.last_geometry = Some(geom);
                self.surface_visible = true;
                #[cfg(target_os = "linux")]
                win.set_visible(true);
                OverlayRenderReceipt {
                    presented: true,
                    error: None,
                }
            }
            Err(err) => {
                self.last_geometry = None;
                self.surface_visible = false;
                #[cfg(target_os = "linux")]
                win.set_visible(false);
                tracing::warn!(error = %err, "HUD overlay present failed");
                OverlayRenderReceipt {
                    presented: false,
                    error: Some(err),
                }
            }
        }
    }

    fn hide_surface(&mut self) -> Result<(), String> {
        self.surface_visible = false;
        if let Some(win) = &self.window {
            let target = native_overlay_target(win)?;
            let res = unsafe { self.presenter.clear(target) };
            #[cfg(target_os = "linux")]
            win.set_visible(false);
            res?;
        }
        Ok(())
    }

    fn clear_frame(&mut self) -> OverlayRenderReceipt {
        self.active_shapes.clear();
        self.active_frame = None;
        self.last_geometry = None;
        for (_, _, ack) in std::mem::take(&mut self.pending_capture_renders) {
            let _ = ack.send(OverlayRenderReceipt {
                presented: false,
                error: Some("HUD overlay cleared before presentation".into()),
            });
        }
        match self.hide_surface() {
            Ok(()) => OverlayRenderReceipt::default(),
            Err(err) => OverlayRenderReceipt {
                presented: false,
                error: Some(err),
            },
        }
    }

    fn apply_render(
        &mut self,
        vt: ViewportTransform,
        shapes: Vec<OverlayShape>,
        ack: tokio::sync::oneshot::Sender<OverlayRenderReceipt>,
    ) {
        if ack.is_closed() {
            return;
        }
        if !shapes.is_empty() && !self.active_capture_hides.is_empty() {
            self.pending_capture_renders.push((vt, shapes, ack));
            return;
        }
        let receipt = if shapes.is_empty() {
            self.clear_frame()
        } else {
            let same_view = self
                .active_frame
                .as_ref()
                .is_some_and(|(prev_vt, _)| prev_vt == &vt);
            let mut next_shapes = if same_view {
                self.active_shapes.clone()
            } else {
                Vec::new()
            };
            next_shapes.extend(shapes);
            if let Some(rgba) = rasterize_hud_overlay(
                vt.width,
                vt.height,
                vt.virtual_x,
                vt.virtual_y,
                &next_shapes,
            ) {
                if ack.is_closed() {
                    return;
                }
                let r = self.present_frame(&vt, &rgba);
                if r.presented {
                    self.active_shapes = next_shapes;
                    self.active_frame = Some((vt, rgba));
                }
                r
            } else {
                OverlayRenderReceipt {
                    presented: false,
                    error: Some("HUD rasterization failed".into()),
                }
            }
        };
        let _ = ack.send(receipt);
    }
}

fn native_overlay_target(win: &Window) -> Result<NativeOverlayTarget, String> {
    let wh = win.window_handle().map_err(|e| e.to_string())?.as_raw();
    match wh {
        #[cfg(target_os = "windows")]
        RawWindowHandle::Win32(h) => Ok(NativeOverlayTarget::Win32 { hwnd: h.hwnd.get() }),
        #[cfg(target_os = "linux")]
        RawWindowHandle::Xlib(h) => Ok(NativeOverlayTarget::X11 {
            window: u32::try_from(h.window).map_err(|_| "xlib window id overflow")?,
        }),
        #[cfg(target_os = "linux")]
        RawWindowHandle::Xcb(h) => Ok(NativeOverlayTarget::X11 {
            window: h.window.get(),
        }),
        #[cfg(target_os = "macos")]
        RawWindowHandle::AppKit(h) => Ok(NativeOverlayTarget::AppKit {
            ns_view: h.ns_view.as_ptr(),
        }),
        _ => Err("unsupported window handle for HUD overlay".into()),
    }
}

impl ApplicationHandler<HudCommand> for HudApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.initialized {
            return;
        }
        self.initialized = true;
        event_loop.set_control_flow(ControlFlow::Wait);

        let icon_rgba = compile_time_tray_icon_rgba();
        if let Ok(tray_img) =
            TrayRgbaIcon::from_rgba(icon_rgba.clone(), TRAY_ICON_WIDTH, TRAY_ICON_HEIGHT)
        {
            let tooltip = match &self.monitor_label {
                Some(mon) => format!("DeskDive HUD ({mon})"),
                None => "DeskDive HUD".to_string(),
            };
            self.tray_icon = TrayIconBuilder::new()
                .with_tooltip(tooltip)
                .with_icon(tray_img)
                .build()
                .ok();
        }

        let win_icon = WindowRgbaIcon::from_rgba(icon_rgba, TRAY_ICON_WIDTH, TRAY_ICON_HEIGHT).ok();
        let mut attrs = Window::default_attributes()
            .with_title("DeskDive Overlay")
            .with_decorations(false)
            .with_window_level(WindowLevel::AlwaysOnTop)
            .with_visible(false)
            .with_active(false)
            .with_content_protected(true)
            .with_inner_size(LogicalSize::new(640.0, 360.0))
            .with_window_icon(win_icon);
        #[cfg(target_os = "windows")]
        {
            use winit::platform::windows::WindowAttributesExtWindows;
            attrs = attrs.with_skip_taskbar(true);
        }
        #[cfg(not(target_os = "windows"))]
        {
            attrs = attrs.with_transparent(true);
        }
        #[cfg(target_os = "linux")]
        {
            use winit::platform::x11::WindowAttributesExtX11;
            attrs = attrs.with_override_redirect(true);
        }

        if let Ok(window) = event_loop.create_window(attrs) {
            self.clickthrough_ok = window.set_cursor_hittest(false).is_ok();
            self.window = Some(window);
        }
        if let Some(tx) = self.ready_tx.take() {
            let _ = tx.try_send(());
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: HudCommand) {
        match event {
            HudCommand::Render {
                transform,
                shapes,
                ack,
            } => self.apply_render(transform, shapes, ack),
            #[cfg(target_os = "linux")]
            HudCommand::AcquireCaptureHide { id, ack } => {
                let res = if self.active_capture_hides.is_empty() {
                    self.hide_surface()
                } else {
                    Ok(())
                };
                if res.is_ok() {
                    self.active_capture_hides.push(id);
                }
                let _ = ack.try_send(res);
            }
            #[cfg(target_os = "linux")]
            HudCommand::ReleaseCaptureHide { id } => {
                let was_hidden = !self.active_capture_hides.is_empty();
                if let Some(pos) = self.active_capture_hides.iter().position(|&x| x == id) {
                    self.active_capture_hides.swap_remove(pos);
                }
                if was_hidden && self.active_capture_hides.is_empty() {
                    let pending = std::mem::take(&mut self.pending_capture_renders);
                    for (vt, shapes, r_ack) in pending {
                        self.apply_render(vt, shapes, r_ack);
                    }
                    if !self.surface_visible
                        && let Some((vt, rgba)) = self.active_frame.take()
                    {
                        let _ = self.present_frame(&vt, &rgba);
                        self.active_frame = Some((vt, rgba));
                    }
                }
            }
            HudCommand::Clear => {
                let _ = self.clear_frame();
            }
            HudCommand::Shutdown => {
                self.pending_capture_renders.clear();
                self.active_frame = None;
                self.presenter = OverlayPresenter::new();
                self.window = None;
                self.tray_icon = None;
                event_loop.exit();
            }
        }
    }

    fn window_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::RedrawRequested | WindowEvent::Resized(_) => {
                if self.active_capture_hides.is_empty()
                    && let Some((vt, rgba)) = self.active_frame.take()
                {
                    let _ = self.present_frame(&vt, &rgba);
                    self.active_frame = Some((vt, rgba));
                }
            }
            WindowEvent::CloseRequested => {
                let _ = self.clear_frame();
            }
            _ => {}
        }
    }
}

/// Runs `winit` event loop on the OS main thread when `--hud` is enabled on a graphical session,
/// executing the async CLI runtime on a worker thread and exiting cleanly once the run finishes.
pub fn run_with_hud_main_thread(
    cli: Cli,
    runner: impl FnOnce(Cli, HudHandle) -> ExitCode + Send + 'static,
) -> ExitCode {
    let live_supported = cli_supports_live_hud(&cli);
    #[cfg(target_os = "linux")]
    if live_supported && crate::runtime::peek_session_backend(cli.session, cli.forget_session) {
        return if cli.hud {
            runner(
                cli,
                HudHandle::unsupported(
                    "native Wayland HUD overlay is experimental and not yet enabled for display-aligned positioning",
                ),
            )
        } else {
            runner(cli, HudHandle::headless())
        };
    }
    if !(cli.hud && live_supported && has_graphical_display()) {
        return runner(cli, HudHandle::headless());
    }

    #[cfg(target_os = "linux")]
    let event_loop = {
        use winit::platform::x11::EventLoopBuilderExtX11;
        EventLoop::<HudCommand>::with_user_event()
            .with_x11()
            .build()
    };
    #[cfg(target_os = "macos")]
    let event_loop = {
        use winit::platform::macos::EventLoopBuilderExtMacOS;
        EventLoop::<HudCommand>::with_user_event()
            .with_activate_ignoring_other_apps(false)
            .build()
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let event_loop = EventLoop::<HudCommand>::with_user_event().build();
    let Ok(event_loop) = event_loop else {
        return runner(cli, HudHandle::headless());
    };

    let proxy = event_loop.create_proxy();
    let handle = HudHandle {
        proxy: Some(proxy.clone()),
        unsupported_reason: None,
        #[cfg(target_os = "linux")]
        next_hide_id: Arc::new(AtomicU64::new(1)),
    };
    let monitor_label = cli.hud_monitor.clone();
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<()>(1);

    let (tx, rx) = std::sync::mpsc::sync_channel::<ExitCode>(1);
    let spawn_res = std::thread::Builder::new()
        .name("deskdive-cli-worker".to_string())
        .spawn(move || {
            let _ = ready_rx.recv_timeout(Duration::from_secs(2));
            let code = runner(cli, handle);
            let _ = tx.send(code);
            let _ = proxy.send_event(HudCommand::Shutdown);
        });
    if spawn_res.is_err() {
        return ExitCode::FAILURE;
    }

    let mut app = HudApp::new(monitor_label, ready_tx);
    if event_loop.run_app(&mut app).is_err() {
        return ExitCode::FAILURE;
    }

    rx.recv().unwrap_or(ExitCode::SUCCESS)
}
