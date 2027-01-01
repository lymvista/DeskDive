use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Summary returned by [`run_all_static_checks`].
#[derive(Debug, Clone)]
pub struct ScanReport {
    pub scanned_rs_files: usize,
    pub crate_manifests: usize,
    pub config_structs_found: usize,
    pub cli_structs_found: usize,
    pub tracked_fields: usize,
    pub elapsed: Duration,
    pub violations: Vec<String>,
}

/// Statistics from the config/CLI dead-wire scanner.
#[derive(Debug, Clone, Default)]
pub struct DeadWireStats {
    pub config_structs_found: usize,
    pub cli_structs_found: usize,
    pub tracked_fields: usize,
}

/// Returns the workspace root from `CARGO_MANIFEST_DIR`.
pub fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("tests/blackbox must live two levels under workspace root")
        .to_path_buf()
}

/// Runs all four repository hygiene gates (no in-crate tests, no unauthorized interpreters,
/// core purity / dependency policy, and config/CLI parse -> struct -> consumer dead-wire check).
pub fn run_all_static_checks(root: &Path) -> ScanReport {
    let start = Instant::now();
    let mut violations = Vec::new();

    let rs_files = collect_crate_rs_files(root);
    let manifests = collect_manifests(root);

    violations.extend(scan_no_whitebox_tests(root));
    violations.extend(scan_no_unauthorized_interpreters(root));
    violations.extend(scan_core_purity_and_dep_policy(root));
    let (dead_wire_violations, dead_wire_stats) = scan_config_and_cli_dead_wire(root);
    violations.extend(dead_wire_violations);

    ScanReport {
        scanned_rs_files: rs_files.len(),
        crate_manifests: manifests.len(),
        config_structs_found: dead_wire_stats.config_structs_found,
        cli_structs_found: dead_wire_stats.cli_structs_found,
        tracked_fields: dead_wire_stats.tracked_fields,
        elapsed: start.elapsed(),
        violations,
    }
}

/// Check (a): Zero white-box tests inside `crates/*/src/` and no `crates/*/tests/`.
pub fn scan_no_whitebox_tests(root: &Path) -> Vec<String> {
    let mut violations = Vec::new();
    let crates_dir = root.join("crates");
    let Ok(entries) = fs::read_dir(&crates_dir) else {
        violations.push(format!(
            "missing crates directory: {}",
            crates_dir.display()
        ));
        return violations;
    };

    let mut crate_dirs: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    crate_dirs.sort();

    for crate_dir in crate_dirs {
        let crate_tests = crate_dir.join("tests");
        if crate_tests.exists() {
            violations.push(format!(
                "[whitebox-test] in-crate tests directory forbidden: {}",
                rel_path(root, &crate_tests)
            ));
        }

        let src_dir = crate_dir.join("src");
        if !src_dir.is_dir() {
            continue;
        }
        for rs_file in collect_rs_under(&src_dir) {
            let Ok(raw) = fs::read_to_string(&rs_file) else {
                violations.push(format!("failed to read {}", rs_file.display()));
                continue;
            };
            let stripped = strip_rust_comments_and_strings(&raw);
            for (line, attr) in find_forbidden_test_attrs(&stripped) {
                violations.push(format!(
                    "[whitebox-test] white-box test attribute `{attr}` forbidden in {}:{}",
                    rel_path(root, &rs_file),
                    line
                ));
            }
        }
    }

    violations
}

/// Check (b): Zero unauthorized external interpreters — no `.py`/shell/script files inside
/// `crates/` or `tests/` (excluding `target/` and `.git/`), and no spawning
/// `python`/`bash`/`sh`/`cmd`/`powershell` inside `crates/*/src/`.
pub fn scan_no_unauthorized_interpreters(root: &Path) -> Vec<String> {
    const FORBIDDEN_EXTS: &[&str] = &[
        "py", "pyc", "pyo", "sh", "bash", "zsh", "fish", "rb", "pl", "js", "mjs", "cjs", "ps1",
        "bat", "cmd",
    ];
    const FORBIDDEN_BINS: &[&str] = &[
        "python",
        "python2",
        "python3",
        "bash",
        "sh",
        "zsh",
        "dash",
        "fish",
        "cmd",
        "cmd.exe",
        "powershell",
        "powershell.exe",
        "pwsh",
        "node",
        "nodejs",
        "ruby",
        "perl",
        "env",
    ];

    let mut violations = Vec::new();
    let mut all_files = Vec::new();
    for subdir in ["crates", "tests"] {
        let dir = root.join(subdir);
        if dir.is_dir() {
            walk_non_ignored(&dir, &mut all_files);
        }
    }

    for path in &all_files {
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            let lower = ext.to_ascii_lowercase();
            if FORBIDDEN_EXTS.contains(&lower.as_str()) {
                violations.push(format!(
                    "[interpreter] unauthorized external interpreter script forbidden: {}",
                    rel_path(root, path)
                ));
            }
        }
    }

    for rs_file in collect_crate_rs_files(root) {
        let Ok(raw) = fs::read_to_string(&rs_file) else {
            continue;
        };
        let stripped = strip_rust_comments_only(&raw);
        for (line, bin) in find_spawned_literal_commands(&stripped) {
            let base = Path::new(&bin)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(&bin)
                .to_ascii_lowercase();
            if FORBIDDEN_BINS.contains(&base.as_str()) {
                violations.push(format!(
                    "[interpreter] unauthorized interpreter spawn `Command::new(\"{bin}\")` in {}:{}",
                    rel_path(root, &rs_file),
                    line
                ));
            }
        }
    }

    violations
}

