use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use deskdive::{
    audio, bench,
    control::{self, ControlHandle},
    desktop::{self, DesktopBackend},
    mcp,
    models::{
        ModelBundle,
        routing::{self, RoutingConfig},
    },
    overlay::{self, Overlay},
};
use tracing_subscriber::{EnvFilter, Layer, layer::SubscriberExt, util::SubscriberInitExt};

mod doctor;
#[cfg(target_os = "linux")]
mod headless;
mod interactive;

type Error = Box<dyn std::error::Error + Send + Sync>;

macro_rules! examples {
    ($($command:literal),+ $(,)?) => {
        concat!("EXAMPLES", $("\n  deskdive ", $command,)+ "\n\nDocumentation  ", env!("CARGO_PKG_HOMEPAGE"))
    };
}

#[derive(Parser)]
#[command(version, about = "Control your desktop with text or voice.",
    after_help = examples!("doctor", "run --text-only", "mcp --print-config"))]
struct Cli {
    /// Load model routes and profiles from a TOML file.
    #[arg(long, global = true, value_name = "TOML")]
    config: Option<PathBuf>,

    /// Display server to use. Normally detected automatically.
    #[cfg(target_os = "linux")]
    #[arg(long, global = true, value_name = "wayland|x11")]
    session: Option<deskdive::session::Session>,

    /// Forget a display server choice saved at the prompt, then continue.
    #[cfg(target_os = "linux")]
    #[arg(long, global = true)]
    forget_session: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Start an interactive session. Type quit or press Escape twice to stop.
    ///
    /// With no configuration file, voice uses Gemini Live when available.
    /// Typed sessions prefer DeepSeek. Set GEMINI_API_KEY or DEEPSEEK_API_KEY
    /// in your environment or ~/.config/deskdive/env. The selected model
    /// receives your commands and screen captures when a display is connected.
    #[command(after_help = examples!("run", "run --text-only --prompt \"Describe the active window.\""))]
    Run {
        /// Start with this command.
        #[arg(long, value_name = "TEXT")]
        prompt: Option<String>,
        /// Disable microphone input and audio playback.
        #[arg(long)]
        text_only: bool,
        /// Hide the HUD. With no display, only conversation is available.
        #[arg(long)]
        headless: bool,
    },
    /// Check the desktop, audio tools, local workers and model configuration.
    #[command(after_help = examples!("doctor", "doctor --json | jq .", "doctor --config deskdive.example.toml"))]
    Doctor {
        /// Print one JSON report with checks and suggested fixes.
        #[arg(long)]
        json: bool,
    },
    /// Measure capture and selected models. Writes JSONL, JSON and CSV reports.
    #[command(after_help = examples!("bench --output runs/local", "bench --output runs/local --json | jq ."))]
    Bench {
        /// Directory for the benchmark reports.
        #[arg(long, value_name = "DIR")]
        output: PathBuf,
        /// Include OS-GUI-20. This moves the pointer and draws on the desktop.
        #[arg(long)]
        gui: bool,
        /// Also write the summary.json array to stdout.
        #[arg(long)]
        json: bool,
    },
    /// Serve desktop tools over line-delimited JSON-RPC on standard I/O.
    #[command(after_help = examples!("mcp --print-config", "mcp", "mcp --config deskdive.example.toml"))]
    Mcp {
        /// Print an OpenCode stdio server configuration and exit.
        #[arg(long)]
        print_config: bool,
    },
}

impl Cli {
    fn routes(&self) -> Result<RoutingConfig, Error> {
        let text_only = matches!(
            self.command,
            Command::Run {
                text_only: true,
                ..
            }
        );
        let mut config = match &self.config {
            Some(file) => RoutingConfig::from_file(file)?,
            None if matches!(self.command, Command::Run { .. } | Command::Doctor { .. }) => {
                RoutingConfig::interactive(text_only)
            }
            None => RoutingConfig::default(),
        };
        if text_only {
            config.routing.speech = "disabled".into();
        }
        Ok(config)
    }
}

