use std::collections::{BTreeMap, BTreeSet};
use std::env::consts::EXE_SUFFIX;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use frosh_build::{FROSH_EMBEDDED_ASSETS_ENV, FROSH_ISLAND_PARTS_ENV, JsFrameworkAdapter};
use frosh_server::{CLIENT_NAME, client_runtime_js, content_hash};
use serde::{Deserialize, Serialize};

use crate::cargo_messages::compile_server;
use crate::client_js::minify_client_js;
use crate::client_sources::client_sources;
use crate::client_toolchain::{ChosenToolchain, ClientToolchain, choose_client_toolchain};
use crate::dist_dir::elsewhere_note;
use crate::island_parts::{IslandFiles, PARTS_DIR, add_loader, cut_out_islands, splits_islands};
use crate::js_bundle::{JsBundler, bundle_js_islands_detailed};
use crate::js_inputs::js_sources;
use crate::metadata::{Workspace, cargo_metadata, read_metadata};
pub use crate::precompress::generate_embedded_module;
use crate::precompress::precompress_assets;
pub use crate::runner::{CommandRunner, CommandSpec, SystemRunner};
use crate::wasm_opt::optimize_wasm;

const ASSETS_DIR: &str = "assets";
const MANIFEST_FILE: &str = "frosh-assets.json";

/// Holds everything of a build that nothing reads once it is over.
fn work_dir(out_dir: &Path) -> PathBuf {
    out_dir.join(".frosh")
}

#[derive(Clone, Debug)]
pub struct BuildConfig {
    pub project_dir: PathBuf,
    pub out_dir: PathBuf,
    pub release: bool,
    pub embed: bool,
    pub static_dir: PathBuf,
    pub assets_dir: PathBuf,
    pub scss_entrypoints: Vec<PathBuf>,
    pub runtime_js: Option<PathBuf>,
    pub js_bundler: JsBundler,
    pub js_adapter: JsFrameworkAdapter,
    /// Only a release looks at this.
    pub client_toolchain: ClientToolchain,
}

impl BuildConfig {
    pub fn for_project(project_dir: impl Into<PathBuf>) -> Self {
        let root = project_dir.into();
        Self {
            out_dir: root.join("dist"),
            static_dir: root.join("static"),
            assets_dir: root.join("assets"),
            scss_entrypoints: Vec::new(),
            project_dir: root,
            release: false,
            embed: false,
            runtime_js: None,
            js_bundler: JsBundler::Auto,
            js_adapter: JsFrameworkAdapter::Auto,
            client_toolchain: ClientToolchain::Auto,
        }
    }