/// Check (c): `deskdive-core` purity (zero OS/vendor/SDK deps) + forbidden crate policy.
pub fn scan_core_purity_and_dep_policy(root: &Path) -> Vec<String> {
    const CORE_ALLOWED_DEPS: &[&str] =
        &["futures-core", "serde", "serde_json", "thiserror", "tokio"];
    const CORE_PURE_TOKIO_FEATURES: &[&str] = &["sync"];

    // Forbidden directly in any workspace/crate manifest or as a direct dependency of any `deskdive*` crate.
    const FORBIDDEN_DEP_DIRECT_BAN: &[&str] = &[
        "sonora",
        "sonora-aec3",
        "image",
        "zune-png",
        "image_hasher",
        "turbojpeg",
        "xcap",
        "screencapturekit",
        "enigo",
        "rdev",
        "scap",
        "crossbeam-channel",
        "flume",
        "parking_lot",
        "arc-swap",
        "voice_activity_detector",
        "webrtc-vad",
        "rig-core",
        "async-openai",
        "pipewire-native",
        "agent-client-protocol",
        "str0m",
        "opus",
        "opusic-sys",
        "sqlite-vec",
        "image-webp",
        "smithay-client-toolkit",
        "ratatui",
        "tonic",
        "quinn",
    ];

    // Forbidden anywhere in `Cargo.lock` (not pulled by any approved crate either).
    const FORBIDDEN_DEP_LOCK_GLOBAL_BAN: &[&str] = &[
        "sonora",
        "sonora-aec3",
        "image",
        "zune-png",
        "image_hasher",
        "turbojpeg",
        "xcap",
        "screencapturekit",
        "enigo",
        "rdev",
        "scap",
        "flume",
        "voice_activity_detector",
        "webrtc-vad",
        "rig-core",
        "async-openai",
        "pipewire-native",
        "agent-client-protocol",
        "str0m",
        "opus",
        "opusic-sys",
        "sqlite-vec",
        "image-webp",
        "ratatui",
        "tonic",
    ];

    // OS / vendor / SDK crates that must NEVER enter `deskdive-core` directly or transitively.
    const CORE_FORBIDDEN_TRANSITIVE: &[&str] = &[
        "reqwest",
        "tokio-tungstenite",
        "tungstenite",
        "genai",
        "eventsource-stream",
        "rusqlite",
        "libsqlite3-sys",
        "rmcp",
        "interprocess",
        "figment",
        "directories",
        "keyring",
        "tracing-appender",
        "ffmpeg-sidecar",
        "wasapi",
        "windows-capture",
        "uiautomation",
        "cpal",
        "cidre",
        "x11rb",
        "ashpd",
        "pipewire",
        "pipewire-sys",
        "libspa",
        "libspa-sys",
        "evdev",
        "atspi",
        "winit",
        "tray-icon",
        "cosmic-text",
        "aec3",
        "ringbuf",
        "rubato",
        "earshot",
        "fast_image_resize",
        "jpeg-encoder",
        "tiny-skia",
        "clap",
        "rustls",
        "aws-lc-rs",
        "openssl",
        "hyper",
        "zbus",
        "secret-service",
        "windows-core",
        "windows-sys",
        "objc2",
        "core-foundation",
        "alsa",
        "alsa-sys",
        "libc",
        "mio",
        "socket2",
    ];

    let mut violations = Vec::new();
    let manifests = collect_manifests(root);

    if manifests.is_empty() {
        violations.push("no Cargo.toml manifests found under workspace".to_string());
        return violations;
    }

    for manifest in &manifests {
        let Ok(raw) = fs::read_to_string(manifest) else {
            violations.push(format!("failed to read {}", manifest.display()));
            continue;
        };
        let rel = rel_path(root, manifest);
        let is_core = rel == "crates/deskdive-core/Cargo.toml";
        let deps = parse_cargo_toml_deps(&raw);

        for dep in &deps {
            if FORBIDDEN_DEP_DIRECT_BAN.contains(&dep.name.as_str()) {
                violations.push(format!(
                    "[dep-policy] forbidden crate `{}` declared in {} ([{}])",
                    dep.name, rel, dep.section
                ));
            }

            if dep.name == "cpal" && dep.section.contains("windows") {
                violations.push(format!(
                    "[dep-policy] `cpal` is forbidden on Windows in {} ([{}])",
                    rel, dep.section
                ));
            }
            if dep.name == "keyring" && has_feature(&dep.raw_spec, "cli") {
                violations.push(format!(
                    "[dep-policy] `keyring` feature `cli` forbidden in {rel}"
                ));
            }
            if dep.name == "cidre" && has_feature(&dep.raw_spec, "full") {
                violations.push(format!(
                    "[dep-policy] `cidre` feature `full` forbidden in {rel}"
                ));
            }
            if dep.name == "winit" && has_feature(&dep.raw_spec, "sctk-adwaita") {
                violations.push(format!(
                    "[dep-policy] `winit` feature `sctk-adwaita` forbidden in {rel}"
                ));
            }
            if dep.name == "rubato"
                && (has_feature(&dep.raw_spec, "fft") || has_feature(&dep.raw_spec, "fftw"))
            {
                violations.push(format!(
                    "[dep-policy] `rubato` FFT feature forbidden in {rel}"
                ));
            }
            if rel == "Cargo.toml"
                && (dep.name == "tray-icon" || dep.name == "ffmpeg-sidecar" || dep.name == "rubato")
                && !dep.raw_spec.contains("default-features = false")
            {
                violations.push(format!(
                    "[dep-policy] `{}` must keep `default-features = false` in root Cargo.toml",
                    dep.name
                ));
            }

            if is_core {
                if dep.section.starts_with("target.") {
                    violations.push(format!(
                        "[CorePurity] target-specific dependency `{}` forbidden in deskdive-core ([{}])",
                        dep.name, dep.section
                    ));
                }
                if !CORE_ALLOWED_DEPS.contains(&dep.name.as_str()) {
                    violations.push(format!(
                        "[CorePurity] non-core dependency `{}` forbidden in deskdive-core/Cargo.toml",
                        dep.name
                    ));
                }
                if dep.name == "tokio" {
                    for feat in extract_features(&dep.raw_spec) {
                        if !CORE_PURE_TOKIO_FEATURES.contains(&feat.as_str()) {
                            violations.push(format!(
                                "[CorePurity] `tokio` feature `{feat}` forbidden in deskdive-core (only `sync` allowed)"
                            ));
                        }
                    }
                }
            }
        }
    }

    let lock_path = root.join("Cargo.lock");
    if lock_path.is_file() {
        match fs::read_to_string(&lock_path) {
            Ok(lock_raw) => {
                let lock_graph = parse_cargo_lock(&lock_raw);

                for pkg in lock_graph.keys() {
                    if FORBIDDEN_DEP_LOCK_GLOBAL_BAN.contains(&pkg.as_str()) {
                        violations.push(format!(
                            "[dep-policy] forbidden crate `{pkg}` present in Cargo.lock"
                        ));
                    }
                }

                for ws_crate in [
                    "deskdive-core",
                    "deskdive-platform",
                    "deskdive-adapters",
                    "deskdive",
                ] {
                    if let Some(direct_deps) = lock_graph.get(ws_crate) {
                        for dep in direct_deps {
                            if FORBIDDEN_DEP_DIRECT_BAN.contains(&dep.as_str()) {
                                violations.push(format!(
                                    "[dep-policy] `{ws_crate}` directly depends on forbidden crate `{dep}` in Cargo.lock"
                                ));
                            }
                        }
                    }
                }

                if let Some(core_direct) = lock_graph.get("deskdive-core") {
                    for dep in core_direct {
                        if !CORE_ALLOWED_DEPS.contains(&dep.as_str()) {
                            violations.push(format!(
                                "[CorePurity] `deskdive-core` direct Cargo.lock edge `{dep}` is not pure core"
                            ));
                        }
                    }

                    // Traverse transitive closure of `deskdive-core` excluding workspace-merged
                    // optional edges on `tokio` (whose `sync`-only feature is enforced above on
                    // `deskdive-core/Cargo.toml`).
                    let mut visited = HashSet::new();
                    let mut queue = VecDeque::new();
                    for dep in core_direct {
                        if dep != "tokio" {
                            queue.push_back(dep.clone());
                        }
                    }
                    while let Some(pkg) = queue.pop_front() {
                        if !visited.insert(pkg.clone()) {
                            continue;
                        }
                        if CORE_FORBIDDEN_TRANSITIVE.contains(&pkg.as_str()) {
                            violations.push(format!(
                                "[CorePurity] OS/vendor/SDK crate `{pkg}` reached in `deskdive-core` subgraph"
                            ));
                        }
                        if let Some(nexts) = lock_graph.get(&pkg) {
                            for n in nexts {
                                if !visited.contains(n) {
                                    queue.push_back(n.clone());
                                }
                            }
                        }
                    }
                } else {
                    violations
                        .push("[CorePurity] `deskdive-core` missing from Cargo.lock".to_string());
                }
            }
            Err(err) => violations.push(format!("failed to read Cargo.lock: {err}")),
        }
    }

    violations
}

