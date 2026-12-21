use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use frosh_build::{FROSH_EMBEDDED_ASSETS_ENV, JsFrameworkAdapter};
use frosh_server::{ContentEncoding, content_hash, is_compressible_content_type, mime_from_path};
use serde::{Deserialize, Serialize};

use crate::js_bundle::{JsBundler, bundle_js_islands_detailed};

pub const BUNDLED_RUNTIME_JS: &str = include_str!("../../../js/runtime.js");

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
}

pub trait CommandRunner {
    fn run(&self, spec: &CommandSpec) -> io::Result<()>;

    fn run_batch(&self, specs: &[CommandSpec]) -> io::Result<()> {
        for spec in specs {
            self.run(spec)?;
        }
        Ok(())
    }
}

pub struct SystemRunner;

impl CommandRunner for SystemRunner {
    fn run(&self, spec: &CommandSpec) -> io::Result<()> {
        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args).current_dir(&spec.cwd).envs(&spec.env);
        let status = cmd.status()?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "command `{}` exited with status {status}",
                spec.program
            )))
        }
    }

    fn run_batch(&self, specs: &[CommandSpec]) -> io::Result<()> {
        if specs.len() <= 1 {
            return specs.first().map_or(Ok(()), |spec| self.run(spec));
        }
        let workers = thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .min(specs.len());
        let next_idx = AtomicUsize::new(0);
        let first_err: Mutex<Option<io::Error>> = Mutex::new(None);
        thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    loop {
                        if first_err
                            .lock()
                            .expect("batch error lock poisoned")
                            .is_some()
                        {
                            break;
                        }
                        let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                        let Some(spec) = specs.get(idx) else {
                            break;
                        };
                        if let Err(err) = self.run(spec) {
                            let mut slot = first_err.lock().expect("batch error lock poisoned");
                            if slot.is_none() {
                                *slot = Some(err);
                            }
                            break;
                        }
                    }
                });
            }
        });
        if let Some(err) = first_err.into_inner().expect("batch error lock poisoned") {
            return Err(err);
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct BuildConfig {
    pub project_dir: PathBuf,
    pub out_dir: PathBuf,
    pub package_name: Option<String>,
    pub release: bool,
    pub embed: bool,
    pub static_dir: PathBuf,
    pub assets_dir: PathBuf,
    pub scss_entrypoints: Vec<PathBuf>,
    pub runtime_js: Option<PathBuf>,
    pub js_bundler: JsBundler,
    pub js_adapter: JsFrameworkAdapter,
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
            package_name: None,
            release: false,
            embed: false,
            runtime_js: None,
            js_bundler: JsBundler::Auto,
            js_adapter: JsFrameworkAdapter::Auto,
        }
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
}

#[derive(Clone, Debug)]
pub struct BuildOutput {
    pub pkg_dir: PathBuf,
    pub assets_dir: PathBuf,
    pub manifest_path: PathBuf,
    pub manifest: BuildManifest,
    pub embedded_module_path: Option<PathBuf>,
    pub server_binary: PathBuf,
}

pub fn detect_package_name(project_dir: &Path) -> io::Result<String> {
    let manifest_path = project_dir.join("Cargo.toml");
    let contents = fs::read_to_string(&manifest_path)?;
    let mut in_package = false;
    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.starts_with('[') {
            in_package = line == "[package]";
            continue;
        }
        if in_package
            && let Some((k, v)) = line.split_once('=')
            && k.trim() == "name"
        {
            let name = v.trim().trim_matches('"').trim_matches('\'');
            if !name.is_empty() {
                return Ok(name.to_owned());
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        format!("missing [package] name in {}", manifest_path.display()),
    ))
}

fn resolve_target_dir(project_dir: &Path) -> PathBuf {
    if let Ok(explicit) = std::env::var("CARGO_TARGET_DIR")
        && !explicit.trim().is_empty()
    {
        return PathBuf::from(explicit);
    }
    let abs = fs::canonicalize(project_dir).unwrap_or_else(|_| project_dir.to_path_buf());
    let mut cursor = Some(abs.as_path());
    while let Some(dir) = cursor {
        let manifest = dir.join("Cargo.toml");
        if let Ok(text) = fs::read_to_string(&manifest)
            && text.contains("[workspace]")
        {
            return dir.join("target");
        }
        cursor = dir.parent();
    }
    abs.join("target")
}