    /// Build steps run in the project directory, so a relative path handed to
    /// one of them would name a different place than it does here.
    pub(crate) fn absolute(&self) -> io::Result<Self> {
        Ok(Self {
            project_dir: std::path::absolute(&self.project_dir)?,
            out_dir: std::path::absolute(&self.out_dir)?,
            ..self.clone()
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestEntry {
    pub hashed_path: String,
    pub hash: String,
    pub size: usize,
    /// Precompressed siblings written beside the asset, by `Content-Encoding`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub encodings: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildManifest {
    pub entries: BTreeMap<String, ManifestEntry>,
    /// Fingerprints of what the islands were built from, by path from the
    /// manifest. A starting app warns if they have changed.
    #[serde(default)]
    pub sources: BTreeMap<String, Option<String>>,
}

#[derive(Clone, Debug)]
pub struct BuildOutput {
    pub pkg_dir: PathBuf,
    pub assets_dir: PathBuf,
    pub manifest_path: PathBuf,
    pub manifest: BuildManifest,
    pub embedded_module_path: Option<PathBuf>,
    /// The one for this machine, if Cargo's configuration names several build targets
    /// and this machine's is one of them.
    pub server_binary: Option<PathBuf>,
    /// What people should know about the build, such as why a release is larger than
    /// it has to be.
    pub notes: Vec<String>,
}

/// The steps of a build that run a command, in order.
#[derive(Clone, Debug)]
pub struct BuildPlan {
    /// Has the project's toolchain choose the versions that `Cargo.lock` lacks. A
    /// nightly might choose some that need a newer compiler than the project has.
    pub lock_packages: Option<CommandSpec>,
    pub compile_wasm: CommandSpec,
    /// What compiles it instead of the project's toolchain.
    pub client_nightly: Option<String>,
    /// What `compile_wasm` makes, for `package_wasm` to work on.
    pub wasm: PathBuf,
    pub package_wasm: CommandSpec,
    /// The script that `package_wasm` makes to start the module.
    pub glue: PathBuf,
    /// The module that `package_wasm` makes.
    pub packaged_wasm: PathBuf,
    /// Whether it is then cut into parts.
    pub splits_islands: bool,
    pub compile_server: CommandSpec,
    /// Where the server is, unless Cargo says otherwise when it compiles it. `None`
    /// for an app that leaves its server to another crate.
    pub server_binary: Option<PathBuf>,
    /// As those of `BuildOutput`.
    pub notes: Vec<String>,
    pub(crate) workspace: Workspace,
}

/// The source files of `artifact` and of every crate it has from disk, as far as
/// Cargo compiled any.
pub(crate) fn sources_of(artifact: &Path) -> io::Result<Vec<PathBuf>> {
    let dep_info = fs::read_to_string(artifact.with_extension("d"))?;
    // A rule of a makefile, in which a space inside a path is escaped.
    let (_, sources) = dep_info.split_once(": ").unwrap_or_default();
    let sources = sources.replace("\\ ", "\0");
    Ok(sources
        .split_whitespace()
        .map(|source| PathBuf::from(source.replace('\0', " ")))
        .collect())
}

// [spec:frosh:req:cli.dual-target-build+2]
// [spec:frosh:req:cli.wasm-release-profile+1]
// [spec:frosh:req:cli.lib-name]
// [spec:frosh:req:cli.server-binary+1]
// [spec:frosh:req:cli.app-package]
pub fn plan_build_commands(
    config: &BuildConfig,
    embedded_module: Option<&Path>,
) -> io::Result<BuildPlan> {
    let wasm_profile = if config.release {
        "wasm-release"
    } else {
        "debug"
    };
    let workspace: Workspace = read_metadata(&mut cargo_metadata(&config.project_dir))?;
    let package = workspace.app_in(&config.project_dir)?;
    let lib_name = package.client_library()?.replace('-', "_");
    let server = package.server_binary()?;
    let server = server.map(|name| format!("{name}{EXE_SUFFIX}"));
    let wasm_input = workspace
        .target_dir
        .join("wasm32-unknown-unknown")
        .join(wasm_profile)
        .join(format!("{lib_name}.wasm"));
    let pkg_dir = work_dir(&config.out_dir).join("pkg");

    let name_app = ["--package".to_owned(), package.id.clone()];
    let mut wasm_args = vec![
        "build".to_owned(),
        "--target".to_owned(),
        "wasm32-unknown-unknown".to_owned(),
        "--lib".to_owned(),
    ];
    wasm_args.extend(name_app.clone());
    if config.release {
        wasm_args.push("--profile".to_owned());
        wasm_args.push("wasm-release".to_owned());
        if !workspace.has_wasm_release_profile() {
            for cfg in [
                "profile.wasm-release.inherits=\"release\"",
                "profile.wasm-release.opt-level=\"z\"",
                "profile.wasm-release.lto=true",
                "profile.wasm-release.codegen-units=1",
                "profile.wasm-release.panic=\"abort\"",
            ] {
                wasm_args.push("--config".to_owned());
                wasm_args.push(cfg.to_owned());
            }
        }
    }

    let toolchain = match config.release {
        true => &config.client_toolchain,
        false => &ClientToolchain::Project,
    };
    let ChosenToolchain { nightly, note } = choose_client_toolchain(toolchain, package)?;
    let lock_packages = nightly.is_some().then(|| CommandSpec {
        program: "cargo".to_owned(),
        args: ["fetch", "--target", "wasm32-unknown-unknown"]
            .map(str::to_owned)
            .to_vec(),
        cwd: config.project_dir.clone(),
        env: BTreeMap::new(),
    });
    let splits_islands = splits_islands(config, package)?;
    if splits_islands {
        // The functions are told apart by their names.
        wasm_args.push("--config".to_owned());
        wasm_args.push("profile.wasm-release.strip=false".to_owned());
    }
    let mut compile_wasm = plan_wasm_command(config, wasm_args, nightly.as_deref());
    if splits_islands {
        let in_parts = (FROSH_ISLAND_PARTS_ENV.to_owned(), "1".to_owned());
        compile_wasm.env.extend([in_parts]);
    }
    let mut bindgen_args = vec![
        wasm_input.to_string_lossy().into_owned(),
        "--target".to_owned(),
        "web".to_owned(),
        "--out-dir".to_owned(),
        pkg_dir.to_string_lossy().into_owned(),
        "--out-name".to_owned(),
        CLIENT_NAME.to_owned(),
        "--no-typescript".to_owned(),
    ];
    if splits_islands {
        // wasm-opt removes all of this in the end.
        let kept = ["--keep-lld-exports", "--keep-debug", "--no-demangle"];
        bindgen_args.extend(kept.map(str::to_owned));
    } else if config.release {
        // Not `strip = true` in the Cargo profile: that also removes the list
        // of WebAssembly features, by which wasm-bindgen decides what to write.
        bindgen_args.push("--remove-name-section".to_owned());
        bindgen_args.push("--remove-producers-section".to_owned());
    }
    let package_wasm = CommandSpec {
        program: "wasm-bindgen".to_owned(),
        args: bindgen_args,
        cwd: config.project_dir.clone(),
        env: BTreeMap::new(),
    };

    let packaged_wasm = pkg_dir.join(format!("{CLIENT_NAME}_bg.wasm"));
    let mut native_args = vec!["build".to_owned()];
    if workspace.leaves_out(package) {
        native_args.extend(name_app);
    }
    if config.release {
        native_args.push("--release".to_owned());
    }
    let mut native_env = BTreeMap::new();
    native_env.insert("FROSH_CLI".to_owned(), "build".to_owned());
    if let Some(module_path) = embedded_module {
        native_env.insert(
            FROSH_EMBEDDED_ASSETS_ENV.to_owned(),
            module_path.to_string_lossy().into_owned(),
        );
    }
    let compile_server = CommandSpec {
        program: "cargo".to_owned(),
        args: native_args,
        cwd: config.project_dir.clone(),
        env: native_env,
    };

    let profile = if config.release { "release" } else { "debug" };
    Ok(BuildPlan {
        lock_packages,
        compile_wasm,
        client_nightly: nightly,
        wasm: wasm_input,
        package_wasm,
        glue: pkg_dir.join(format!("{CLIENT_NAME}.js")),
        packaged_wasm,
        splits_islands,
        compile_server,
        server_binary: server.map(|file| workspace.target_dir.join(profile).join(file)),
        notes: note.into_iter().collect(),
        workspace,
    })
}

// [spec:frosh:req:cli.std-for-size]
fn plan_wasm_command(
    config: &BuildConfig,
    cargo_args: Vec<String>,
    nightly: Option<&str>,
) -> CommandSpec {
    let (program, args) = match nightly {
        None => ("cargo", cargo_args),
        Some(nightly) => {
            // Not `cargo +nightly`: the first `cargo` on the PATH need not be the
            // one of rustup, and no other knows this argument.
            let mut args = ["run", nightly, "cargo"].map(str::to_owned).to_vec();
            args.extend(cargo_args);
            args.push("-Zbuild-std=std,panic_abort".to_owned());
            args.push("-Zbuild-std-features=optimize_for_size".to_owned());
            ("rustup", args)
        }
    };
    CommandSpec {
        program: program.to_owned(),
        args,
        cwd: config.project_dir.clone(),
        env: BTreeMap::from([("FROSH_CLI".to_owned(), "build".to_owned())]),
    }
}

/// The app may need another compiler than the nightly, and the error of that one
/// does not say where it comes from.
// [spec:frosh:req:cli.std-for-size]
fn compile_wasm(plan: &BuildPlan, runner: &dyn CommandRunner) -> io::Result<()> {
    if let Some(command) = &plan.lock_packages {
        runner.run(command)?;
    }
    let outcome = runner.run(&plan.compile_wasm);
    let Some(nightly) = &plan.client_nightly else {
        return outcome;
    };
    outcome.map_err(|err| {
        io::Error::new(
            err.kind(),
            format!(
                "cannot compile the client with {nightly}: {err}\n\n\
                 A release uses this nightly for the client only. If the app needs another one, or\n\
                 the toolchain of the project, set `client-nightly` to its name, or to `false`, under\n\
                 `[package.metadata.frosh]` in Cargo.toml"
            ),
        )
    })
}

fn hashed_rel_path(rel_url: &str, hash: &str) -> String {
    let trimmed = rel_url.trim_start_matches('/');
    let path = Path::new(trimmed);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("asset");
    let hashed_file = match path.extension().and_then(|e| e.to_str()) {
        Some(ext) if !ext.is_empty() => format!("{stem}.{hash}.{ext}"),
        _ => format!("{stem}.{hash}"),
    };
    match path.parent().and_then(|p| p.to_str()) {
        Some(parent) if !parent.is_empty() => format!("{parent}/{hashed_file}"),
        _ => hashed_file,
    }
}

pub(crate) fn collect_dir_files(current: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    if !current.is_dir() {
        return Ok(());
    }
    let mut entries: Vec<PathBuf> = fs::read_dir(current)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            collect_dir_files(&path, out)?;
        } else if path.is_file() {
            out.push(path);
        }
    }
    Ok(())
}

fn write_asset(
    assets_dir: &Path,
    url_path: &str,
    bytes: &[u8],
    preserve_name: bool,
    manifest: &mut BuildManifest,
) -> io::Result<PathBuf> {
    let hash = content_hash(bytes);
    let rel_dest = if preserve_name {
        url_path.trim_start_matches('/').to_owned()
    } else {
        hashed_rel_path(url_path, &hash)
    };
    let dest = assets_dir.join(&rel_dest);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&dest, bytes)?;
    manifest.entries.insert(
        url_path.to_owned(),
        ManifestEntry {
            hashed_path: format!("/{rel_dest}"),
            hash,
            size: bytes.len(),
            encodings: Vec::new(),
        },
    );
    Ok(dest)
}

fn remove_dir_if_present(dir: &Path) -> io::Result<()> {
    match fs::remove_dir_all(dir) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        outcome => outcome,
    }
}