/// Check (d): Config/CLI `parse -> struct -> consumer` zero dead-wire check.
pub fn scan_config_and_cli_dead_wire(root: &Path) -> (Vec<String>, DeadWireStats) {
    let mut violations = Vec::new();
    let mut stats = DeadWireStats::default();

    let rs_files = collect_crate_rs_files(root);
    let mut stripped_sources: Vec<(PathBuf, String)> = Vec::with_capacity(rs_files.len());
    for file in &rs_files {
        if let Ok(raw) = fs::read_to_string(file) {
            stripped_sources.push((file.clone(), strip_rust_comments_and_strings(&raw)));
        }
    }

    let mut targets: Vec<ExtractedItem> = Vec::new();
    for (path, stripped) in &stripped_sources {
        let rel = rel_path(root, path);
        let extracted = extract_cli_and_config_items(&rel, stripped);
        for item in &extracted {
            match item.kind {
                ItemKind::Cli => stats.cli_structs_found += 1,
                ItemKind::Config => stats.config_structs_found += 1,
            }
            stats.tracked_fields += item.members.len();
        }
        targets.extend(extracted);
    }

    for item in targets {
        for member in &item.members {
            let mut real_consumer_hits = 0usize;
            let mut only_discard_hits = 0usize;

            for (path, stripped) in &stripped_sources {
                let rel = rel_path(root, path);
                let skip_span = if rel == item.file {
                    Some((item.decl_start, item.decl_end))
                } else {
                    None
                };

                let (hits, discards) = count_member_consumption(
                    stripped,
                    &item.name,
                    &member.name,
                    member.is_enum_variant,
                    member.parent_variant.as_deref(),
                    skip_span,
                );
                real_consumer_hits += hits;
                only_discard_hits += discards;
            }

            if real_consumer_hits == 0 {
                let label = match item.kind {
                    ItemKind::Cli => "CLI",
                    ItemKind::Config => "Config",
                };
                if only_discard_hits > 0 {
                    violations.push(format!(
                        "[dead-wire] {label} member `{}.{}` in {}:{} is only silenced (`let _ = ...`) and never consumed",
                        item.name, member.name, item.file, member.line
                    ));
                } else {
                    violations.push(format!(
                        "[dead-wire] {label} member `{}.{}` in {}:{} has zero runtime consumers",
                        item.name, member.name, item.file, member.line
                    ));
                }
            }
        }
    }

    (violations, stats)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ItemKind {
    Cli,
    Config,
}

#[derive(Debug, Clone)]
struct ExtractedMember {
    name: String,
    line: usize,
    is_enum_variant: bool,
    parent_variant: Option<String>,
}

#[derive(Debug, Clone)]
struct ExtractedItem {
    kind: ItemKind,
    name: String,
    file: String,
    decl_start: usize,
    decl_end: usize,
    members: Vec<ExtractedMember>,
}

fn extract_cli_and_config_items(rel_file: &str, stripped: &str) -> Vec<ExtractedItem> {
    let mut items = Vec::new();
    let bytes = stripped.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut pending_attrs = String::new();

    while i < len {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }

        if bytes[i] == b'#'
            && bytes.get(i + 1) == Some(&b'[')
            && let Some(end) = find_matching_bracket(bytes, i + 1)
        {
            pending_attrs.push_str(&stripped[i..=end]);
            pending_attrs.push('\n');
            i = end + 1;
            continue;
        }

        if starts_with_keyword(stripped, i, "pub") {
            let mut j = i + 3;
            while j < len && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if bytes.get(j) == Some(&b'(')
                && let Some(close) = find_matching_paren(bytes, j)
            {
                j = close + 1;
            }
            while j < len && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if starts_with_keyword(stripped, j, "struct")
                || starts_with_keyword(stripped, j, "enum")
            {
                if let Some((item, next_idx)) =
                    try_parse_item(rel_file, stripped, j, &pending_attrs)
                {
                    items.push(item);
                    pending_attrs.clear();
                    i = next_idx;
                    continue;
                }
                pending_attrs.clear();
                i = j + 1;
                continue;
            }
        }

        if starts_with_keyword(stripped, i, "struct") || starts_with_keyword(stripped, i, "enum") {
            if let Some((item, next_idx)) = try_parse_item(rel_file, stripped, i, &pending_attrs) {
                items.push(item);
                pending_attrs.clear();
                i = next_idx;
                continue;
            }
            pending_attrs.clear();
        } else if !pending_attrs.is_empty() && bytes[i] != b';' {
            // Clear stale outer attributes if we hit a non-type item (fn/impl/use/const/mod).
            if starts_with_keyword(stripped, i, "fn")
                || starts_with_keyword(stripped, i, "impl")
                || starts_with_keyword(stripped, i, "use")
                || starts_with_keyword(stripped, i, "const")
                || starts_with_keyword(stripped, i, "static")
                || starts_with_keyword(stripped, i, "mod")
                || starts_with_keyword(stripped, i, "trait")
                || starts_with_keyword(stripped, i, "type")
                || bytes[i] == b'{'
                || bytes[i] == b'}'
            {
                pending_attrs.clear();
            }
        }

        i = advance_token(bytes, i);
    }

    items
}

