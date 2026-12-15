//! Optional, capture-only Wayland path for compositors offering screencopy
//! via grim. No global input capabilities are assumed in a Wayland session.

use std::sync::Mutex;

use super::*;

#[derive(Clone)]
pub struct WaylandDesktop {
    core: Arc<DesktopCore>,
    bounds: Arc<Mutex<Rect>>,
}

pub fn connect() -> Result<Arc<dyn DesktopBackend>, DesktopError> {
    Ok(Arc::new(WaylandDesktop::new()?))
}

fn frame() -> Result<RgbaImage, DesktopError> {
    let output = std::process::Command::new("grim")
        .args(["-t", "png", "-"])
        .output()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => DesktopError::Unavailable(
                "screen capture on Wayland needs `grim`. Install it with your package manager \
                 (pacman -S grim, apt install grim, dnf install grim)"
                    .into(),
            ),
            _ => DesktopError::Unavailable(format!("grim: {e}")),
        })?;
    if !output.status.success() {
        return Err(DesktopError::Unavailable(
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ));
    }
    image::load_from_memory_with_format(&output.stdout, image::ImageFormat::Png)
        .map(|img| img.into_rgba8())
        .map_err(|e| DesktopError::Backend(e.to_string()))
}

fn extent(frame: &RgbaImage) -> Rect {
    Rect {
        x: 0,
        y: 0,
        width: frame.width(),
        height: frame.height(),
    }
}

fn unavailable() -> DesktopError {
    DesktopError::Unavailable("Wayland input".into())
}

impl WaylandDesktop {
    pub fn new() -> Result<Self, DesktopError> {
        Ok(Self {
            core: Arc::default(),
            bounds: Arc::new(Mutex::new(extent(&frame()?))),
        })
    }
}

impl Driver for WaylandDesktop {
    fn core(&self) -> &DesktopCore {
        &self.core
    }

    fn monitors(&self) -> Result<Vec<MonitorInfo>, DesktopError> {
        Ok(vec![MonitorInfo {
            id: "wayland".into(),
            bounds: *self.bounds.lock().unwrap(),
            scale_factor: 1.0,
            primary: true,
        }])
    }
    fn capture(&self, _: Rect) -> Result<RgbaImage, DesktopError> {
        let image = frame()?;
        *self.bounds.lock().unwrap() = extent(&image);
        Ok(image)
    }
    fn active_window(&self) -> Result<Option<WindowInfo>, DesktopError> {
        Ok(None)
    }
    fn pointer(&self) -> Result<Option<(i32, i32, bool, bool)>, DesktopError> {
        Ok(None)
    }
    fn move_to(&self, _: i32, _: i32) -> Result<(), DesktopError> {
        Err(unavailable())
    }
    fn button(&self, _: MouseButton, _: bool) -> Result<(), DesktopError> {
        Err(unavailable())
    }
    fn wheel(&self, _: i32) -> Result<(), DesktopError> {
        Err(unavailable())
    }
    fn key(&self, _: &str, _: bool) -> Result<(), DesktopError> {
        Err(unavailable())
    }
    async fn type_text(&self, _: &str) -> Result<(), DesktopError> {
        Err(unavailable())
    }
    fn input_events(&self) -> BoxStream<'static, Result<InputEvent, DesktopError>> {
        Box::pin(futures::stream::once(async { Err(unavailable()) }))
    }
    fn caps(&self) -> Capabilities {
        Capabilities {
            capture: true,
            ..Capabilities::default()
        }
    }
}