/// Puts `replacement` in the place of `dir`, which goes to `previous`. Only
/// the two renames leave `dir` missing, so a server reading from it has no
/// time to notice.
fn replace_dir(dir: &Path, replacement: &Path, previous: &Path) -> io::Result<()> {
    if dir.exists() {
        fs::rename(dir, previous)?;
    }
    fs::rename(replacement, dir)?;
    remove_dir_if_present(previous)
}

/// As `fs::canonicalize`, for a path that need not exist.
pub(crate) fn resolve_path(path: &Path) -> io::Result<PathBuf> {
    let missing = match fs::canonicalize(path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => err,
        outcome => return outcome,
    };
    let mut resolved = resolve_path(path.parent().ok_or(missing)?)?;
    match path.file_name() {
        Some(name) => resolved.push(name),
        // The path ends in `..`.
        None => {
            resolved.pop();
        }
    }
    Ok(resolved)
}

/// A build replaces what is in its output directory.
// [spec:frosh:req:cli.output-dir-guard]
pub(crate) fn check_out_dir(config: &BuildConfig) -> io::Result<()> {
    let refuse = |why: String| {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "cannot build into {}: {why}. Choose another --out-dir",
                config.out_dir.display()
            ),
        ))
    };
    let out_dir = resolve_path(&config.out_dir)?;
    if resolve_path(&config.project_dir)?.starts_with(&out_dir) {
        return refuse("the project is in it".to_owned());
    }
    let sources =
        ["src", "routes", "islands", "js_islands"].map(|dir| config.project_dir.join(dir));
    for dir in sources
        .iter()
        .chain([&config.assets_dir, &config.static_dir])
    {
        let source = resolve_path(&std::path::absolute(dir)?)?;
        if out_dir.starts_with(&source) || source.starts_with(&out_dir) {
            return refuse(format!("{} holds the project's own files", dir.display()));
        }
    }
    if out_dir.join(ASSETS_DIR).exists() && !out_dir.join(MANIFEST_FILE).is_file() {
        return refuse(format!(
            "it has an `{ASSETS_DIR}` directory that no finished frosh build wrote"
        ));
    }
    Ok(())
}

// [spec:frosh:req:routing.generated-module+1]
pub(crate) fn sync_generated_routes_module(project_dir: &Path) -> io::Result<()> {
    match frosh_build::write_routes_module(project_dir) {
        Ok(_) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(err) => Err(err),
    }
}

/// A client that is complete, while a server may be serving the one before it.
pub(crate) struct StagedClient {
    pub(crate) manifest: BuildManifest,
    pub(crate) notes: Vec<String>,
    pub(crate) scripts: BTreeSet<PathBuf>,
}

impl StagedClient {
    /// Puts it in the place of that one, whose files are gone afterwards.
    // [spec:frosh:req:cli.staged-output]
    pub(crate) fn publish(&self, config: &BuildConfig) -> io::Result<()> {
        let work_dir = work_dir(&config.out_dir);
        replace_dir(
            &config.out_dir.join(ASSETS_DIR),
            &work_dir.join(ASSETS_DIR),
            &work_dir.join("previous"),
        )?;
        write_manifest(config, &self.manifest)
    }
}

/// Expects `plan.compile_wasm` to have run.
// [spec:frosh:req:cli.staged-output]
pub(crate) fn stage_client(
    config: &BuildConfig,
    plan: &BuildPlan,
    runner: &dyn CommandRunner,
) -> io::Result<StagedClient> {
    let work_dir = work_dir(&config.out_dir);
    let pkg_dir = work_dir.join("pkg");
    let staged_dir = work_dir.join(ASSETS_DIR);
    remove_dir_if_present(&work_dir)?;
    fs::create_dir_all(&pkg_dir)?;
    fs::create_dir_all(&staged_dir)?;
    let runtime = work_dir.join("runtime.js");
    match &config.runtime_js {
        Some(path) => fs::write(&runtime, fs::read(path)?)?,
        None => fs::write(&runtime, client_runtime_js())?,
    }
    let mut notes = Vec::new();
    runner.run(&plan.package_wasm)?;
    if config.release {
        let islands = match plan.splits_islands {
            true => cut_out_islands(&plan.wasm, &plan.packaged_wasm)?,
            false => IslandFiles::new(),
        };
        let files: BTreeSet<_> = islands.values().flatten().collect();
        for module in [&plan.packaged_wasm].into_iter().chain(files) {
            notes.extend(optimize_wasm(module, runner)?);
        }
        if !islands.is_empty() {
            add_loader(&plan.glue, &islands)?;
        }
    }
    if config.release
        && let Err(err) = minify_client_js(&runtime, &plan.glue, config.js_bundler, runner)
    {
        notes.push(format!(
            "the client's JavaScript is larger than it has to be: {err}"
        ));
    }

    let mut manifest = BuildManifest::default();
    write_asset(
        &staged_dir,
        "/_frosh/runtime.js",
        &fs::read(&runtime)?,
        false,
        &mut manifest,
    )?;

    let mut pkg_files = Vec::new();
    collect_dir_files(&pkg_dir, &mut pkg_files)?;
    for file in pkg_files {
        let rel = file
            .strip_prefix(&pkg_dir)
            .map_err(io::Error::other)?
            .to_string_lossy()
            .replace('\\', "/");
        let bytes = fs::read(&file)?;
        let preserve = ["snippets", PARTS_DIR]
            .iter()
            .any(|dir| rel.split_once('/').is_some_and(|(first, _)| first == *dir));
        write_asset(
            &staged_dir,
            &format!("/_frosh/{rel}"),
            &bytes,
            preserve,
            &mut manifest,
        )?;
    }

    for (rel, file) in frosh_build::published_files(&config.static_dir)? {
        let bytes = fs::read(&file)?;
        write_asset(
            &staged_dir,
            &format!("/{rel}"),
            &bytes,
            false,
            &mut manifest,
        )?;
    }

    // [spec:frosh:req:assets.scss-compile]
    let scss_entries = if config.scss_entrypoints.is_empty() {
        frosh_build::discover_default_scss_entrypoints(&config.assets_dir)
    } else {
        config.scss_entrypoints.clone()
    };
    let load_paths = if config.assets_dir.is_dir() {
        vec![config.assets_dir.clone()]
    } else {
        Vec::new()
    };
    for entry in &scss_entries {
        let compiled = frosh_build::compile_scss_file(entry, &load_paths, config.release)?;
        let stem = entry
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("styles");
        write_asset(
            &staged_dir,
            &format!("/{stem}.css"),
            compiled.css.as_bytes(),
            false,
            &mut manifest,
        )?;
    }

    // [spec:frosh:req:islands.js-bundle+1]
    let bundled_js = bundle_js_islands_detailed(
        &config.project_dir,
        &work_dir,
        config.js_bundler,
        config.js_adapter,
        config.release,
        runner,
    )?;
    for item in &bundled_js {
        let bytes = fs::read(&item.path)?;
        write_asset(
            &staged_dir,
            &item.url_path,
            &bytes,
            item.is_chunk,
            &mut manifest,
        )?;
    }

    if config.release {
        precompress_assets(&staged_dir, &mut manifest)?;
    }
    let scripts = scripts_of(config)?;
    manifest.sources = client_sources(config, plan, &scripts)?;
    Ok(StagedClient {
        manifest,
        notes,
        scripts,
    })
}