fn try_parse_item(
    rel_file: &str,
    stripped: &str,
    kw_idx: usize,
    attrs: &str,
) -> Option<(ExtractedItem, usize)> {
    let is_struct = starts_with_keyword(stripped, kw_idx, "struct");
    let is_enum = starts_with_keyword(stripped, kw_idx, "enum");
    if !is_struct && !is_enum {
        return None;
    }

    let derives = extract_derives(attrs);
    let has_clap = derives
        .iter()
        .any(|d| matches!(d.as_str(), "Parser" | "Args" | "Subcommand"));
    let has_deserialize = derives.iter().any(|d| d == "Deserialize");

    let mut pos = kw_idx + if is_struct { 6 } else { 4 };
    let bytes = stripped.as_bytes();
    while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
        pos += 1;
    }
    let name = read_ident(stripped, pos)?;
    pos += name.len();

    let is_config_crate = rel_file.starts_with("crates/deskdive-adapters/")
        || rel_file.starts_with("crates/deskdive/");
    let lower_file = rel_file.to_ascii_lowercase();
    let lower_name = name.to_ascii_lowercase();
    let is_config_named = lower_name.ends_with("config")
        || lower_name.ends_with("settings")
        || lower_name == "routing"
        || lower_name == "control"
        || lower_name == "boundaries"
        || lower_name == "ui"
        || lower_file.contains("config");

    let kind = if has_clap {
        ItemKind::Cli
    } else if is_config_crate && has_deserialize && is_config_named && is_struct {
        ItemKind::Config
    } else {
        return None;
    };

    // Advance to `{` (skip generics / where clauses). Stop if `;` appears first (tuple/unit struct).
    while pos < bytes.len() {
        if bytes[pos] == b'{' {
            break;
        }
        if bytes[pos] == b';' {
            return None;
        }
        pos += 1;
    }
    let brace_open = pos;
    let brace_close = find_matching_brace(bytes, brace_open)?;
    let body = &stripped[brace_open + 1..brace_close];
    let base_line = line_at_offset(stripped, brace_open + 1);

    let members = if is_struct {
        parse_struct_fields(body, base_line)
    } else {
        parse_enum_variants(body, base_line)
    };

    Some((
        ExtractedItem {
            kind,
            name,
            file: rel_file.to_string(),
            decl_start: kw_idx,
            decl_end: brace_close + 1,
            members,
        },
        brace_close + 1,
    ))
}

fn parse_struct_fields(body: &str, base_line: usize) -> Vec<ExtractedMember> {
    let mut members = Vec::new();
    let bytes = body.as_bytes();
    let mut i = 0usize;
    let mut depth_brace = 0usize;
    let mut depth_paren = 0usize;
    let mut depth_bracket = 0usize;
    let mut line = base_line;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        if b == b'#'
            && bytes.get(i + 1) == Some(&b'[')
            && depth_brace == 0
            && let Some(end) = find_matching_bracket(bytes, i + 1)
        {
            line += body[i..=end].bytes().filter(|&c| c == b'\n').count();
            i = end + 1;
            continue;
        }
        match b {
            b'{' => depth_brace += 1,
            b'}' => depth_brace = depth_brace.saturating_sub(1),
            b'(' => depth_paren += 1,
            b')' => depth_paren = depth_paren.saturating_sub(1),
            b'[' => depth_bracket += 1,
            b']' => depth_bracket = depth_bracket.saturating_sub(1),
            _ => {}
        }

        if depth_brace == 0 && depth_paren == 0 && depth_bracket == 0 && is_ident_start(b) {
            if starts_with_keyword(body, i, "pub") {
                i += 3;
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    if bytes[i] == b'\n' {
                        line += 1;
                    }
                    i += 1;
                }
                if bytes.get(i) == Some(&b'(')
                    && let Some(close) = find_matching_paren(bytes, i)
                {
                    line += body[i..=close].bytes().filter(|&c| c == b'\n').count();
                    i = close + 1;
                }
                continue;
            }
            if let Some(ident) = read_ident(body, i) {
                let mut k = i + ident.len();
                while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                    k += 1;
                }
                if bytes.get(k) == Some(&b':') && bytes.get(k + 1) != Some(&b':') {
                    members.push(ExtractedMember {
                        name: ident,
                        line,
                        is_enum_variant: false,
                        parent_variant: None,
                    });
                    // Skip rest of this field until top-level `,`
                    i = k + 1;
                    while i < bytes.len() {
                        match bytes[i] {
                            b'\n' => line += 1,
                            b'{' => depth_brace += 1,
                            b'}' => depth_brace = depth_brace.saturating_sub(1),
                            b'(' => depth_paren += 1,
                            b')' => depth_paren = depth_paren.saturating_sub(1),
                            b'[' => depth_bracket += 1,
                            b']' => depth_bracket = depth_bracket.saturating_sub(1),
                            b'<' => {
                                // angle brackets for generic types
                                let mut ang = 1usize;
                                i += 1;
                                while i < bytes.len() && ang > 0 {
                                    match bytes[i] {
                                        b'\n' => line += 1,
                                        b'<' => ang += 1,
                                        b'>' => ang -= 1,
                                        _ => {}
                                    }
                                    i += 1;
                                }
                                continue;
                            }
                            b',' if depth_brace == 0 && depth_paren == 0 && depth_bracket == 0 => {
                                i += 1;
                                break;
                            }
                            _ => {}
                        }
                        i += 1;
                    }
                    continue;
                }
            }
        }
        i += 1;
    }

    members
}

