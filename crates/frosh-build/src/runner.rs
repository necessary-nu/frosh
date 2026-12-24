use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub const FROSH_CLI_ENV: &str = "FROSH_CLI";
/// Set by `frosh build --embed` to the generated `embedded_assets.rs` module.
pub const FROSH_EMBEDDED_ASSETS_ENV: &str = "FROSH_EMBEDDED_ASSETS";
/// Tells the build script that `frosh build` will cut the client into parts.
pub const FROSH_ISLAND_PARTS_ENV: &str = "FROSH_ISLAND_PARTS";

use crate::island_folders::island_folders;
use crate::islands::{
    DiscoveredIsland, discover_islands, generate_island_registry, generate_islands_manifest,
};
use crate::js_islands::{
    DiscoveredJsIsland, discover_js_islands, format_js_island_rerun_directives,
    generate_js_islands_manifest,
};
use crate::routes::routes_root;
use crate::scss::{CompiledCss, compile_scss_to_file, format_scss_rerun_directives};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildReport {
    pub directives: Vec<String>,
    pub islands: Vec<DiscoveredIsland>,
    pub js_islands: Vec<DiscoveredJsIsland>,
    pub compiled_scss: Vec<CompiledCss>,
    pub is_browser: bool,
}

#[derive(Clone, Debug)]
pub struct Builder {
    manifest_dir: Option<PathBuf>,
    out_dir: Option<PathBuf>,
    target_arch: Option<String>,
    release: Option<bool>,
    scss_pairs: Vec<(PathBuf, PathBuf)>,
    auto_scss: bool,
    emit_cargo_directives: bool,
    require_frosh_cli: bool,
    frosh_cli_override: Option<Option<String>>,
    embedded_assets_override: Option<Option<String>>,
    island_parts_override: Option<bool>,
    parent_args_override: Option<Vec<String>>,
}

impl Default for Builder {
    fn default() -> Self {
        Self::new()
    }
}

impl Builder {
    pub fn new() -> Self {
        Self {
            manifest_dir: None,
            out_dir: None,
            target_arch: None,
            release: None,
            scss_pairs: Vec::new(),
            auto_scss: true,
            emit_cargo_directives: true,
            require_frosh_cli: true,
            frosh_cli_override: None,
            embedded_assets_override: None,
            island_parts_override: None,
            parent_args_override: None,
        }
    }

