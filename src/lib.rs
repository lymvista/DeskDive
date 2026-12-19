pub mod audio;
pub mod bench;
pub mod cli;
pub mod config;
pub mod connect;
pub mod control;
pub mod daemon;
pub mod desktop;
pub mod diagnostics;
pub mod frame;
pub mod host;
pub mod i18n;
#[cfg(all(target_os = "linux", feature = "wayland"))]
pub mod input_beacon;
pub mod mcp;
pub mod models;
pub mod overlay;
#[cfg(target_os = "linux")]
pub mod session;
pub mod telemetry;
pub mod tray;
pub mod tui;
#[rustfmt::skip]
pub mod ui_copy;
