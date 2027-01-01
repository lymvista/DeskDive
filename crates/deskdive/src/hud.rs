//! Main-thread isolated HUD overlay (`winit 0.30.13`) + `tray-icon 0.29.0` (`ksni` on Linux)
//! + `cosmic-text 0.19` label rasterization over `deskdive-platform::overlay::rasterize_overlay_shapes`.
//!
//! Headless runs (`--observation-json` or no `--hud` or no display server) skip `winit` and
//! `tray-icon` initialization completely.

use crate::cli::{Cli, Commands};
use cosmic_text::{Attrs, Buffer, Color as CosmicColor, FontSystem, Metrics, Shaping, SwashCache};
use deskdive_core::OverlayShape;
use deskdive_platform::overlay::{
    TRAY_ICON_HEIGHT, TRAY_ICON_WIDTH, compile_time_tray_icon_rgba, rasterize_overlay_shapes,
};
use std::io::IsTerminal;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use tray_icon::{Icon as TrayRgbaIcon, TrayIcon, TrayIconBuilder};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::{Icon as WindowRgbaIcon, Window, WindowId, WindowLevel};

#[derive(Clone, Debug)]
pub enum HudCommand {
    Render {
        width: u32,
        height: u32,
        shapes: Vec<OverlayShape>,
    },
    Clear,
    Shutdown,
}

type SharedRgbaBuffer = Arc<Mutex<Option<(u32, u32, Vec<u8>)>>>;

#[derive(Clone)]
pub struct HudHandle {
    proxy: Option<EventLoopProxy<HudCommand>>,
    latest_rgba: SharedRgbaBuffer,
}

impl HudHandle {
    pub fn headless() -> Self {
        Self {
            proxy: None,
            latest_rgba: Arc::new(Mutex::new(None)),
        }
    }

    pub fn with_proxy(proxy: EventLoopProxy<HudCommand>, latest_rgba: SharedRgbaBuffer) -> Self {
        Self {
            proxy: Some(proxy),
            latest_rgba,
        }
    }

    pub fn render_shapes(&self, width: u32, height: u32, shapes: Vec<OverlayShape>) {
        if let Some(rgba) = rasterize_hud_overlay(width, height, &shapes)
            && let Ok(mut guard) = self.latest_rgba.lock()
        {
            *guard = Some((width.max(1), height.max(1), rgba));
        }
        if let Some(proxy) = &self.proxy {
            let _ = proxy.send_event(HudCommand::Render {
                width,
                height,
                shapes,
            });
        }
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.latest_rgba.lock() {
            *guard = None;
        }
        if let Some(proxy) = &self.proxy {
            let _ = proxy.send_event(HudCommand::Clear);
        }
    }
}

/// Rasterizes overlay shapes (`tiny-skia`) and text labels (`cosmic-text`) into RGBA8 bytes.
pub fn rasterize_hud_overlay(width: u32, height: u32, shapes: &[OverlayShape]) -> Option<Vec<u8>> {
    let w = width.max(1);
    let h = height.max(1);
    let mut pixmap = rasterize_overlay_shapes(w, h, shapes)?;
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
                                    data[idx] = (f32::from(color.r()) * a
                                        + f32::from(data[idx]) * inv)
                                        as u8;
                                    data[idx + 1] = (f32::from(color.g()) * a
                                        + f32::from(data[idx + 1]) * inv)
                                        as u8;
                                    data[idx + 2] = (f32::from(color.b()) * a
                                        + f32::from(data[idx + 2]) * inv)
                                        as u8;
                                    data[idx + 3] = data[idx + 3].max(color.a());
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

pub fn should_run_hud(cli: &Cli) -> bool {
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
    cli.hud && supports_hud && !has_fixture && has_graphical_display()
}

struct HudApp {
    monitor_label: Option<String>,
    window: Option<Window>,
    tray_icon: Option<TrayIcon>,
    latest_rgba: SharedRgbaBuffer,
    initialized: bool,
}

impl HudApp {
    fn new(monitor_label: Option<String>, latest_rgba: SharedRgbaBuffer) -> Self {
        Self {
            monitor_label,
            window: None,
            tray_icon: None,
            latest_rgba,
            initialized: false,
        }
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
        let attrs = Window::default_attributes()
            .with_title("DeskDive Overlay")
            .with_transparent(true)
            .with_decorations(false)
            .with_window_level(WindowLevel::AlwaysOnTop)
            .with_visible(false)
            .with_inner_size(LogicalSize::new(640.0, 360.0))
            .with_window_icon(win_icon);

        if let Ok(window) = event_loop.create_window(attrs) {
            window.set_content_protected(true);
            let _ = window.set_cursor_hittest(false);
            self.window = Some(window);
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: HudCommand) {
        match event {
            HudCommand::Render {
                width,
                height,
                shapes,
            } => {
                if let Some(rgba) = rasterize_hud_overlay(width, height, &shapes)
                    && let Ok(mut guard) = self.latest_rgba.lock()
                {
                    *guard = Some((width.max(1), height.max(1), rgba));
                }
                if let Some(win) = &self.window {
                    win.set_visible(!shapes.is_empty());
                    win.request_redraw();
                }
            }
            HudCommand::Clear => {
                if let Some(win) = &self.window {
                    win.set_visible(false);
                }
            }
            HudCommand::Shutdown => {
                self.tray_icon = None;
                self.window = None;
                event_loop.exit();
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        if matches!(event, WindowEvent::CloseRequested) {
            self.tray_icon = None;
            self.window = None;
            event_loop.exit();
        }
    }
}

/// Runs `winit` event loop on the OS main thread when `--hud` is enabled on a graphical session,
/// executing the async CLI runtime on a worker thread and exiting cleanly once the run finishes.
pub fn run_with_hud_main_thread(
    cli: Cli,
    runner: impl FnOnce(Cli, HudHandle) -> ExitCode + Send + 'static,
) -> ExitCode {
    if !should_run_hud(&cli) {
        return runner(cli, HudHandle::headless());
    }

    let Ok(event_loop) = EventLoop::<HudCommand>::with_user_event().build() else {
        return runner(cli, HudHandle::headless());
    };

    let proxy = event_loop.create_proxy();
    let latest_rgba = Arc::new(Mutex::new(None));
    let handle = HudHandle::with_proxy(proxy.clone(), Arc::clone(&latest_rgba));
    let monitor_label = cli.hud_monitor.clone();

    let (tx, rx) = std::sync::mpsc::sync_channel::<ExitCode>(1);
    let spawn_res = std::thread::Builder::new()
        .name("deskdive-cli-worker".to_string())
        .spawn(move || {
            let code = runner(cli, handle);
            let _ = tx.send(code);
            let _ = proxy.send_event(HudCommand::Shutdown);
        });
    if spawn_res.is_err() {
        return ExitCode::FAILURE;
    }

    let mut app = HudApp::new(monitor_label, latest_rgba);
    if event_loop.run_app(&mut app).is_err() {
        return ExitCode::FAILURE;
    }

    rx.recv().unwrap_or(ExitCode::SUCCESS)
}