    pub fn manifest_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.manifest_dir = Some(dir.into());
        self
    }

    pub fn out_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.out_dir = Some(dir.into());
        self
    }

    pub fn target_arch(mut self, arch: impl Into<String>) -> Self {
        self.target_arch = Some(arch.into());
        self
    }

    pub fn release(mut self, release: bool) -> Self {
        self.release = Some(release);
        self
    }

    pub fn scss(mut self, entry: impl Into<PathBuf>, output: impl Into<PathBuf>) -> Self {
        self.scss_pairs.push((entry.into(), output.into()));
        self
    }

    pub fn no_scss(mut self) -> Self {
        self.auto_scss = false;
        self.scss_pairs.clear();
        self
    }

    pub fn emit_cargo_directives(mut self, emit: bool) -> Self {
        self.emit_cargo_directives = emit;
        self
    }

    pub fn require_frosh_cli(mut self, require: bool) -> Self {
        self.require_frosh_cli = require;
        self
    }

    pub fn frosh_cli_env(mut self, value: Option<impl Into<String>>) -> Self {
        self.frosh_cli_override = Some(value.map(Into::into));
        self
    }

    pub fn embedded_assets_env(mut self, value: Option<impl Into<String>>) -> Self {
        self.embedded_assets_override = Some(value.map(Into::into));
        self
    }

    #[doc(hidden)]
    pub fn island_parts_override(mut self, in_parts: bool) -> Self {
        self.island_parts_override = Some(in_parts);
        self
    }

    pub fn parent_args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.parent_args_override = Some(args.into_iter().map(Into::into).collect());
        self
    }

    // [spec:frosh:req:cli.build-helper]
    // [spec:frosh:req:cli.guard-cargo-build+1]
    // [spec:frosh:req:cli.embedded-assets-cfg]
    // [spec:frosh:req:cli.generated-names]
    pub fn run(self) -> io::Result<BuildReport> {
        let frosh_cli_val = match self.frosh_cli_override {
            Some(v) => v,
            None => env::var(FROSH_CLI_ENV).ok(),
        };
        let has_frosh_cli = frosh_cli_val
            .as_deref()
            .is_some_and(|v| !v.trim().is_empty());
        let has_embedded_assets = match self.embedded_assets_override {
            Some(v) => v,
            None => env::var(FROSH_EMBEDDED_ASSETS_ENV).ok(),
        }
        .is_some_and(|v| !v.trim().is_empty());

        if self.require_frosh_cli && !has_frosh_cli {
            let parent_args = match self.parent_args_override {
                Some(args) => Some(args),
                None => find_cargo_args(parent_id(), read_process),
            };
            if let Some(subcmd) = parent_args
                .as_deref()
                .and_then(extract_cargo_subcommand)
                .filter(|s| is_disallowed_cargo_subcommand(s))
            {
                return Err(io::Error::other(format!(
                    "Frosh apps must be built with `frosh build` or `frosh dev`, not `cargo {subcmd}` \
                     (plain `cargo {subcmd}` skips WASM islands, JS bundling, and the asset manifest). \
                     Use `frosh build` / `frosh dev`, or set `{FROSH_CLI_ENV}=1` to bypass."
                )));
            }
        }

        let manifest_dir = match self.manifest_dir {
            Some(dir) => dir,
            None => PathBuf::from(env::var("CARGO_MANIFEST_DIR").map_err(|_| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "CARGO_MANIFEST_DIR is not set (call Builder::manifest_dir outside build.rs)",
                )
            })?),
        };
        let out_dir = match self.out_dir {
            Some(dir) => dir,
            None => PathBuf::from(env::var("OUT_DIR").map_err(|_| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "OUT_DIR is not set (call Builder::out_dir outside build.rs)",
                )
            })?),
        };
        let target_arch = match self.target_arch {
            Some(arch) => arch,
            None => env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default(),
        };
        let release = self
            .release
            .unwrap_or_else(|| env::var("PROFILE").as_deref() == Ok("release"));
        let is_browser = target_arch == "wasm32";

        fs::create_dir_all(&out_dir)?;

        let mut directives = vec![
            format!("cargo::rerun-if-env-changed={FROSH_CLI_ENV}"),
            "cargo::rustc-check-cfg=cfg(browser)".to_owned(),
            "cargo::rustc-check-cfg=cfg(server)".to_owned(),
            "cargo::rustc-check-cfg=cfg(frosh_cli)".to_owned(),
            if is_browser {
                "cargo::rustc-cfg=browser".to_owned()
            } else {
                "cargo::rustc-cfg=server".to_owned()
            },
        ];
        if has_frosh_cli {
            directives.push("cargo::rustc-cfg=frosh_cli".to_owned());
        }
        directives.push(format!(
            "cargo::rerun-if-env-changed={FROSH_EMBEDDED_ASSETS_ENV}"
        ));
        directives.push("cargo::rustc-check-cfg=cfg(frosh_embedded_assets)".to_owned());
        if has_embedded_assets && !is_browser {
            directives.push("cargo::rustc-cfg=frosh_embedded_assets".to_owned());
        }

        let islands = discover_islands(&manifest_dir)?;
        for island in &islands {
            directives.push(format!(
                "cargo::rerun-if-changed={}",
                island.source_file.display()
            ));
        }
        // The routes module changes when an island folder comes or goes. Watching
        // all routes would compile the browser code again after each edit.
        let routes_root = routes_root(&manifest_dir);
        let mut watched = vec![
            manifest_dir.join("src/islands"),
            manifest_dir.join("islands"),
            routes_root.join("mod.rs"),
        ];
        watched.extend(island_folders(&routes_root)?.into_keys());
        for candidate in watched {
            if candidate.exists() {
                directives.push(format!("cargo::rerun-if-changed={}", candidate.display()));
            }
        }

        directives.push(format!(
            "cargo::rerun-if-env-changed={FROSH_ISLAND_PARTS_ENV}"
        ));
        let in_parts = is_browser
            && match self.island_parts_override {
                Some(in_parts) => in_parts,
                None => env::var_os(FROSH_ISLAND_PARTS_ENV).is_some(),
            };
        if in_parts {
            // They tell which function calls which.
            directives.push("cargo::rustc-link-arg-cdylib=--emit-relocs".to_owned());
        }
        let island_registry_src = generate_island_registry(&islands, in_parts);
        let islands_manifest_src = generate_islands_manifest(&islands);
        fs::write(out_dir.join("island_registry.rs"), &island_registry_src)?;
        fs::write(out_dir.join("islands_manifest.rs"), &islands_manifest_src)?;
        fs::write(
            out_dir.join("frosh_generated.rs"),
            format!("{island_registry_src}\n{islands_manifest_src}"),
        )?;

        let js_islands = discover_js_islands(&manifest_dir)?;
        if !js_islands.is_empty() || manifest_dir.join("js_islands").is_dir() {
            for directive in format_js_island_rerun_directives(&manifest_dir, &js_islands) {
                directives
                    .push(directive.replace("cargo:rerun-if-changed=", "cargo::rerun-if-changed="));
            }
            let js_manifest_src = generate_js_islands_manifest(&js_islands);
            fs::write(out_dir.join("js_islands_manifest.rs"), js_manifest_src)?;
        }

        let mut scss_jobs = self.scss_pairs;
        if self.auto_scss && scss_jobs.is_empty() {
            let default_entry = manifest_dir.join("assets/styles.scss");
            if default_entry.is_file() {
                scss_jobs.push((default_entry, manifest_dir.join("static/styles.css")));
            }
        }

        let assets_dir = manifest_dir.join("assets");
        let load_paths = if assets_dir.is_dir() {
            vec![assets_dir]
        } else {
            Vec::new()
        };

        let mut compiled_scss = Vec::new();
        for (entry, output) in scss_jobs {
            let resolved_entry = resolve_rel(&manifest_dir, &entry);
            let resolved_output = resolve_rel(&manifest_dir, &output);
            let compiled =
                compile_scss_to_file(&resolved_entry, &resolved_output, &load_paths, release)?;
            for directive in format_scss_rerun_directives(&compiled) {
                directives
                    .push(directive.replace("cargo:rerun-if-changed=", "cargo::rerun-if-changed="));
            }
            compiled_scss.push(compiled);
        }

        // Cargo would read what comes after a line break as another directive.
        if let Some(line) = directives.iter().find(|line| line.contains(['\n', '\r'])) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("a path has a line break in it, so Cargo cannot watch it: {line:?}"),
            ));
        }
        if self.emit_cargo_directives {
            for line in &directives {
                println!("{line}");
            }
        }

        Ok(BuildReport {
            directives,
            islands,
            js_islands,
            compiled_scss,
            is_browser,
        })
    }
}