fn parse_enum_variants(body: &str, base_line: usize) -> Vec<ExtractedMember> {
    let mut members = Vec::new();
    let bytes = body.as_bytes();
    let mut i = 0usize;
    let mut depth_brace = 0usize;
    let mut depth_paren = 0usize;
    let mut depth_bracket = 0usize;
    let mut line = base_line;
    let mut expecting_variant = true;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'#'
            && bytes.get(i + 1) == Some(&b'[')
            && depth_brace == 0
            && let Some(end) = find_matching_bracket(bytes, i + 1)
        {
            line += body[i..=end].bytes().filter(|&c| c == b'\n').count();
            i = end + 1;
            continue;
        }
        if depth_brace == 0 && depth_paren == 0 && depth_bracket == 0 {
            if expecting_variant
                && is_ident_start(b)
                && let Some(variant) = read_ident(body, i)
            {
                members.push(ExtractedMember {
                    name: variant.clone(),
                    line,
                    is_enum_variant: true,
                    parent_variant: None,
                });
                i += variant.len();
                expecting_variant = false;
                // Also check if variant has inline struct payload `{ field: Type }`
                let mut look = i;
                while look < bytes.len() && bytes[look].is_ascii_whitespace() {
                    look += 1;
                }
                if bytes.get(look) == Some(&b'{')
                    && let Some(close) = find_matching_brace(bytes, look)
                {
                    let inner_line = line + body[i..=look].bytes().filter(|&c| c == b'\n').count();
                    let mut inner_fields = parse_struct_fields(&body[look + 1..close], inner_line);
                    for f in &mut inner_fields {
                        f.parent_variant = Some(variant.clone());
                    }
                    members.extend(inner_fields);
                    line += body[i..=close].bytes().filter(|&c| c == b'\n').count();
                    i = close + 1;
                }
                continue;
            }
            if b == b',' {
                expecting_variant = true;
            }
        }

        match b {
            b'{' => depth_brace += 1,
            b'}' => depth_brace = depth_brace.saturating_sub(1),
            b'(' => depth_paren += 1,
            b')' => depth_paren = depth_paren.saturating_sub(1),
            b'[' => depth_bracket += 1,
            b']' => depth_bracket = depth_bracket.saturating_sub(1),
            _ => {}
        }
        i += 1;
    }

    members
}

fn count_member_consumption(
    stripped: &str,
    type_name: &str,
    member: &str,
    is_enum_variant: bool,
    parent_variant: Option<&str>,
    skip_span: Option<(usize, usize)>,
) -> (usize, usize) {
    let mut hits = 0usize;
    let mut discards = 0usize;
    let bytes = stripped.as_bytes();
    let len = bytes.len();

    if is_enum_variant {
        let mut idx = 0usize;
        while let Some(pos) = stripped[idx..].find(member) {
            let abs = idx + pos;
            idx = abs + member.len();
            if let Some((s, e)) = skip_span
                && abs >= s
                && abs < e
            {
                continue;
            }
            let prev_ok = abs == 0 || !is_ident_continue(bytes[abs - 1]);
            let next_ok =
                abs + member.len() >= len || !is_ident_continue(bytes[abs + member.len()]);
            if !prev_ok || !next_ok {
                continue;
            }
            // Must appear as `::Variant` or `Variant {` / `Variant(` / `Variant =>`
            let before = stripped[..abs].trim_end();
            let after = stripped[abs + member.len()..].trim_start();
            let is_qualified = before.ends_with("::");
            let is_match_or_ctor =
                after.starts_with('{') || after.starts_with('(') || after.starts_with("=>");
            if is_qualified || is_match_or_ctor {
                hits += 1;
            }
        }
        return (hits, discards);
    }

    // Struct field:
    // 1. `.field` access (not `.field(` method call unless closure, and check `let _ = ...field`).
    let mut idx = 0usize;
    while let Some(pos) = stripped[idx..].find(member) {
        let abs = idx + pos;
        idx = abs + member.len();
        if let Some((s, e)) = skip_span
            && abs >= s
            && abs < e
        {
            continue;
        }
        let next_ok = abs + member.len() >= len || !is_ident_continue(bytes[abs + member.len()]);
        if !next_ok {
            continue;
        }
        let before = stripped[..abs].trim_end();
        let after = stripped[abs + member.len()..].trim_start();

        if before.ends_with('.') && !before.ends_with("..") {
            // Check whether this line is `let _ = <expr>.field;`
            let line_start = stripped[..abs].rfind('\n').map_or(0, |p| p + 1);
            let line_prefix = stripped[line_start..abs].trim_start();
            if line_prefix.starts_with("let _ =") || line_prefix.starts_with("let _=") {
                discards += 1;
            } else if !after.starts_with('(') {
                hits += 1;
            }
        } else if abs == 0 || !is_ident_continue(bytes[abs - 1]) {
            // Destructuring pattern: `TypeName { ..., field, ... }`, `Self { ..., field, ... }`,
            // or `TypeName::Variant { ..., field, ... }`
            if after.starts_with(',') || after.starts_with('}') || after.starts_with(':') {
                let ctx_start = abs.saturating_sub(240);
                let ctx = &stripped[ctx_start..abs];
                let variant_match = parent_variant.is_some_and(|v| {
                    ctx.contains(&format!("{v} {{")) || ctx.contains(&format!("::{v} {{"))
                });
                let looks_like_destructure = (ctx.contains(&format!("{type_name} {{"))
                    || ctx.contains("Self {")
                    || variant_match)
                    && !ctx.contains("Default for");
                if looks_like_destructure && !after.starts_with(": ") {
                    hits += 1;
                }
            }
        }
    }

    (hits, discards)
}