/// What the JavaScript islands are built from.
pub(crate) fn scripts_of(config: &BuildConfig) -> io::Result<BTreeSet<PathBuf>> {
    js_sources(
        &config.project_dir,
        &work_dir(&config.out_dir),
        config.js_bundler,
    )
}

fn write_manifest(config: &BuildConfig, manifest: &BuildManifest) -> io::Result<()> {
    let json = serde_json::to_string_pretty(manifest).map_err(io::Error::other)?;
    fs::write(config.out_dir.join(MANIFEST_FILE), json)
}

/// Records that the client is up to date with its sources as they are. An edit
/// may leave it so, and a starting app would warn of it nonetheless.
// [spec:frosh:req:cli.stale-assets-warning+3]
pub(crate) fn confirm_client(
    config: &BuildConfig,
    plan: &BuildPlan,
    scripts: &BTreeSet<PathBuf>,
) -> io::Result<()> {
    let manifest = fs::read(config.out_dir.join(MANIFEST_FILE))?;
    let mut manifest: BuildManifest =
        serde_json::from_slice(&manifest).map_err(io::Error::other)?;
    let sources = client_sources(config, plan, scripts)?;
    if manifest.sources == sources {
        return Ok(());
    }
    manifest.sources = sources;
    write_manifest(config, &manifest)
}