fn resolve_rel(base: &Path, p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    }
}

fn is_disallowed_cargo_subcommand(subcmd: &str) -> bool {
    matches!(subcmd, "build" | "b" | "run" | "r" | "install")
}

pub fn extract_cargo_subcommand(args: &[String]) -> Option<&str> {
    let bin = args.first()?;
    let bin_name = Path::new(bin)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(bin);
    if !bin_name.starts_with("cargo") {
        return None;
    }

    let mut i = 1;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg.starts_with('+') {
            i += 1;
            continue;
        }
        if matches!(arg, "-C" | "--color" | "--config" | "-Z" | "--explain") {
            i += 2;
            continue;
        }
        if arg.starts_with('-') {
            i += 1;
            continue;
        }
        return Some(arg);
    }
    None
}

struct Process {
    parent: u32,
    args: Vec<String>,
}

/// The command line of the nearest Cargo above `parent`. A `rustc` wrapper such
/// as kache may start build scripts from a process of its own.
// [spec:frosh:req:cli.guard-cargo-build+1]
fn find_cargo_args(
    parent: u32,
    read_process: impl Fn(u32) -> Option<Process>,
) -> Option<Vec<String>> {
    const MAX_WRAPPERS: usize = 8;
    let mut pid = parent;
    for _ in 0..=MAX_WRAPPERS {
        let process = read_process(pid)?;
        if extract_cargo_subcommand(&process.args).is_some() {
            return Some(process.args);
        }
        pid = process.parent;
    }
    None
}

#[cfg(target_os = "linux")]
fn read_process(pid: u32) -> Option<Process> {
    let cmdline = fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let args = cmdline
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The program's name comes before the state and the parent, in parentheses,
    // and may itself contain spaces and parentheses.
    let (_, state_and_parent) = stat.rsplit_once(')')?;
    let parent = state_and_parent.split_whitespace().nth(1)?.parse().ok()?;
    Some(Process { parent, args })
}