fn extract_derives(attrs: &str) -> Vec<String> {
    let mut derives = Vec::new();
    let mut idx = 0usize;
    while let Some(pos) = attrs[idx..].find("derive") {
        let abs = idx + pos;
        idx = abs + 6;
        let rest = attrs[idx..].trim_start();
        if let Some(after_paren) = rest.strip_prefix('(')
            && let Some(end) = after_paren.find(')')
        {
            for raw_item in after_paren[..end].split(',') {
                let item = raw_item.trim();
                if let Some(last) = item.rsplit("::").next() {
                    let clean = last.trim();
                    if !clean.is_empty() {
                        derives.push(clean.to_string());
                    }
                }
            }
        }
    }
    derives
}

fn find_forbidden_test_attrs(stripped: &str) -> Vec<(usize, String)> {
    let mut found = Vec::new();
    let bytes = stripped.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut line = 1usize;

    while i < len {
        if bytes[i] == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        if bytes[i] == b'#' {
            let mut j = i + 1;
            while j < len && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if bytes.get(j) == Some(&b'[')
                && let Some(close) = find_matching_bracket(bytes, j)
            {
                let inner = &stripped[j + 1..close];
                let compact: String = inner.chars().filter(|c| !c.is_whitespace()).collect();
                if compact == "test" || compact.ends_with("::test") {
                    found.push((line, format!("#[{compact}]")));
                } else if let Some(cfg_arg) = compact
                    .strip_prefix("cfg(")
                    .and_then(|s| s.strip_suffix(')'))
                    && contains_ident_token(cfg_arg, "test")
                {
                    found.push((line, format!("#[cfg({cfg_arg})]")));
                }
                line += stripped[i..=close].bytes().filter(|&c| c == b'\n').count();
                i = close + 1;
                continue;
            }
        }
        i += 1;
    }

    found
}

fn contains_ident_token(haystack: &str, needle: &str) -> bool {
    let mut cur = String::new();
    for ch in haystack.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            cur.push(ch);
        } else {
            if cur == needle {
                return true;
            }
            cur.clear();
        }
    }
    cur == needle
}

fn find_spawned_literal_commands(stripped: &str) -> Vec<(usize, String)> {
    let mut results = Vec::new();
    let bytes = stripped.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut line = 1usize;

    while i < len {
        if bytes[i] == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        if starts_with_keyword(stripped, i, "Command") {
            let mut j = i + 7;
            while j < len && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if stripped[j..].starts_with("::") {
                j += 2;
                while j < len && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if starts_with_keyword(stripped, j, "new") {
                    j += 3;
                    while j < len && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if bytes.get(j) == Some(&b'(') {
                        j += 1;
                        while j < len && bytes[j].is_ascii_whitespace() {
                            j += 1;
                        }
                        if bytes.get(j) == Some(&b'"')
                            && let Some((lit, _end)) = read_string_literal(stripped, j)
                        {
                            results.push((line, lit));
                        }
                    }
                }
            }
        }
        i += 1;
    }

    results
}

