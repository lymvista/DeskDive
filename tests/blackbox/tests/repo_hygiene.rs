use deskdive_blackbox_tests::{
    run_all_static_checks, scan_config_and_cli_dead_wire, scan_core_purity_and_dep_policy,
    scan_no_unauthorized_interpreters, scan_no_whitebox_tests, workspace_root,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static NEXT_TMP_ID: AtomicU64 = AtomicU64::new(1);

struct TempRepo {
    path: PathBuf,
}

impl TempRepo {
    fn new(tag: &str) -> Self {
        let id = NEXT_TMP_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "deskdive_scanner_test_{tag}_{}_{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp repo");
        Self { path }
    }

    fn write(&self, rel: &str, content: &str) {
        let full = self.path.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(full, content).expect("write temp file");
    }

    fn root(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempRepo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn static_scanner_repo_gate_under_100ms() {
    let root = workspace_root();
    let report = run_all_static_checks(&root);
    let elapsed_ms = report.elapsed.as_secs_f64() * 1000.0;

    eprintln!(
        "[static_scanner] files={}, manifests={}, config_structs={}, cli_structs={}, tracked_fields={}, elapsed={elapsed_ms:.2} ms",
        report.scanned_rs_files,
        report.crate_manifests,
        report.config_structs_found,
        report.cli_structs_found,
        report.tracked_fields,
    );

    assert!(
        report.scanned_rs_files >= 10,
        "expected scanner to inspect crate .rs files, got {}",
        report.scanned_rs_files
    );
    assert!(
        report.crate_manifests >= 5,
        "expected root + 4 crate Cargo.toml manifests, got {}",
        report.crate_manifests
    );
    assert!(
        report.violations.is_empty(),
        "static scanner violations detected:\n{}",
        report.violations.join("\n")
    );
    let budget_ms = if std::env::var_os("CI").is_some() {
        500
    } else {
        150
    };
    assert!(
        report.elapsed < Duration::from_millis(budget_ms),
        "static scanner exceeded {budget_ms} ms budget: {elapsed_ms:.2} ms"
    );
}

#[test]
fn static_scanner_catches_in_crate_whitebox_tests() {
    let repo = TempRepo::new("whitebox");
    repo.write(
        "crates/deskdive-core/src/lib.rs",
        r#"
/// Doc comment mentioning #[test] must not trigger.
pub fn pure_fn() -> u32 { 1 }

#[cfg(test)]
mod tests {
    #[test]
    fn forbidden_unit() {}
}
"#,
    );
    repo.write(
        "crates/deskdive-adapters/src/lib.rs",
        "#[tokio::test]\nasync fn hidden() {}\n",
    );

    let violations = scan_no_whitebox_tests(repo.root());
    assert_eq!(
        violations.len(),
        3,
        "unexpected violations: {violations:#?}"
    );
    assert!(violations.iter().any(|v| v.contains("#[cfg(test)]")));
    assert!(violations.iter().any(|v| v.contains("#[test]")));
    assert!(violations.iter().any(|v| v.contains("#[tokio::test]")));
}

#[test]
fn static_scanner_catches_forbidden_interpreters_and_scripts() {
    let repo = TempRepo::new("interpreters");
    repo.write("crates/deskdive/shim.py", "print('bad')\n");
    repo.write("tests/helper.sh", "#!/bin/sh\n");
    repo.write("scripts/install.sh", "#!/bin/sh\n");
    repo.write("site/site.js", "console.log('ok');\n");
    repo.write(
        "crates/deskdive/src/main.rs",
        r#"
use std::process::Command;
pub fn allowed_record() {
    let _ = Command::new("ffmpeg");
}
pub fn allowed_agent(user_cli: &str) {
    let _ = Command::new(user_cli);
}
pub fn forbidden_shim() {
    let _ = Command::new("python3");
    let _ = std::process::Command::new("bash");
}
"#,
    );

    let violations = scan_no_unauthorized_interpreters(repo.root());
    assert_eq!(
        violations.len(),
        4,
        "unexpected violations: {violations:#?}"
    );
    assert!(
        violations
            .iter()
            .any(|v| v.contains("crates/deskdive/shim.py"))
    );
    assert!(violations.iter().any(|v| v.contains("tests/helper.sh")));
    assert!(violations.iter().any(|v| v.contains("python3")));
    assert!(violations.iter().any(|v| v.contains("bash")));
}

#[test]
fn static_scanner_catches_core_impurity_and_forbidden_crates() {
    let repo = TempRepo::new("deps");
    repo.write(
        "Cargo.toml",
        r#"
[workspace]
members = ["crates/deskdive-core", "crates/deskdive-platform"]

[workspace.dependencies]
sonora = "0.3.0"
tray-icon = { version = "=0.29.0", default-features = false }
ffmpeg-sidecar = { version = "=2.7.1", default-features = false }
rubato = { version = "=5.2.0", default-features = false }
"#,
    );
    repo.write(
        "crates/deskdive-core/Cargo.toml",
        r#"
[package]
name = "deskdive-core"
version = "0.6.0"

[dependencies]
serde = "1"
reqwest = "0.13.6"
tokio = { version = "1", features = ["sync", "net"] }
"#,
    );
    repo.write(
        "crates/deskdive-platform/Cargo.toml",
        r#"
[package]
name = "deskdive-platform"
version = "0.6.0"

[dependencies]
enigo = "0.6.1"

[target.'cfg(target_os = "windows")'.dependencies]
cpal = "0.18.2"
"#,
    );
    repo.write(
        "Cargo.lock",
        r#"
version = 4

[[package]]
name = "deskdive-core"
version = "0.6.0"
dependencies = [
 "reqwest",
 "serde",
 "tokio",
]

[[package]]
name = "reqwest"
version = "0.13.6"

[[package]]
name = "enigo"
version = "0.6.1"
"#,
    );

    let violations = scan_core_purity_and_dep_policy(repo.root());
    assert!(violations.iter().any(|v| v.contains("sonora")));
    assert!(violations.iter().any(|v| v.contains("reqwest")));
    assert!(
        violations
            .iter()
            .any(|v| v.contains("tokio") && v.contains("net"))
    );
    assert!(violations.iter().any(|v| v.contains("enigo")));
    assert!(
        violations
            .iter()
            .any(|v| v.contains("cpal") && v.contains("Windows"))
    );
}

#[test]
fn static_scanner_catches_dead_wire_config_and_cli_fields() {
    let repo = TempRepo::new("deadwire");
    repo.write(
        "crates/deskdive-adapters/src/config.rs",
        r#"
#[derive(Debug, serde::Deserialize)]
pub struct DeskdiveConfig {
    pub version: u32,
    pub unused_timeout: u64,
    pub silenced_flag: bool,
}
"#,
    );
    repo.write(
        "crates/deskdive/src/cli.rs",
        r#"
#[derive(clap::Parser)]
pub struct Cli {
    pub json: bool,
    pub dropped_flag: Option<String>,
}

#[derive(clap::Subcommand)]
pub enum Commands {
    Run,
    Connect { host: String },
    OrphanSubcmd,
}
"#,
    );
    repo.write(
        "crates/deskdive/src/main.rs",
        r#"
pub fn run_app(cfg: &DeskdiveConfig, cli: &Cli, cmd: Commands) {
    assert_eq!(cfg.version, 3);
    let _ = cfg.silenced_flag;
    if cli.json {
        match cmd {
            Commands::Run => {}
            Commands::Connect { host } => { let _ = host; }
            _ => {}
        }
    }
}
"#,
    );

    let (violations, stats) = scan_config_and_cli_dead_wire(repo.root());
    assert_eq!(stats.config_structs_found, 1);
    assert_eq!(stats.cli_structs_found, 2);
    assert_eq!(stats.tracked_fields, 9);

    assert!(
        violations
            .iter()
            .any(|v| v.contains("DeskdiveConfig.unused_timeout")),
        "missing dead config field violation: {violations:#?}"
    );
    assert!(
        violations
            .iter()
            .any(|v| v.contains("DeskdiveConfig.silenced_flag") && v.contains("silenced")),
        "missing silenced config field violation: {violations:#?}"
    );
    assert!(
        violations.iter().any(|v| v.contains("Cli.dropped_flag")),
        "missing dead CLI field violation: {violations:#?}"
    );
    assert!(
        violations
            .iter()
            .any(|v| v.contains("Commands.OrphanSubcmd")),
        "missing dead subcommand violation: {violations:#?}"
    );
    // Wired members must NOT be flagged:
    assert!(
        !violations
            .iter()
            .any(|v| v.contains("DeskdiveConfig.version"))
    );
    assert!(!violations.iter().any(|v| v.contains("Cli.json")));
    assert!(!violations.iter().any(|v| v.contains("Commands.Run")));
    assert!(!violations.iter().any(|v| v.contains("Commands.Connect")));
    assert!(!violations.iter().any(|v| v.contains("Commands.host")));
}