#[cfg(all(unix, not(target_os = "linux")))]
fn read_process(pid: u32) -> Option<Process> {
    let out = std::process::Command::new("ps")
        .args(["-ww", "-o", "ppid=,args=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    let line = String::from_utf8_lossy(&out.stdout);
    let mut words = line.split_whitespace();
    let parent = words.next()?.parse().ok()?;
    let args = words.map(ToOwned::to_owned).collect();
    Some(Process { parent, args })
}

#[cfg(not(unix))]
fn read_process(_pid: u32) -> Option<Process> {
    None
}

#[cfg(unix)]
fn parent_id() -> u32 {
    std::os::unix::process::parent_id()
}

#[cfg(not(unix))]
fn parent_id() -> u32 {
    0
}

// [spec:frosh:req:cli.build-helper]
// [spec:frosh:req:cli.guard-cargo-build+1]
pub fn build() {
    if let Err(err) = Builder::new().run() {
        println!("cargo::error={err}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::{Builder, Process, find_cargo_args, parent_id, read_process};

    static RUNNER_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_project(label: &str) -> (PathBuf, PathBuf) {
        let id = RUNNER_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "frosh_build_runner_{}_{}_{}",
            std::process::id(),
            id,
            label
        ));
        let _ = fs::remove_dir_all(&root);
        let out = root.join("out");
        fs::create_dir_all(root.join("src/islands")).unwrap();
        fs::create_dir_all(root.join("assets")).unwrap();
        fs::write(
            root.join("src/islands/counter.rs"),
            "#[island]\npub fn Counter() {}\n",
        )
        .unwrap();
        fs::write(
            root.join("assets/styles.scss"),
            "$fg: #111;\nbody { color: $fg; }\n",
        )
        .unwrap();
        (root, out)
    }

    // [spec:frosh:req:cli.build-helper/test]
    #[test]
    fn builder_emits_browser_server_cfgs_islands_and_scss() {
        let (root, out) = temp_project("cfgs");

        let server = Builder::new()
            .manifest_dir(&root)
            .out_dir(&out)
            .target_arch("aarch64")
            .release(false)
            .emit_cargo_directives(false)
            .run()
            .expect("server build");
        assert!(!server.is_browser);
        assert!(
            server
                .directives
                .contains(&"cargo::rustc-check-cfg=cfg(browser)".to_owned())
        );
        assert!(
            server
                .directives
                .contains(&"cargo::rustc-check-cfg=cfg(server)".to_owned())
        );
        assert!(
            server
                .directives
                .contains(&"cargo::rustc-cfg=server".to_owned())
        );
        assert!(
            !server
                .directives
                .contains(&"cargo::rustc-cfg=browser".to_owned())
        );
        assert_eq!(server.islands.len(), 1);
        assert_eq!(server.islands[0].component, "Counter");
        assert!(out.join("island_registry.rs").is_file());
        assert!(out.join("islands_manifest.rs").is_file());
        assert!(out.join("frosh_generated.rs").is_file());
        assert!(root.join("static/styles.css").is_file());
        let css = fs::read_to_string(root.join("static/styles.css")).unwrap();
        assert!(css.contains("color: #111"));

        let browser = Builder::new()
            .manifest_dir(&root)
            .out_dir(&out)
            .target_arch("wasm32")
            .release(true)
            .emit_cargo_directives(false)
            .run()
            .expect("browser build");
        assert!(browser.is_browser);
        assert!(
            browser
                .directives
                .contains(&"cargo::rustc-cfg=browser".to_owned())
        );
        assert!(
            !browser
                .directives
                .contains(&"cargo::rustc-cfg=server".to_owned())
        );
        let minified = fs::read_to_string(root.join("static/styles.css")).unwrap();
        assert!(minified.contains("body{color:#111}"));

        let _ = fs::remove_dir_all(&root);
    }

    // [spec:frosh:req:cli.embedded-assets-cfg/test]
    #[test]
    fn embedded_assets_cfg_tracks_embed_server_builds() {
        let (root, out) = temp_project("embed-cfg");
        let run = |arch: &str, module: Option<&str>| {
            Builder::new()
                .manifest_dir(&root)
                .out_dir(&out)
                .target_arch(arch)
                .embedded_assets_env(module)
                .emit_cargo_directives(false)
                .run()
                .expect("build")
                .directives
        };
        let cfg = "cargo::rustc-cfg=frosh_embedded_assets".to_owned();

        let embed = run("aarch64", Some("/abs/dist/embedded_assets.rs"));
        assert!(embed.contains(&cfg));
        assert!(embed.contains(&"cargo::rustc-check-cfg=cfg(frosh_embedded_assets)".to_owned()));
        assert!(embed.contains(&"cargo::rerun-if-env-changed=FROSH_EMBEDDED_ASSETS".to_owned()));

        let plain = run("aarch64", None);
        assert!(!plain.contains(&cfg));
        assert!(plain.contains(&"cargo::rustc-check-cfg=cfg(frosh_embedded_assets)".to_owned()));

        assert!(!run("wasm32", Some("/abs/dist/embedded_assets.rs")).contains(&cfg));

        let _ = fs::remove_dir_all(&root);
    }

    // [spec:frosh:req:cli.guard-cargo-build+1/test]
    #[test]
    fn guard_rejects_cargo_build_and_allows_check_cli() {
        let (root, out) = temp_project("guard");

        for disallowed in [
            vec!["cargo", "build"],
            vec!["/usr/bin/cargo", "+stable", "-v", "build", "--release"],
            vec!["cargo", "-C", "app", "b"],
            vec!["cargo", "run"],
            vec!["cargo", "--offline", "r"],
        ] {
            let err = Builder::new()
                .manifest_dir(&root)
                .out_dir(&out)
                .target_arch("aarch64")
                .frosh_cli_env(None::<&str>)
                .parent_args(disallowed.clone())
                .emit_cargo_directives(false)
                .run()
                .expect_err(&format!("expected {disallowed:?} to be rejected"));
            assert!(
                err.to_string().contains("frosh build"),
                "error should direct user to frosh build: {err}"
            );
        }

        for allowed in [
            vec!["cargo", "check"],
            vec!["cargo", "test", "--workspace"],
            vec!["cargo", "clippy", "--all-targets"],
            vec!["cargo", "doc"],
        ] {
            Builder::new()
                .manifest_dir(&root)
                .out_dir(&out)
                .target_arch("aarch64")
                .frosh_cli_env(None::<&str>)
                .parent_args(allowed.clone())
                .emit_cargo_directives(false)
                .run()
                .unwrap_or_else(|e| panic!("expected {allowed:?} to be allowed, got {e}"));
        }

        let via_cli = Builder::new()
            .manifest_dir(&root)
            .out_dir(&out)
            .target_arch("aarch64")
            .frosh_cli_env(Some("build"))
            .parent_args(["cargo", "build", "--release"])
            .emit_cargo_directives(false)
            .run()
            .expect("cargo build with FROSH_CLI=build must succeed");
        assert!(
            via_cli
                .directives
                .contains(&"cargo::rustc-cfg=frosh_cli".to_owned())
        );

        let _ = fs::remove_dir_all(&root);
    }

    // [spec:frosh:req:cli.guard-cargo-build+1/test]
    #[test]
    fn the_guard_sees_cargo_behind_a_wrapper() -> Result<(), String> {
        struct Report {
            wrapped: Option<Vec<String>>,
            nested: Option<Vec<String>>,
            without_cargo: Option<Vec<String>>,
        }

        fn produce() -> Report {
            let started_by = |processes: &[&str]| {
                find_cargo_args(0, |pid| {
                    let args = processes.get(pid as usize)?;
                    Some(Process {
                        parent: pid + 1,
                        args: args.split(' ').map(ToOwned::to_owned).collect(),
                    })
                })
            };
            Report {
                wrapped: started_by(&["/shims/kache", "sh -c kache", "/bin/cargo build", "zsh"]),
                nested: started_by(&["cargo check", "/target/xtask", "cargo run -p xtask"]),
                without_cargo: started_by(&["/shims/kache", "zsh"]),
            }
        }

        fn assert_report(
            Report {
                wrapped,
                nested,
                without_cargo,
            }: Report,
        ) -> Result<(), String> {
            let nearest = |found: &Option<Vec<String>>| found.as_ref().map(|args| args.join(" "));
            if nearest(&wrapped).as_deref() != Some("/bin/cargo build") {
                return Err(format!("the wrapper hid Cargo: {wrapped:?}"));
            }
            if nearest(&nested).as_deref() != Some("cargo check") {
                return Err(format!("expected the nearest Cargo, got {nested:?}"));
            }
            if without_cargo.is_some() {
                return Err(format!("found Cargo in {without_cargo:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    #[cfg(unix)]
    #[test]
    fn processes_report_their_parent_and_arguments() -> Result<(), String> {
        struct Report {
            parent: Option<u32>,
            expected_parent: u32,
            args: Vec<String>,
        }

        fn produce() -> Report {
            let (parent, args) = read_process(std::process::id())
                .map(|process| (process.parent, process.args))
                .unzip();
            Report {
                parent,
                expected_parent: parent_id(),
                args: args.unwrap_or_default(),
            }
        }

        fn assert_report(
            Report {
                parent,
                expected_parent,
                args,
            }: Report,
        ) -> Result<(), String> {
            if parent != Some(expected_parent) {
                return Err(format!("expected parent {expected_parent}, got {parent:?}"));
            }
            if !args.iter().any(|arg| arg.contains("frosh_build")) {
                return Err(format!("not this test's command line: {args:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