fn read_string_literal(src: &str, quote_idx: usize) -> Option<(String, usize)> {
    let bytes = src.as_bytes();
    let mut i = quote_idx + 1;
    let mut out = String::new();
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && let Some(&next) = bytes.get(i + 1)
        {
            out.push(next as char);
            i += 2;
            continue;
        }
        if bytes[i] == b'"' {
            return Some((out, i + 1));
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    None
}

/// Strips `//` and nested `/* ... */` comments, preserving line count. String literals stay intact.
fn strip_rust_comments_only(src: &str) -> String {
    strip_rust_impl(src, false)
}

/// Strips `//`, nested `/* ... */`, and string/raw-string/char literals, preserving line count.
fn strip_rust_comments_and_strings(src: &str) -> String {
    strip_rust_impl(src, true)
}

fn strip_rust_impl(src: &str, strip_strings: bool) -> String {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;

    while i < len {
        // Line comment `//`
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            out.push_str("  ");
            i += 2;
            while i < len && bytes[i] != b'\n' {
                out.push(' ');
                i += 1;
            }
            continue;
        }

        // Block comment `/* ... */` (supports nesting)
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let mut depth = 1usize;
            out.push_str("  ");
            i += 2;
            while i < len && depth > 0 {
                if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                    depth += 1;
                    out.push_str("  ");
                    i += 2;
                } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    depth -= 1;
                    out.push_str("  ");
                    i += 2;
                } else if bytes[i] == b'\n' {
                    out.push('\n');
                    i += 1;
                } else {
                    out.push(' ');
                    i += 1;
                }
            }
            continue;
        }

        // Raw string `r"..."`, `r#"..."#`, `br#"..."#`, `cr#"..."#`
        if let Some((prefix_len, hashes)) = detect_raw_string_start(bytes, i) {
            let open_quote = i + prefix_len + hashes;
            if strip_strings {
                for _ in i..=open_quote {
                    out.push(' ');
                }
            } else {
                out.push_str(&src[i..=open_quote]);
            }
            i = open_quote + 1;
            while i < len {
                if bytes[i] == b'"'
                    && i + 1 + hashes <= len
                    && bytes[i + 1..i + 1 + hashes].iter().all(|&b| b == b'#')
                {
                    if strip_strings {
                        for _ in 0..=hashes {
                            out.push(' ');
                        }
                    } else {
                        out.push_str(&src[i..=i + hashes]);
                    }
                    i += 1 + hashes;
                    break;
                }
                if bytes[i] == b'\n' {
                    out.push('\n');
                } else if strip_strings {
                    out.push(' ');
                } else {
                    out.push(bytes[i] as char);
                }
                i += 1;
            }
            continue;
        }

        // Normal string `"..."` (or `b"..."` / `c"..."`)
        if bytes[i] == b'"' {
            out.push(if strip_strings { ' ' } else { '"' });
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    if strip_strings {
                        out.push_str("  ");
                    } else {
                        out.push('\\');
                        out.push(bytes[i + 1] as char);
                    }
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    out.push(if strip_strings { ' ' } else { '"' });
                    i += 1;
                    break;
                }
                if bytes[i] == b'\n' {
                    out.push('\n');
                } else if strip_strings {
                    out.push(' ');
                } else {
                    out.push(bytes[i] as char);
                }
                i += 1;
            }
            continue;
        }

        // Char literal `'x'` / `'\''` (without swallowing `'a` lifetimes)
        if strip_strings && bytes[i] == b'\'' {
            if bytes.get(i + 1) == Some(&b'\\') {
                if let Some(rel_end) = src[i + 2..].find('\'')
                    && rel_end <= 8
                    && !src[i + 2..i + 2 + rel_end].contains('\n')
                {
                    for _ in 0..=(rel_end + 2) {
                        out.push(' ');
                    }
                    i += rel_end + 3;
                    continue;
                }
            } else if let Some(ch) = src[i + 1..].chars().next() {
                let after = i + 1 + ch.len_utf8();
                if bytes.get(after) == Some(&b'\'') && ch != '\n' {
                    for _ in i..=after {
                        out.push(' ');
                    }
                    i = after + 1;
                    continue;
                }
            }
        }

        let ch = src[i..].chars().next().expect("valid utf-8 boundary");
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn detect_raw_string_start(bytes: &[u8], i: usize) -> Option<(usize, usize)> {
    if i > 0 && is_ident_continue(bytes[i - 1]) {
        return None;
    }
    let prefix_len = if bytes[i] == b'r' {
        1
    } else if (bytes[i] == b'b' || bytes[i] == b'c') && bytes.get(i + 1) == Some(&b'r') {
        2
    } else {
        return None;
    };

    let mut j = i + prefix_len;
    let mut hashes = 0usize;
    while j < bytes.len() && bytes[j] == b'#' {
        hashes += 1;
        j += 1;
    }
    if bytes.get(j) == Some(&b'"') {
        Some((prefix_len, hashes))
    } else {
        None
    }
}

#[derive(Debug, Clone)]
struct TomlDep {
    section: String,
    name: String,
    raw_spec: String,
}

fn parse_cargo_toml_deps(raw: &str) -> Vec<TomlDep> {
    let mut deps = Vec::new();
    let mut section = String::new();
    let mut pending_key: Option<(String, String)> = None;
    let mut brace_depth = 0i32;
    let mut bracket_depth = 0i32;

    for raw_line in raw.lines() {
        let line = strip_toml_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }

        if let Some((ref key, ref mut buf)) = pending_key {
            buf.push(' ');
            buf.push_str(line);
            brace_depth +=
                count_char_outside_quotes(line, '{') - count_char_outside_quotes(line, '}');
            bracket_depth +=
                count_char_outside_quotes(line, '[') - count_char_outside_quotes(line, ']');
            if brace_depth <= 0 && bracket_depth <= 0 {
                deps.push(TomlDep {
                    section: section.clone(),
                    name: key.clone(),
                    raw_spec: buf.clone(),
                });
                pending_key = None;
            }
            continue;
        }

        if line.starts_with('[')
            && !line.starts_with("[[")
            && let Some(end) = line.find(']')
        {
            section = line[1..end].trim().to_string();
            continue;
        }

        let is_dep_section = section == "dependencies"
            || section == "dev-dependencies"
            || section == "build-dependencies"
            || section == "workspace.dependencies"
            || (section.starts_with("target.")
                && (section.ends_with(".dependencies")
                    || section.ends_with(".dev-dependencies")
                    || section.ends_with(".build-dependencies")));

        if !is_dep_section {
            continue;
        }

        if let Some((lhs, rhs)) = line.split_once('=') {
            let lhs = lhs.trim();
            let dep_name = lhs
                .strip_suffix(".workspace")
                .unwrap_or(lhs)
                .trim_matches('"')
                .trim_matches('\'')
                .to_string();
            let rhs = rhs.trim();
            brace_depth = count_char_outside_quotes(rhs, '{') - count_char_outside_quotes(rhs, '}');
            bracket_depth =
                count_char_outside_quotes(rhs, '[') - count_char_outside_quotes(rhs, ']');
            if brace_depth > 0 || bracket_depth > 0 {
                pending_key = Some((dep_name, rhs.to_string()));
            } else {
                deps.push(TomlDep {
                    section: section.clone(),
                    name: dep_name,
                    raw_spec: rhs.to_string(),
                });
            }
        }
    }

    deps
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_dq = false;
    let mut in_sq = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_dq => escaped = true,
            '"' if !in_sq => in_dq = !in_dq,
            '\'' if !in_dq => in_sq = !in_sq,
            '#' if !in_dq && !in_sq => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn count_char_outside_quotes(s: &str, target: char) -> i32 {
    let mut in_dq = false;
    let mut in_sq = false;
    let mut escaped = false;
    let mut count = 0i32;
    for ch in s.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_dq => escaped = true,
            '"' if !in_sq => in_dq = !in_dq,
            '\'' if !in_dq => in_sq = !in_sq,
            c if c == target && !in_dq && !in_sq => count += 1,
            _ => {}
        }
    }
    count
}