async fn session(
    desktop: Arc<dyn DesktopBackend>,
    models: ModelBundle,
    headless: bool,
    sound: bool,
) -> Result<ControlHandle, Error> {
    let overlay: Arc<dyn Overlay> = if headless {
        Arc::new(overlay::NoopOverlay)
    } else {
        overlay::platform_overlay()?
    };
    let audio =
        if sound && (models.capabilities.speech_input || models.capabilities.brain_audio_output) {
            Some(audio::platform_audio()?)
        } else {
            None
        };
    Ok(control::start_control(Default::default(), desktop, overlay, audio, models).await?)
}

/// Whether a question may be put to the user. `deskdive mcp` never asks, even
/// on a terminal: stdin carries the protocol, so a prompt would corrupt it.
#[cfg(target_os = "linux")]
fn may_ask(command: &Command, stdin_is_terminal: bool, stderr_is_terminal: bool) -> bool {
    !matches!(command, Command::Mcp { .. }) && stdin_is_terminal && stderr_is_terminal
}

/// Picks the display backend with as little user effort as possible: detect it,
/// else use the remembered answer, else ask, else explain how to choose.
///
/// Only the policy lives here: when a missing display is acceptable and when
/// asking is safe. The decision itself comes from `session::resolve`, which
/// `platform_desktop`, `doctor` and the overlay share.
#[cfg(target_os = "linux")]
fn linux_desktop(command: &Command) -> Result<Arc<dyn DesktopBackend>, Error> {
    use deskdive::session::{self, Outcome};
    use std::io::IsTerminal;

    // These can run without a display, for conversation and tool discovery.
    let optional_display = matches!(
        command,
        Command::Mcp { .. } | Command::Run { headless: true, .. }
    );
    let may_ask = may_ask(
        command,
        io::stdin().is_terminal(),
        io::stderr().is_terminal(),
    );
    let how_to_choose = "Choose with --session wayland or --session x11, or set DESKDIVE_SESSION.";

    match session::resolve() {
        Outcome::Ready { session, how, .. } => tracing::info!("{session} session ({how})"),
        Outcome::Headless if optional_display => {
            tracing::warn!("No display found. Desktop actions are unavailable.");
            return Ok(Arc::new(headless::NoDisplay));
        }
        Outcome::Headless => {
            return Err("No display found. Run inside a graphical session, or use \
                 `deskdive run --headless --text-only` for conversation only."
                .into());
        }
        // A build that cannot drive this desktop is no worse off than having no
        // display: these commands still offer conversation and tool discovery.
        Outcome::Unsupported { reason, .. } if optional_display => {
            tracing::warn!("{reason}. Desktop actions are unavailable.");
            return Ok(Arc::new(headless::NoDisplay));
        }
        Outcome::Unsupported { reason, .. } | Outcome::Unreachable { reason } => {
            return Err(reason.into());
        }
        Outcome::NeedsChoice { reason, .. } if may_ask => {
            let answer = session::ask(&reason, &mut io::stdin().lock(), &mut io::stderr())?
                .ok_or(how_to_choose)?;
            session::set_requested(answer.session);
            if answer.remember {
                let path = session::remember(answer.session)?;
                eprintln!(
                    "Saved to {}. Run `deskdive --forget-session` to be asked again.",
                    path.display()
                );
            }
        }
        // Nobody to ask. Where the signals merely disagree, do what DeskDive did
        // before it could tell, rather than refuse to start.
        Outcome::NeedsChoice {
            reason,
            fallback: Some(session),
        } => {
            tracing::warn!("{reason}. Using {session}. {how_to_choose}");
            session::set_requested(session);
        }
        Outcome::NeedsChoice { reason, .. } => {
            return Err(format!("{reason}. {how_to_choose}").into());
        }
    }
    Ok(desktop::platform_desktop()?)
}