fn has_custom_wasm_release_profile(project_dir: &Path) -> bool {
    let abs = fs::canonicalize(project_dir).unwrap_or_else(|_| project_dir.to_path_buf());
    let mut cursor = Some(abs.as_path());
    while let Some(dir) = cursor {
        let manifest = dir.join("Cargo.toml");
        if let Ok(text) = fs::read_to_string(&manifest) {
            if text.contains("[profile.wasm-release]") {
                return true;
            }
            if text.contains("[workspace]") {
                break;
            }
        }
        cursor = dir.parent();
    }
    false
}

// [spec:frosh:req:cli.dual-target-build]
pub fn plan_build_commands(
    config: &BuildConfig,
    package_name: &str,
    embedded_module: Option<&Path>,
) -> Vec<CommandSpec> {
    let wasm_profile = if config.release {
        "wasm-release"
    } else {
        "debug"
    };
    let lib_name = package_name.replace('-', "_");
    let target_dir = resolve_target_dir(&config.project_dir);
    let wasm_input = target_dir
        .join("wasm32-unknown-unknown")
        .join(wasm_profile)
        .join(format!("{lib_name}.wasm"));
    let pkg_dir = config.out_dir.join("pkg");

    let mut wasm_args = vec![
        "build".to_owned(),
        "--target".to_owned(),
        "wasm32-unknown-unknown".to_owned(),
        "--lib".to_owned(),
    ];
    if config.release {
        wasm_args.push("--profile".to_owned());
        wasm_args.push("wasm-release".to_owned());
        if !has_custom_wasm_release_profile(&config.project_dir) {
            for cfg in [
                "profile.wasm-release.inherits=\"release\"",
                "profile.wasm-release.opt-level=\"z\"",
                "profile.wasm-release.lto=true",
                "profile.wasm-release.codegen-units=1",
                "profile.wasm-release.panic=\"abort\"",
                "profile.wasm-release.strip=true",
            ] {
                wasm_args.push("--config".to_owned());
                wasm_args.push(cfg.to_owned());
            }
        }
    }

    let mut wasm_env = BTreeMap::new();
    wasm_env.insert("FROSH_CLI".to_owned(), "build".to_owned());

    let mut steps = vec![
        CommandSpec {
            program: "cargo".to_owned(),
            args: wasm_args,
            cwd: config.project_dir.clone(),
            env: wasm_env,
        },
        CommandSpec {
            program: "wasm-bindgen".to_owned(),
            args: vec![
                wasm_input.to_string_lossy().into_owned(),
                "--target".to_owned(),
                "web".to_owned(),
                "--out-dir".to_owned(),
                pkg_dir.to_string_lossy().into_owned(),
                "--no-typescript".to_owned(),
            ],
            cwd: config.project_dir.clone(),
            env: BTreeMap::new(),
        },
    ];

    if config.release {
        let bg_wasm = pkg_dir.join(format!("{lib_name}_bg.wasm"));
        steps.push(CommandSpec {
            program: "wasm-opt".to_owned(),
            args: vec![
                "-Oz".to_owned(),
                "--enable-bulk-memory".to_owned(),
                "--enable-nontrapping-float-to-int".to_owned(),
                "--enable-sign-ext".to_owned(),
                "--enable-mutable-globals".to_owned(),
                "--enable-multivalue".to_owned(),
                "--enable-reference-types".to_owned(),
                "--strip-debug".to_owned(),
                "--strip-producers".to_owned(),
                bg_wasm.to_string_lossy().into_owned(),
                "-o".to_owned(),
                bg_wasm.to_string_lossy().into_owned(),
            ],
            cwd: config.project_dir.clone(),
            env: BTreeMap::new(),
        });
    }

    let mut native_args = vec!["build".to_owned()];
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
    steps.push(CommandSpec {
        program: "cargo".to_owned(),
        args: native_args,
        cwd: config.project_dir.clone(),
        env: native_env,
    });

    steps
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

fn collect_dir_files(current: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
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

// [spec:frosh:req:cli.single-binary-output]
pub fn generate_embedded_module(assets_dir: &Path, manifest: &BuildManifest) -> io::Result<String> {
    let canonical_dir = fs::canonicalize(assets_dir).unwrap_or_else(|_| assets_dir.to_path_buf());
    let mut code = String::from(
        "// Auto-generated by `frosh build --embed`. Do not edit.\n\
         pub fn embedded_assets() -> ::frosh::EmbeddedAssets {\n\
             let mut assets = ::frosh::EmbeddedAssets::default();\n",
    );
    for (url_path, entry) in &manifest.entries {
        let rel = entry.hashed_path.trim_start_matches('/');
        let abs = canonical_dir.join(rel);
        let escaped_abs = abs
            .to_string_lossy()
            .replace('\\', "\\\\")
            .replace('"', "\\\"");
        let escaped_url = url_path.replace('"', "\\\"");
        code.push_str(&format!(
            "    assets = assets.insert(\"{escaped_url}\", include_bytes!(\"{escaped_abs}\"));\n"
        ));
        for encoding in &entry.encodings {
            let Some(suffix) = encoding_suffix(encoding) else {
                continue;
            };
            code.push_str(&format!(
                "    assets = assets.insert(\"{escaped_url}{suffix}\", include_bytes!(\"{escaped_abs}{suffix}\"));\n"
            ));
        }
    }
    code.push_str("    assets\n}\n");
    Ok(code)
}

const PRECOMPRESS_MIN_SIZE: usize = 1024;

fn encoding_suffix(encoding: &str) -> Option<&'static str> {
    [ContentEncoding::Brotli, ContentEncoding::Gzip]
        .into_iter()
        .find(|e| e.as_str() == encoding)
        .map(ContentEncoding::file_suffix)
}

// Compression at maximum quality is too slow for every response (brotli 11
// takes about a second on a 500 KB bundle), so release builds pay it once.
// [spec:frosh:req:assets.precompressed]
fn precompress_assets(assets_dir: &Path, manifest: &mut BuildManifest) -> io::Result<()> {
    struct TargetAsset {
        url_path: String,
        path: PathBuf,
        bytes: Arc<[u8]>,
    }

    let mut targets = Vec::new();
    for (url_path, entry) in &manifest.entries {
        if entry.size < PRECOMPRESS_MIN_SIZE
            || !is_compressible_content_type(mime_from_path(url_path))
        {
            continue;
        }
        let path = assets_dir.join(entry.hashed_path.trim_start_matches('/'));
        let bytes: Arc<[u8]> = fs::read(&path)?.into();
        targets.push(TargetAsset {
            url_path: url_path.clone(),
            path,
            bytes,
        });
    }
    if targets.is_empty() {
        return Ok(());
    }

    let mut jobs: Vec<(usize, ContentEncoding)> = Vec::with_capacity(targets.len() * 2);
    for idx in 0..targets.len() {
        jobs.push((idx, ContentEncoding::Brotli));
        jobs.push((idx, ContentEncoding::Gzip));
    }

    let workers = thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .min(jobs.len());
    let next_job = AtomicUsize::new(0);
    let results: Vec<Mutex<Option<&'static str>>> =
        (0..jobs.len()).map(|_| Mutex::new(None)).collect();
    let first_err: Mutex<Option<io::Error>> = Mutex::new(None);

    thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    if first_err
                        .lock()
                        .expect("precompress error lock poisoned")
                        .is_some()
                    {
                        break;
                    }
                    let job_idx = next_job.fetch_add(1, Ordering::Relaxed);
                    let Some(&(target_idx, encoding)) = jobs.get(job_idx) else {
                        break;
                    };
                    let target = &targets[target_idx];
                    let outcome =
                        compress_at_best(&target.bytes, encoding).and_then(|compressed| {
                            if compressed.len() >= target.bytes.len() {
                                return Ok(None);
                            }
                            let mut sibling = target.path.clone().into_os_string();
                            sibling.push(encoding.file_suffix());
                            fs::write(sibling, compressed)?;
                            Ok(Some(encoding.as_str()))
                        });
                    match outcome {
                        Ok(Some(enc)) => {
                            *results[job_idx]
                                .lock()
                                .expect("precompress result lock poisoned") = Some(enc);
                        }
                        Ok(None) => {}
                        Err(err) => {
                            let mut slot =
                                first_err.lock().expect("precompress error lock poisoned");
                            if slot.is_none() {
                                *slot = Some(err);
                            }
                            break;
                        }
                    }
                }
            });
        }
    });

    if let Some(err) = first_err
        .into_inner()
        .expect("precompress error lock poisoned")
    {
        return Err(err);
    }

    for (job_idx, (target_idx, _)) in jobs.iter().enumerate() {
        if let Some(enc) = results[job_idx]
            .lock()
            .expect("precompress result lock poisoned")
            .take()
            && let Some(entry) = manifest.entries.get_mut(&targets[*target_idx].url_path)
        {
            entry.encodings.push(enc.to_owned());
        }
    }
    Ok(())
}