fn has_feature(spec: &str, feature: &str) -> bool {
    extract_features(spec).iter().any(|f| f == feature)
}

fn extract_features(spec: &str) -> Vec<String> {
    let mut features = Vec::new();
    let Some(pos) = spec.find("features") else {
        return features;
    };
    let rest = &spec[pos + "features".len()..];
    let Some(open) = rest.find('[') else {
        return features;
    };
    let Some(close) = rest[open..].find(']') else {
        return features;
    };
    for item in rest[open + 1..open + close].split(',') {
        let f = item.trim().trim_matches('"').trim_matches('\'');
        if !f.is_empty() {
            features.push(f.to_string());
        }
    }
    features
}

fn parse_cargo_lock(raw: &str) -> HashMap<String, Vec<String>> {
    let mut graph: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut current_name: Option<String> = None;
    let mut in_deps = false;

    for raw_line in raw.lines() {
        let line = raw_line.trim();
        if line == "[[package]]" {
            if let Some(name) = current_name.take() {
                graph.entry(name).or_default();
            }
            in_deps = false;
            continue;
        }
        if let Some(rest) = line.strip_prefix("name = ") {
            let name = rest.trim_matches('"').to_string();
            graph.entry(name.clone()).or_default();
            current_name = Some(name);
            continue;
        }
        if let Some(rest) = line.strip_prefix("dependencies = [") {
            if let Some(end_bracket) = rest.find(']') {
                for item in rest[..end_bracket].split(',') {
                    let cleaned = item.trim().trim_matches('"');
                    if let Some(dep_pkg) = cleaned.split_whitespace().next()
                        && let Some(ref cur) = current_name
                    {
                        graph
                            .entry(cur.clone())
                            .or_default()
                            .insert(dep_pkg.to_string());
                    }
                }
                in_deps = false;
            } else {
                in_deps = true;
            }
            continue;
        }
        if in_deps {
            if line == "]" {
                in_deps = false;
                continue;
            }
            let cleaned = line.trim_end_matches(',').trim_matches('"');
            if let Some(dep_pkg) = cleaned.split_whitespace().next()
                && let Some(ref cur) = current_name
            {
                graph
                    .entry(cur.clone())
                    .or_default()
                    .insert(dep_pkg.to_string());
            }
        }
    }
    if let Some(name) = current_name {
        graph.entry(name).or_default();
    }

    graph
        .into_iter()
        .map(|(k, v)| (k, v.into_iter().collect()))
        .collect()
}

fn collect_manifests(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let root_manifest = root.join("Cargo.toml");
    if root_manifest.is_file() {
        out.push(root_manifest);
    }
    let crates_dir = root.join("crates");
    if let Ok(entries) = fs::read_dir(crates_dir) {
        let mut dirs: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        for dir in dirs {
            let m = dir.join("Cargo.toml");
            if m.is_file() {
                out.push(m);
            }
        }
    }
    out
}

fn collect_crate_rs_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let crates_dir = root.join("crates");
    if let Ok(entries) = fs::read_dir(crates_dir) {
        let mut dirs: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        for dir in dirs {
            let src = dir.join("src");
            if src.is_dir() {
                out.extend(collect_rs_under(&src));
            }
        }
    }
    out.sort();
    out
}

fn collect_rs_under(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    walk_non_ignored(dir, &mut files);
    files.retain(|p| p.extension().and_then(|e| e.to_str()) == Some("rs"));
    files.sort();
    files
}

fn walk_non_ignored(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut items: Vec<PathBuf> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
    items.sort();
    for path in items {
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if path.is_dir() {
            if name == "target" || name == ".git" {
                continue;
            }
            walk_non_ignored(&path, out);
        } else {
            out.push(path);
        }
    }
}

fn rel_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn line_at_offset(src: &str, offset: usize) -> usize {
    1 + src[..offset].bytes().filter(|&b| b == b'\n').count()
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn starts_with_keyword(src: &str, idx: usize, kw: &str) -> bool {
    let bytes = src.as_bytes();
    if idx > 0 && is_ident_continue(bytes[idx - 1]) {
        return false;
    }
    if !src[idx..].starts_with(kw) {
        return false;
    }
    let after = idx + kw.len();
    after >= bytes.len() || !is_ident_continue(bytes[after])
}

fn read_ident(src: &str, idx: usize) -> Option<String> {
    let bytes = src.as_bytes();
    if idx >= bytes.len() || !is_ident_start(bytes[idx]) {
        return None;
    }
    let mut end = idx + 1;
    while end < bytes.len() && is_ident_continue(bytes[end]) {
        end += 1;
    }
    Some(src[idx..end].to_string())
}

fn advance_token(bytes: &[u8], i: usize) -> usize {
    if i >= bytes.len() {
        return i;
    }
    if is_ident_start(bytes[i]) {
        let mut j = i + 1;
        while j < bytes.len() && is_ident_continue(bytes[j]) {
            j += 1;
        }
        j
    } else {
        i + 1
    }
}

fn find_matching_delim(bytes: &[u8], open_idx: usize, open: u8, close: u8) -> Option<usize> {
    if bytes.get(open_idx) != Some(&open) {
        return None;
    }
    let mut depth = 0usize;
    for (idx, &b) in bytes.iter().enumerate().skip(open_idx) {
        if b == open {
            depth += 1;
        } else if b == close {
            depth -= 1;
            if depth == 0 {
                return Some(idx);
            }
        }
    }
    None
}

fn find_matching_bracket(bytes: &[u8], open_idx: usize) -> Option<usize> {
    find_matching_delim(bytes, open_idx, b'[', b']')
}

fn find_matching_paren(bytes: &[u8], open_idx: usize) -> Option<usize> {
    find_matching_delim(bytes, open_idx, b'(', b')')
}

fn find_matching_brace(bytes: &[u8], open_idx: usize) -> Option<usize> {
    find_matching_delim(bytes, open_idx, b'{', b'}')
}