async fn execute(cli: Cli) -> Result<(), Error> {
    #[cfg(target_os = "linux")]
    {
        if cli.forget_session {
            match deskdive::session::forget()? {
                true => eprintln!("Forgot the saved display server choice."),
                false => eprintln!("No saved display server choice to forget."),
            }
        }
        if let Some(session) = cli.session {
            deskdive::session::set_requested(session);
        }
    }
    if let Command::Doctor { json } = cli.command {
        return doctor::run(cli.routes(), json).await;
    }
    let config = cli.routes()?;
    let models = routing::build_models(&config)?;
    #[cfg(target_os = "linux")]
    let desktop = linux_desktop(&cli.command)?;
    #[cfg(not(target_os = "linux"))]
    let desktop = desktop::platform_desktop()?;
    match cli.command {
        Command::Run {
            prompt,
            text_only,
            headless,
        } => {
            if config.routing.brain == "disabled" {
                eprintln!(
                    "No brain selected. Set DEEPSEEK_API_KEY or GEMINI_API_KEY, or choose a profile with --config."
                );
            }
            let control = session(desktop, models, headless, !text_only).await?;
            let result = interactive::run(&control, prompt).await;
            control.stop().await?;
            result?;
        }
        Command::Bench { output, gui, json } => {
            let control = if gui {
                Some(session(desktop.clone(), models.clone(), false, false).await?)
            } else {
                None
            };
            let result = bench::run_benchmarks(&output, &*desktop, &models, control.as_ref()).await;
            if let Some(control) = control {
                control.stop().await?;
            }
            result?;
            if json {
                let mut report = std::fs::File::open(output.join(bench::SUMMARY_JSON))?;
                let mut stdout = io::stdout().lock();
                io::copy(&mut report, &mut stdout)?;
                writeln!(stdout)?;
            } else {
                println!("Saved benchmark reports to {}", output.display());
            }
        }
        Command::Mcp { .. } => {
            let headless = !desktop.capabilities().capture;
            let control = session(desktop, models, headless, false).await?;
            tracing::info!("MCP ready on standard I/O");
            let result = mcp::serve_stdio(control.clone()).await;
            control.stop().await?;
            result?;
        }
        Command::Doctor { .. } => unreachable!(),
    }
    Ok(())
}

fn start(cli: Cli) -> Result<(), Error> {
    tokio::runtime::Runtime::new()?.block_on(execute(cli))
}

fn dispatch(cli: Cli) -> Result<(), Error> {
    // Printing a config must not start AppKit, initialize a desktop, or read credentials.
    if matches!(cli.command, Command::Mcp { print_config: true }) {
        let mut command = vec![
            std::env::current_exe()?.canonicalize()?,
            PathBuf::from("mcp"),
        ];
        if let Some(file) = cli.config {
            command.extend([PathBuf::from("--config"), std::path::absolute(file)?]);
        }
        let config = serde_json::json!({"mcp":{"servers":{"deskdive":{
            "type":"local", "command":serde_json::to_value(command)?
        }}}});
        let mut stdout = io::stdout().lock();
        serde_json::to_writer_pretty(&mut stdout, &config)?;
        writeln!(stdout)?;
        return Ok(());
    }
    // Keep both the JSON-RPC channel and third-party protocol payloads out of logs.
    tracing_subscriber::registry()
        .with(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")))
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(std::io::stderr)
                .with_ansi(false)
                .without_time()
                .with_filter(tracing_subscriber::filter::filter_fn(|meta| {
                    meta.target().starts_with("deskdive")
                })),
        )
        .init();
    #[cfg(target_os = "macos")]
    {
        deskdive::overlay::run_with_appkit(move || start(cli))?
    }
    #[cfg(not(target_os = "macos"))]
    start(cli)
}

fn main() -> ExitCode {
    match dispatch(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("DeskDive: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn mcp_never_asks_even_on_a_terminal_but_interactive_commands_do() {
        let mcp = Command::Mcp {
            print_config: false,
        };
        let run = Command::Run {
            prompt: None,
            text_only: false,
            headless: false,
        };
        let bench = Command::Bench {
            output: PathBuf::new(),
            gui: false,
            json: false,
        };
        for (stdin, stderr) in [(true, true), (true, false), (false, true), (false, false)] {
            assert!(!may_ask(&mcp, stdin, stderr), "{stdin} {stderr}");
        }
        for command in [&run, &bench] {
            assert!(may_ask(command, true, true));
            assert!(!may_ask(command, false, true), "piped stdin cannot answer");
            assert!(
                !may_ask(command, true, false),
                "nowhere to show the question"
            );
        }
    }
}