// [spec:frosh:req:cli.dual-target-build+2]
// [spec:frosh:req:cli.single-binary-output+1]
// [spec:frosh:req:cli.output-dir]
pub fn run_build(config: &BuildConfig, runner: &dyn CommandRunner) -> io::Result<BuildOutput> {
    let config = &config.absolute()?;
    check_out_dir(config)?;
    sync_generated_routes_module(&config.project_dir)?;

    let embedded_module_path = config
        .embed
        .then(|| config.out_dir.join("embedded_assets.rs"));
    let plan = plan_build_commands(config, embedded_module_path.as_deref())?;

    compile_wasm(&plan, runner)?;
    let client = stage_client(config, &plan, runner)?;
    client.publish(config)?;
    let manifest = client.manifest;

    let assets_dir = config.out_dir.join(ASSETS_DIR);
    if let Some(ref module_path) = embedded_module_path {
        let module_src = generate_embedded_module(&assets_dir, &manifest)?;
        fs::write(module_path, module_src)?;
    }

    let servers = compile_server(runner, &plan, &mut |_| {})?;
    let elsewhere = elsewhere_note(config)?;

    Ok(BuildOutput {
        pkg_dir: work_dir(&config.out_dir).join("pkg"),
        assets_dir,
        manifest_path: config.out_dir.join(MANIFEST_FILE),
        manifest,
        embedded_module_path,
        server_binary: servers
            .to_report(&config.project_dir)
            .or(plan.server_binary),
        notes: [plan.notes, client.notes, elsewhere.into_iter().collect()].concat(),
    })
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::env::consts::EXE_SUFFIX;
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use frosh_server::ClientBootConfig;

    use super::{
        BuildConfig, BuildManifest, CommandRunner, CommandSpec, plan_build_commands, run_build,
    };
    use crate::client_toolchain::ClientToolchain;
    use crate::js_bundle::JsBundler;
    use crate::metadata::{Workspace, cargo_metadata, read_metadata};

    static TEMP_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_project(name: &str) -> PathBuf {
        let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "frosh_cli_test_{}_{}_{}",
            std::process::id(),
            id,
            name
        ));
        let _ = fs::remove_dir_all(&dir);
        write_package(&dir, name);
        fs::create_dir_all(dir.join("static")).unwrap();
        fs::write(dir.join("static/logo.svg"), b"<svg/>").unwrap();
        dir
    }

    fn write_package(dir: &Path, name: &str) {
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/lib.rs"), "").unwrap();
        fs::write(
            dir.join("Cargo.toml"),
            format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
                 [lib]\ncrate-type = [\"cdylib\", \"rlib\"]\n"
            ),
        )
        .unwrap();
    }

    struct StubRunner {
        recorded: RefCell<Vec<CommandSpec>>,
    }

    impl StubRunner {
        fn new() -> Self {
            Self {
                recorded: RefCell::new(Vec::new()),
            }
        }
    }

    impl CommandRunner for StubRunner {
        fn run(&self, spec: &CommandSpec) -> io::Result<()> {
            self.recorded.borrow_mut().push(spec.clone());
            if spec.program == "wasm-bindgen" {
                let option = |name: &str| {
                    let mut from = spec.args.iter().skip_while(|arg| *arg != name);
                    from.nth(1).unwrap()
                };
                let (out_dir, name) = (spec.cwd.join(option("--out-dir")), option("--out-name"));
                fs::create_dir_all(&out_dir)?;
                let glue = "export default function() {}";
                fs::write(out_dir.join(format!("{name}.js")), glue)?;
                fs::write(out_dir.join(format!("{name}_bg.wasm")), b"\0asm\x01\0\0\0")?;
            }
            let mut args = spec.args.iter();
            if let Some(file) = args.find_map(|arg| arg.strip_prefix("--outfile=")) {
                fs::write(file, "/* minified */")?;
            }
            Ok(())
        }
    }

    // [spec:frosh:req:cli.dual-target-build+2/test]
    #[test]
    fn dual_target_build_runs_pipeline_and_manifest() {
        let root = temp_project("demo-app");

        let mut cfg = BuildConfig::for_project(&root);
        cfg.release = true;
        cfg.js_bundler = JsBundler::Esbuild;
        cfg.client_toolchain = ClientToolchain::Project;
        let runner = StubRunner::new();
        let output = run_build(&cfg, &runner).unwrap();
        assert!(output.notes.is_empty());

        let cmds = runner.recorded.borrow();
        assert_eq!(cmds.len(), 6);
        assert_eq!(cmds[0].program, "cargo");
        assert_eq!(
            cmds[0].env.get("FROSH_CLI").map(String::as_str),
            Some("build")
        );
        assert!(cmds[0].args.contains(&"wasm32-unknown-unknown".to_owned()));
        assert!(cmds[0].args.contains(&"--profile".to_owned()));
        assert!(cmds[0].args.contains(&"wasm-release".to_owned()));
        assert!(
            cmds[0]
                .args
                .contains(&"profile.wasm-release.opt-level=\"z\"".to_owned())
        );
        assert_eq!(cmds[1].program, "wasm-bindgen");
        assert!(cmds[1].args.contains(&"web".to_owned()));
        assert!(cmds[1].args[0].contains("wasm-release"));
        assert_eq!(cmds[2].program, "wasm-opt");
        assert_eq!(cmds[2].args[0], "-Oz");
        assert!(cmds[2].args.contains(&"--enable-bulk-memory".to_owned()));
        assert_eq!([&cmds[3].program, &cmds[4].program], ["esbuild"; 2]);
        assert_eq!(cmds[5].program, "cargo");
        assert_eq!(
            cmds[5].env.get("FROSH_CLI").map(String::as_str),
            Some("build")
        );
        assert_eq!(cmds[5].args[..2], ["build", "--release"]);

        assert!(output.manifest_path.is_file());
        assert!(output.manifest.entries.contains_key("/_frosh/runtime.js"));
        assert!(output.manifest.entries.contains_key("/_frosh/client.js"));
        assert!(
            output
                .manifest
                .entries
                .contains_key("/_frosh/client_bg.wasm")
        );
        assert!(output.manifest.entries.contains_key("/logo.svg"));
        assert!(output.embedded_module_path.is_none());

        for entry in output.manifest.entries.values() {
            let rel = entry.hashed_path.trim_start_matches('/');
            assert!(output.assets_dir.join(rel).is_file());
            assert!(rel.contains(&entry.hash));
        }

        let _ = fs::remove_dir_all(&root);
    }

    // [spec:frosh:req:cli.minified-client-js/test]
    #[test]
    fn only_releases_serve_minified_scripts() -> Result<(), String> {
        const SCRIPTS: [&str; 2] = ["/_frosh/runtime.js", "/_frosh/client.js"];

        struct Report {
            release: Vec<String>,
            debug: Vec<String>,
        }

        fn produce() -> Report {
            let root = temp_project("demo-app");
            let scripts = |release| {
                let config = BuildConfig {
                    release,
                    js_bundler: JsBundler::Esbuild,
                    ..BuildConfig::for_project(&root)
                };
                let output = run_build(&config, &StubRunner::new()).unwrap();
                let files = SCRIPTS.map(|url| &output.manifest.entries[url].hashed_path[1..]);
                let texts = files.map(|file| fs::read_to_string(output.assets_dir.join(file)));
                texts.into_iter().map(Result::unwrap).collect()
            };
            let report = Report {
                release: scripts(true),
                debug: scripts(false),
            };
            let _ = fs::remove_dir_all(&root);
            report
        }

        fn assert_report(Report { release, debug }: Report) -> Result<(), String> {
            if release != ["/* minified */"; 2] {
                return Err(format!("a release serves {release:?}"));
            }
            if !debug[0].contains("export function installClientNav(")
                || debug[1] != "export default function() {}"
            {
                return Err(format!("a debug build serves {debug:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.client-name/test]
    #[test]
    fn apps_may_be_called_runtime() -> Result<(), String> {
        struct Report {
            boot: ClientBootConfig,
            runtime: String,
        }

        fn produce() -> Report {
            let root = temp_project("runtime");
            let config = BuildConfig::for_project(&root);
            let output = run_build(&config, &StubRunner::new()).unwrap();
            let boot = ClientBootConfig::from_build_manifest(&output.manifest_path).unwrap();
            let runtime = output.assets_dir.join(&boot.runtime_js[1..]);
            let runtime = fs::read_to_string(runtime).unwrap();
            let _ = fs::remove_dir_all(&root);
            Report { boot, runtime }
        }

        fn assert_report(Report { boot, runtime }: Report) -> Result<(), String> {
            if !runtime.contains("export function installClientNav(") {
                return Err(format!(
                    "another file took the place of the runtime: {boot:?}"
                ));
            }
            if boot.wasm_js.is_none() || boot.wasm_bg.is_none() {
                return Err(format!("the server does not find the client: {boot:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:assets.precompressed/test]
    #[test]
    fn release_build_precompresses_text_assets() {
        let root = temp_project("precompress");
        let css = "body { color: #111; margin: 0 auto; }\n".repeat(64);
        fs::write(root.join("static/big.css"), &css).unwrap();
        let mut cfg = BuildConfig::for_project(&root);
        cfg.release = true;
        cfg.embed = true;

        let output = run_build(&cfg, &StubRunner::new()).unwrap();

        let big = &output.manifest.entries["/big.css"];
        assert_eq!(big.encodings, ["br", "gzip"]);
        let hashed = output
            .assets_dir
            .join(big.hashed_path.trim_start_matches('/'));
        let mut br = hashed.clone().into_os_string();
        br.push(".br");
        let mut decoded = String::new();
        std::io::Read::read_to_string(
            &mut brotli::Decompressor::new(&fs::read(&br).unwrap()[..], 4096),
            &mut decoded,
        )
        .unwrap();
        assert_eq!(decoded, css);

        assert!(output.manifest.entries["/logo.svg"].encodings.is_empty());

        let module = fs::read_to_string(output.embedded_module_path.unwrap()).unwrap();
        assert!(module.contains("assets = assets.insert(\"/big.css.br\""));
        assert!(module.contains("assets = assets.insert(\"/big.css.gz\""));
        assert!(!module.contains("/logo.svg.br"));

        let debug = run_build(&BuildConfig::for_project(&root), &StubRunner::new()).unwrap();
        assert!(debug.manifest.entries["/big.css"].encodings.is_empty());

        let _ = fs::remove_dir_all(&root);
    }

    // [spec:frosh:req:cli.single-binary-output+1/test]
    #[test]
    fn release_embed_generates_standalone_embedded_assets_module() {
        let root = temp_project("demo-app");
        let mut cfg = BuildConfig::for_project(&root);
        cfg.release = true;
        cfg.embed = true;

        let runner = StubRunner::new();
        let output = run_build(&cfg, &runner).unwrap();

        let module_path = output
            .embedded_module_path
            .expect("embed must generate module");
        assert!(module_path.is_file());
        assert!(module_path.is_absolute());
        let src = fs::read_to_string(&module_path).unwrap();
        assert!(src.contains("pub fn embedded_assets() -> ::frosh::EmbeddedAssets"));
        assert!(src.contains("    assets = assets.insert(\"/logo.svg\", include_bytes!("));
        assert!(src.contains("\"/_frosh/client_bg.wasm\""));
        assert!(src.contains("\"/_frosh/runtime.js\""));
        assert!(src.contains("\"/logo.svg\""));
        assert!(src.contains("include_bytes!("));

        let cmds = runner.recorded.borrow();
        let native = cmds.last().unwrap();
        assert_eq!(
            native.env.get("FROSH_EMBEDDED_ASSETS").map(String::as_str),
            Some(module_path.to_string_lossy().as_ref())
        );

        let dev_plan = plan_build_commands(&BuildConfig::for_project(&root), None).unwrap();
        assert!(!dev_plan.splits_islands);

        let _ = fs::remove_dir_all(&root);
    }

    // [spec:frosh:req:assets.scss-compile/test]
    #[test]
    fn build_compiles_scss_into_fingerprinted_manifest() {
        let root = temp_project("scss-app");
        fs::create_dir_all(root.join("assets/parts")).unwrap();
        fs::write(root.join("assets/parts/theme.scss"), "$accent: #0969da;\n").unwrap();
        fs::write(
            root.join("assets/styles.scss"),
            "@import \"parts/theme.scss\";\na { color: $accent; }\n",
        )
        .unwrap();

        let mut cfg = BuildConfig::for_project(&root);
        cfg.release = true;
        let runner = StubRunner::new();
        let output = run_build(&cfg, &runner).unwrap();

        let css_entry = output
            .manifest
            .entries
            .get("/styles.css")
            .expect("compiled /styles.css in manifest");
        assert!(css_entry.hashed_path.starts_with("/styles."));
        assert!(css_entry.hashed_path.ends_with(".css"));
        let written = fs::read_to_string(
            output
                .assets_dir
                .join(css_entry.hashed_path.trim_start_matches('/')),
        )
        .unwrap();
        assert!(written.contains("a{color:#0969da}"));

        let _ = fs::remove_dir_all(&root);
    }

    // [spec:frosh:req:cli.output-dir/test]
    #[cfg(unix)]
    #[test]
    fn relative_paths_keep_the_wasm_bundle() -> Result<(), String> {
        struct Report {
            default_out_dir: Vec<String>,
            explicit_out_dir: Vec<String>,
        }

        fn relative_to_cwd(path: &Path) -> PathBuf {
            let cwd = std::env::current_dir().unwrap();
            let mut relative: PathBuf = cwd.components().skip(1).map(|_| "..").collect();
            relative.push(path.strip_prefix("/").unwrap());
            relative
        }

        fn produce() -> Report {
            let root = temp_project("demo-app");
            // Deeper than the working directory: from a shallower one, the
            // same run of `..` stops at `/` and finds the right place anyway.
            let depth = std::env::current_dir().unwrap().components().count();
            let project = root.join("nested/".repeat(depth));
            write_package(&project, "demo-app");
            let build = |out_dir: Option<PathBuf>| {
                let mut cfg = BuildConfig::for_project(relative_to_cwd(&project));
                if let Some(dir) = out_dir {
                    cfg.out_dir = dir;
                }
                let output = run_build(&cfg, &StubRunner::new()).unwrap();
                output.manifest.entries.into_keys().collect()
            };
            let report = Report {
                default_out_dir: build(None),
                explicit_out_dir: build(Some(relative_to_cwd(&root.join("out")))),
            };
            let _ = fs::remove_dir_all(&root);
            report
        }

        fn assert_report(
            Report {
                default_out_dir,
                explicit_out_dir,
            }: Report,
        ) -> Result<(), String> {
            for assets in [default_out_dir, explicit_out_dir] {
                if !assets.iter().any(|url| url == "/_frosh/client_bg.wasm") {
                    return Err(format!("the build lost its WASM bundle: {assets:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:islands.js-bundle+1/test]
    #[test]
    fn build_bundles_js_islands_into_client_boot_manifest() {
        let root = temp_project("js-island-app");
        fs::create_dir_all(root.join("js_islands")).unwrap();
        fs::write(
            root.join("js_islands/Chart.js"),
            "export function mount(el) { el.dataset.ok = '1'; }\n",
        )
        .unwrap();

        let mut cfg = BuildConfig::for_project(&root);
        cfg.js_bundler = JsBundler::CopyEsm;
        let runner = StubRunner::new();
        let output = run_build(&cfg, &runner).unwrap();

        let js_entry = output
            .manifest
            .entries
            .get("/_frosh/js/Chart.js")
            .expect("bundled /_frosh/js/Chart.js in manifest");
        assert!(js_entry.hashed_path.starts_with("/_frosh/js/Chart."));
        assert!(js_entry.hashed_path.ends_with(".js"));

        let boot = ClientBootConfig::from_build_manifest(&output.manifest_path)
            .expect("load ClientBootConfig");
        assert_eq!(
            boot.js_islands.get("Chart").map(String::as_str),
            Some(js_entry.hashed_path.as_str())
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cargo_decides_where_a_project_is_built() -> Result<(), String> {
        struct Report {
            root: PathBuf,
            found: [PathBuf; 3],
        }

        fn produce() -> Report {
            let root = fs::canonicalize(temp_project("workspace")).unwrap();
            fs::write(
                root.join("Cargo.toml"),
                "[workspace]\nmembers = [\"member\"]\nexclude = [\"excluded\", \"configured\"]\n",
            )
            .unwrap();
            fs::create_dir_all(root.join("configured/.cargo")).unwrap();
            fs::write(
                root.join("configured/.cargo/config.toml"),
                "[build]\ntarget-dir = \"elsewhere\"\n",
            )
            .unwrap();
            let found = ["member", "excluded", "configured"].map(|name| {
                write_package(&root.join(name), name);
                let mut metadata = cargo_metadata(&root.join(name));
                metadata
                    .env_remove("CARGO_TARGET_DIR")
                    .env_remove("CARGO_BUILD_TARGET_DIR");
                read_metadata::<Workspace>(&mut metadata)
                    .unwrap()
                    .target_dir
            });
            let _ = fs::remove_dir_all(&root);
            Report { root, found }
        }

        fn assert_report(Report { root, found }: Report) -> Result<(), String> {
            let expected = ["target", "excluded/target", "configured/elsewhere"];
            for (found, expected) in found.iter().zip(expected) {
                if *found != root.join(expected) {
                    return Err(format!("looked for {expected} at {found:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.output-dir-guard/test]
    #[test]
    fn builds_never_delete_files_they_did_not_write() -> Result<(), String> {
        struct Attempt {
            out_dir: &'static str,
            error: String,
            ran: usize,
            lost: Vec<&'static str>,
        }

        struct Report {
            refused: Vec<Attempt>,
            default_error: Option<String>,
        }

        const FILES: [&str; 5] = [
            "site/assets/styles.scss",
            "site/src/lib.rs",
            "assets/parent.css",
            "other/assets/theirs.css",
            "other/js/theirs.js",
        ];

        fn produce() -> Report {
            let root = temp_project("out-dirs");
            let project = root.join("site");
            fs::create_dir_all(project.join("static")).unwrap();
            fs::copy(root.join("Cargo.toml"), project.join("Cargo.toml")).unwrap();
            let build = |out_dir: Option<&str>| {
                for file in FILES {
                    fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
                    fs::write(root.join(file), "").unwrap();
                }
                let mut config = BuildConfig::for_project(&project);
                if let Some(out_dir) = out_dir {
                    config.out_dir = project.join(out_dir);
                }
                let runner = StubRunner::new();
                let error = run_build(&config, &runner).err();
                (
                    error.map(|err| err.to_string()),
                    runner.recorded.into_inner().len(),
                )
            };
            let attempt = |out_dir| {
                let (error, ran) = build(Some(out_dir));
                Attempt {
                    out_dir,
                    error: error.unwrap_or_default(),
                    ran,
                    lost: FILES
                        .into_iter()
                        .filter(|file| !root.join(file).is_file())
                        .collect(),
                }
            };
            let report = Report {
                refused: [
                    ".",
                    "..",
                    "assets",
                    "src",
                    "src/out",
                    "static/out",
                    "js_islands",
                    "dist/../../site",
                    "../other",
                ]
                .map(attempt)
                .into(),
                default_error: build(None).0,
            };
            let _ = fs::remove_dir_all(&root);
            report
        }

        fn assert_report(
            Report {
                refused,
                default_error,
            }: Report,
        ) -> Result<(), String> {
            for Attempt {
                out_dir,
                error,
                ran,
                lost,
            } in refused
            {
                if !error.contains("--out-dir") || ran != 0 || !lost.is_empty() {
                    return Err(format!(
                        "building into {out_dir} ran {ran} commands and lost {lost:?}: {error}"
                    ));
                }
            }
            match default_error {
                Some(error) => Err(format!("building into dist failed: {error}")),
                None => Ok(()),
            }
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.staged-output/test]
    #[test]
    fn a_failed_build_keeps_the_previous_assets() -> Result<(), String> {
        struct Report {
            failed: bool,
            missing_after_failure: Vec<String>,
            changed_by_failure: bool,
            leftovers: Vec<String>,
        }

        /// What a server that is running reads.
        fn served(out_dir: &Path) -> Vec<Vec<u8>> {
            let mut files = vec![out_dir.join("frosh-assets.json")];
            super::collect_dir_files(&out_dir.join("assets"), &mut files).unwrap();
            files.iter().map(|file| fs::read(file).unwrap()).collect()
        }

        fn missing_assets(out_dir: &Path) -> Vec<String> {
            let manifest = fs::read(out_dir.join("frosh-assets.json")).unwrap();
            let manifest: BuildManifest = serde_json::from_slice(&manifest).unwrap();
            let paths = manifest
                .entries
                .into_values()
                .map(|entry| entry.hashed_path);
            paths
                .filter(|path| !out_dir.join(format!("assets{path}")).is_file())
                .collect()
        }

        fn produce() -> Report {
            let root = temp_project("half-built");
            fs::create_dir_all(root.join("js_islands")).unwrap();
            fs::write(
                root.join("js_islands/Chart.js"),
                "export function mount() {}\n",
            )
            .unwrap();
            let mut cfg = BuildConfig::for_project(&root);
            cfg.js_bundler = JsBundler::CopyEsm;
            run_build(&cfg, &StubRunner::new()).unwrap();

            // Without a bundler TSX cannot be built, which only comes to
            // light after the WASM and the static files have been written.
            let island = root.join("js_islands/Table.tsx");
            fs::write(&island, "export function mount() {}\n").unwrap();
            fs::write(root.join("js_islands/Chart.js"), "// Edited.\n").unwrap();
            let before = served(&cfg.out_dir);
            let failed = run_build(&cfg, &StubRunner::new()).is_err();
            let changed_by_failure = served(&cfg.out_dir) != before;
            let missing_after_failure = missing_assets(&cfg.out_dir);

            fs::remove_file(island).unwrap();
            run_build(&cfg, &StubRunner::new()).unwrap();
            let leftovers = fs::read_dir(&cfg.out_dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .filter(|name| ![".frosh", "assets", "frosh-assets.json"].contains(&name.as_str()))
                .chain(missing_assets(&cfg.out_dir))
                .collect();
            let _ = fs::remove_dir_all(&root);
            Report {
                failed,
                missing_after_failure,
                changed_by_failure,
                leftovers,
            }
        }

        fn assert_report(
            Report {
                failed,
                missing_after_failure,
                changed_by_failure,
                leftovers,
            }: Report,
        ) -> Result<(), String> {
            if !failed {
                return Err("the broken JS island was accepted".to_owned());
            }
            if !missing_after_failure.is_empty() {
                return Err(format!("a failed build deleted {missing_after_failure:?}"));
            }
            if changed_by_failure {
                return Err("a failed build changed what is served".to_owned());
            }
            if !leftovers.is_empty() {
                return Err(format!("a repaired build left {leftovers:?} behind"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.server-binary+1/test]
    #[test]
    fn cargo_names_the_server_binary() -> Result<(), String> {
        struct Report {
            /// The server's binary, or why there is none, for each of `APPS`.
            found: Vec<Result<Option<PathBuf>, String>>,
            /// What a build in the root of a workspace says.
            in_workspace: String,
        }

        const MAIN: &str = "src/main.rs";
        const HELPER: &str = "src/bin/migrate.rs";
        /// What a manifest says after `name = "my-app"`, and the app's binaries.
        const APPS: [(&str, &[&str]); 6] = [
            (" # the app", &[MAIN]),
            (
                "\n[[bin]]\nname = \"server\"\npath = \"src/main.rs\"",
                &[MAIN],
            ),
            ("\ndefault-run = \"migrate\"", &[MAIN, HELPER]),
            ("", &[MAIN, HELPER]),
            (
                "\n[[bin]]\nname = \"server\"\npath = \"src/main.rs\"",
                &[MAIN, HELPER],
            ),
            ("", &[]),
        ];

        fn produce() -> Report {
            let found = APPS.map(|(rest, binaries)| {
                let root = temp_project("my-app");
                // Edition 2015 finds no other binaries where a manifest lists one.
                let manifest = "lib.crate-type = [\"cdylib\"]\n\
                                [package]\nedition = \"2024\"\nname = \"my-app\"";
                let manifest = format!("{manifest}{rest}\n");
                fs::write(root.join("Cargo.toml"), manifest).unwrap();
                fs::create_dir_all(root.join("src/bin")).unwrap();
                for file in binaries {
                    fs::write(root.join(file), "fn main() {}").unwrap();
                }
                let output = run_build(&BuildConfig::for_project(&root), &StubRunner::new());
                let _ = fs::remove_dir_all(&root);
                let output = output.map_err(|err| err.to_string())?;
                let binary = output.server_binary.as_deref();
                Ok(binary.map(|file| PathBuf::from(file.file_name().unwrap())))
            });
            let root = temp_project("site");
            fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();
            let refusal = run_build(&BuildConfig::for_project(&root), &StubRunner::new());
            let _ = fs::remove_dir_all(&root);
            Report {
                found: found.into(),
                in_workspace: refusal.err().map(|err| err.to_string()).unwrap_or_default(),
            }
        }

        fn assert_report(
            Report {
                found,
                in_workspace,
            }: Report,
        ) -> Result<(), String> {
            let file = |name: &str| Some(PathBuf::from(format!("{name}{EXE_SUFFIX}")));
            let expected = [
                Some(file("my-app")),
                Some(file("server")),
                Some(file("migrate")),
                Some(file("my-app")),
                None,
                Some(None),
            ];
            for ((app, found), expected) in APPS.iter().zip(found).zip(expected) {
                let is_right = match (&found, &expected) {
                    (Ok(found), Some(expected)) => found == expected,
                    (Err(err), None) => ["migrate", "server", "`default-run`"]
                        .iter()
                        .all(|part| err.contains(part)),
                    _ => false,
                };
                if !is_right {
                    return Err(format!("{app:?} has {found:?}"));
                }
            }
            if !in_workspace.contains("--project-dir") {
                return Err(format!("a workspace is no app: {in_workspace:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.lib-name/test]
    #[test]
    fn libraries_may_have_names_of_their_own() -> Result<(), String> {
        struct Report {
            /// What `wasm-bindgen` reads, by what the manifest says of the library.
            packaged: Vec<(&'static str, PathBuf)>,
        }

        const LIBRARIES: [&str; 2] = ["", "name = \"web\"\n"];

        fn produce() -> Report {
            let root = temp_project("my-app");
            let manifest = fs::read_to_string(root.join("Cargo.toml")).unwrap();
            let packaged = LIBRARIES.map(|library| {
                fs::write(root.join("Cargo.toml"), format!("{manifest}{library}")).unwrap();
                let config = BuildConfig::for_project(&root);
                let plan = plan_build_commands(&config, None).unwrap();
                (library, PathBuf::from(&plan.package_wasm.args[0]))
            });
            let _ = fs::remove_dir_all(&root);
            Report {
                packaged: packaged.into(),
            }
        }

        fn assert_report(Report { packaged }: Report) -> Result<(), String> {
            for ((library, wasm), expected) in packaged.iter().zip(["my_app", "web"]) {
                if !wasm.ends_with(format!("debug/{expected}.wasm")) {
                    return Err(format!("with {library:?}, the module is {wasm:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.std-for-size/test]
    #[test]
    fn only_release_clients_use_the_nightly() -> Result<(), String> {
        /// Fails to compile anything.
        struct WrongCompiler;

        impl CommandRunner for WrongCompiler {
            fn run(&self, spec: &CommandSpec) -> io::Result<()> {
                match spec.args.contains(&"build".to_owned()) {
                    true => Err(io::Error::other(format!("{} failed", spec.program))),
                    false => Ok(()),
                }
            }
        }

        struct Report {
            release_lock: Option<String>,
            release_client: String,
            release_server: String,
            debug_lock: Option<String>,
            debug_client: String,
            nightly_error: String,
            project_error: String,
        }

        fn produce() -> Report {
            let root = temp_project("std-for-size");
            let config = |release, client_toolchain| BuildConfig {
                release,
                client_toolchain,
                ..BuildConfig::for_project(&root)
            };
            let nightly = ClientToolchain::Nightly("nightly-x".to_owned());
            let plan = |release| {
                let config = config(release, nightly.clone());
                plan_build_commands(&config, None).unwrap()
            };
            let text = |command: CommandSpec| {
                let words = [&[command.program], &command.args[..]].concat();
                words.join(" ")
            };
            let error = |toolchain| {
                let outcome = run_build(&config(true, toolchain), &WrongCompiler);
                outcome.unwrap_err().to_string()
            };
            let (release, debug) = (plan(true), plan(false));
            let report = Report {
                release_lock: release.lock_packages.map(text),
                release_client: text(release.compile_wasm),
                release_server: text(release.compile_server),
                debug_lock: debug.lock_packages.map(text),
                debug_client: text(debug.compile_wasm),
                nightly_error: error(nightly.clone()),
                project_error: error(ClientToolchain::Project),
            };
            let _ = fs::remove_dir_all(&root);
            report
        }

        fn assert_report(
            Report {
                release_lock,
                release_client,
                release_server,
                debug_lock,
                debug_client,
                nightly_error,
                project_error,
            }: Report,
        ) -> Result<(), String> {
            if !release_client.starts_with("rustup run nightly-x cargo build --target wasm32")
                || !release_client.ends_with(
                    " -Zbuild-std=std,panic_abort -Zbuild-std-features=optimize_for_size",
                )
            {
                return Err(format!("the client is compiled by `{release_client}`"));
            }
            if release_server != "cargo build --release"
                || !debug_client
                    .starts_with("cargo build --target wasm32-unknown-unknown --lib --package ")
            {
                return Err(format!(
                    "the project's toolchain runs `{release_server}` and `{debug_client}`"
                ));
            }
            if !release_lock.is_some_and(|command| command.starts_with("cargo fetch "))
                || debug_lock.is_some()
            {
                return Err("the nightly may choose the versions of packages".to_owned());
            }
            for text in ["rustup failed", "nightly-x", "`client-nightly`"] {
                if !nightly_error.contains(text) {
                    return Err(format!("the error lacks {text}: {nightly_error}"));
                }
            }
            if project_error != "cargo failed" {
                return Err(format!("no nightly was involved: {project_error}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.wasm-release-profile+1/test]
    #[test]
    fn only_the_workspace_root_sets_the_wasm_profile() -> Result<(), String> {
        struct Report {
            gets_defaults: [bool; 2],
            defaults: String,
        }

        fn produce() -> Report {
            let root = temp_project("profiles");
            let member = root.join("member");
            write_package(&member, "member");
            let manifest = fs::read_to_string(member.join("Cargo.toml")).unwrap();
            let profile = "profile.wasm-release.inherits = \"release\"\n";
            fs::write(member.join("Cargo.toml"), format!("{profile}{manifest}")).unwrap();

            let mut config = BuildConfig::for_project(&member);
            config.release = true;
            let args = |workspace: &str| {
                fs::write(root.join("Cargo.toml"), workspace).unwrap();
                let plan = plan_build_commands(&config, None).unwrap();
                plan.compile_wasm.args.join(" ")
            };
            let workspace = "workspace.members = [\"member\"]\n";
            let without = args(workspace);
            let with = args(&format!("{profile}{workspace}"));
            let _ = fs::remove_dir_all(&root);
            Report {
                gets_defaults: [&without, &with].map(|args| args.contains("--config")),
                defaults: without,
            }
        }

        fn assert_report(
            Report {
                gets_defaults: [without, with],
                defaults,
            }: Report,
        ) -> Result<(), String> {
            if !without {
                return Err("a member's own profile, which Cargo ignores, was relied on".to_owned());
            }
            if with {
                return Err("the profile of the workspace was overridden".to_owned());
            }
            if defaults.contains("strip") {
                return Err(format!("wasm-bindgen cannot do with {defaults}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    #[test]
    fn run_build_succeeds_without_expect() -> Result<(), String> {
        struct Report {
            ok: bool,
            runtime_js: Option<String>,
        }

        fn produce() -> Report {
            let root = temp_project("unwind-build-test");
            let cfg = BuildConfig::for_project(&root);
            let runner = StubRunner::new();
            let outcome = run_build(&cfg, &runner);
            let ok = outcome.is_ok();
            let runtime_js = outcome.ok().and_then(|out| {
                let entry = out.manifest.entries.get("/_frosh/runtime.js")?;
                fs::read_to_string(out.assets_dir.join(&entry.hashed_path[1..])).ok()
            });
            let _ = fs::remove_dir_all(&root);
            Report { ok, runtime_js }
        }

        fn assert_report(Report { ok, runtime_js }: Report) -> Result<(), String> {
            if !ok {
                return Err("run_build failed with stub runner".to_owned());
            }
            if !runtime_js.is_some_and(|js| js.contains("export function installClientNav(")) {
                return Err("/_frosh/runtime.js should hold client navigation".to_owned());
            }
            Ok(())
        }

        assert_report(produce())
    }
}