fn compress_at_best(bytes: &[u8], encoding: ContentEncoding) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    match encoding {
        ContentEncoding::Brotli => {
            let params = brotli::enc::BrotliEncoderParams {
                quality: 11,
                lgwin: 22,
                ..Default::default()
            };
            brotli::BrotliCompress(&mut &bytes[..], &mut out, &params)?;
        }
        ContentEncoding::Gzip => {
            let mut encoder = flate2::write::GzEncoder::new(out, flate2::Compression::best());
            encoder.write_all(bytes)?;
            out = encoder.finish()?;
        }
    }
    Ok(out)
}

// [spec:frosh:req:routing.generated-module]
pub(crate) fn sync_generated_routes_module(project_dir: &Path) -> io::Result<()> {
    match frosh_build::write_routes_module(project_dir, None) {
        Ok(_) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(err) => Err(err),
    }
}

// [spec:frosh:req:cli.dual-target-build]
// [spec:frosh:req:cli.single-binary-output]
pub fn run_build(config: &BuildConfig, runner: &dyn CommandRunner) -> io::Result<BuildOutput> {
    sync_generated_routes_module(&config.project_dir)?;

    let package_name = match &config.package_name {
        Some(name) => name.clone(),
        None => detect_package_name(&config.project_dir)?,
    };

    let pkg_dir = config.out_dir.join("pkg");
    let assets_dir = config.out_dir.join("assets");
    if pkg_dir.exists() {
        fs::remove_dir_all(&pkg_dir)?;
    }
    if assets_dir.exists() {
        fs::remove_dir_all(&assets_dir)?;
    }
    fs::create_dir_all(&pkg_dir)?;
    fs::create_dir_all(&assets_dir)?;

    // `include!` resolves a relative path against the including source file,
    // so the module path handed to the app's build must be absolute.
    let embedded_module_path = config
        .embed
        .then(|| std::path::absolute(config.out_dir.join("embedded_assets.rs")))
        .transpose()?;

    let mut commands = plan_build_commands(config, &package_name, embedded_module_path.as_deref());
    let native_cmd = commands
        .pop()
        .expect("plan_build_commands always includes native build");

    for spec in &commands {
        runner.run(spec)?;
    }

    let mut manifest = BuildManifest::default();

    let runtime_bytes = match &config.runtime_js {
        Some(path) => fs::read(path)?,
        None => BUNDLED_RUNTIME_JS.as_bytes().to_vec(),
    };
    write_asset(
        &assets_dir,
        "/_frosh/runtime.js",
        &runtime_bytes,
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
        let preserve = rel.starts_with("snippets/");
        write_asset(
            &assets_dir,
            &format!("/_frosh/{rel}"),
            &bytes,
            preserve,
            &mut manifest,
        )?;
    }

    let mut static_files = Vec::new();
    collect_dir_files(&config.static_dir, &mut static_files)?;
    for file in static_files {
        let rel = file
            .strip_prefix(&config.static_dir)
            .map_err(io::Error::other)?
            .to_string_lossy()
            .replace('\\', "/");
        let bytes = fs::read(&file)?;
        write_asset(
            &assets_dir,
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
            &assets_dir,
            &format!("/{stem}.css"),
            compiled.css.as_bytes(),
            false,
            &mut manifest,
        )?;
    }

    // [spec:frosh:req:islands.js-bundle]
    let bundled_js = bundle_js_islands_detailed(
        &config.project_dir,
        &config.out_dir,
        config.js_bundler,
        config.js_adapter,
        config.release,
        runner,
    )?;
    for item in &bundled_js {
        let bytes = fs::read(&item.path)?;
        write_asset(
            &assets_dir,
            &item.url_path,
            &bytes,
            item.is_chunk,
            &mut manifest,
        )?;
    }

    if config.release {
        precompress_assets(&assets_dir, &mut manifest)?;
    }

    let manifest_path = config.out_dir.join("frosh-assets.json");
    let manifest_json = serde_json::to_string_pretty(&manifest).map_err(io::Error::other)?;
    fs::write(&manifest_path, manifest_json)?;

    if let Some(ref module_path) = embedded_module_path {
        let module_src = generate_embedded_module(&assets_dir, &manifest)?;
        fs::write(module_path, module_src)?;
    }

    runner.run(&native_cmd)?;

    let profile = if config.release { "release" } else { "debug" };
    let server_binary = resolve_target_dir(&config.project_dir)
        .join(profile)
        .join(&package_name);

    Ok(BuildOutput {
        pkg_dir,
        assets_dir,
        manifest_path,
        manifest,
        embedded_module_path,
        server_binary,
    })
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;
    use std::io;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::{
        BuildConfig, CommandRunner, CommandSpec, detect_package_name, plan_build_commands,
        run_build,
    };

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
        fs::create_dir_all(dir.join("static")).unwrap();
        fs::write(
            dir.join("Cargo.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"),
        )
        .unwrap();
        fs::write(dir.join("static/logo.svg"), b"<svg/>").unwrap();
        dir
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
            if spec.program == "wasm-bindgen"
                && let Some(pos) = spec.args.iter().position(|a| a == "--out-dir")
            {
                let out_dir = PathBuf::from(&spec.args[pos + 1]);
                fs::create_dir_all(&out_dir)?;
                fs::write(out_dir.join("demo_app.js"), b"export default function() {}")?;
                fs::write(out_dir.join("demo_app_bg.wasm"), b"\0asm\x01\0\0\0")?;
            }
            Ok(())
        }
    }

    // [spec:frosh:req:cli.dual-target-build/test]
    #[test]
    fn dual_target_build_runs_pipeline_and_manifest() {
        let root = temp_project("demo-app");
        assert_eq!(detect_package_name(&root).unwrap(), "demo-app");

        let mut cfg = BuildConfig::for_project(&root);
        cfg.release = true;
        let runner = StubRunner::new();
        let output = run_build(&cfg, &runner).unwrap();

        let cmds = runner.recorded.borrow();
        assert_eq!(cmds.len(), 4);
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
        assert_eq!(cmds[3].program, "cargo");
        assert_eq!(
            cmds[3].env.get("FROSH_CLI").map(String::as_str),
            Some("build")
        );
        assert_eq!(cmds[3].args, vec!["build", "--release"]);

        assert!(output.manifest_path.is_file());
        assert!(output.manifest.entries.contains_key("/_frosh/runtime.js"));
        assert!(output.manifest.entries.contains_key("/_frosh/demo_app.js"));
        assert!(
            output
                .manifest
                .entries
                .contains_key("/_frosh/demo_app_bg.wasm")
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

    // [spec:frosh:req:cli.single-binary-output/test]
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
        assert!(src.contains("\"/_frosh/demo_app_bg.wasm\""));
        assert!(src.contains("\"/_frosh/runtime.js\""));
        assert!(src.contains("\"/logo.svg\""));
        assert!(src.contains("include_bytes!("));

        let cmds = runner.recorded.borrow();
        let native = cmds.last().unwrap();
        assert_eq!(
            native.env.get("FROSH_EMBEDDED_ASSETS").map(String::as_str),
            Some(module_path.to_string_lossy().as_ref())
        );

        let dev_plan = plan_build_commands(&BuildConfig::for_project(&root), "demo-app", None);
        assert!(!dev_plan.iter().any(|c| c.program == "wasm-opt"));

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

    // [spec:frosh:req:islands.js-bundle/test]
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
        cfg.js_bundler = crate::js_bundle::JsBundler::CopyEsm;
        let runner = StubRunner::new();
        let output = run_build(&cfg, &runner).unwrap();

        let js_entry = output
            .manifest
            .entries
            .get("/_frosh/js/Chart.js")
            .expect("bundled /_frosh/js/Chart.js in manifest");
        assert!(js_entry.hashed_path.starts_with("/_frosh/js/Chart."));
        assert!(js_entry.hashed_path.ends_with(".js"));

        let boot = frosh_server::ClientBootConfig::from_build_manifest(&output.manifest_path)
            .expect("load ClientBootConfig");
        assert_eq!(
            boot.js_islands.get("Chart").map(String::as_str),
            Some(js_entry.hashed_path.as_str())
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn custom_wasm_release_profile_skips_cli_config_overrides() {
        let root = temp_project("custom-profile");
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"custom-profile\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
             [profile.wasm-release]\ninherits = \"release\"\nopt-level = \"s\"\n",
        )
        .unwrap();

        let mut cfg = BuildConfig::for_project(&root);
        cfg.release = true;
        let cmds = plan_build_commands(&cfg, "custom-profile", None);
        assert!(cmds[0].args.contains(&"--profile".to_owned()));
        assert!(cmds[0].args.contains(&"wasm-release".to_owned()));
        assert!(!cmds[0].args.contains(&"--config".to_owned()));

        let _ = fs::remove_dir_all(&root);
    }
}
