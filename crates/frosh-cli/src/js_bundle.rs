use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{self, MAIN_SEPARATOR, Path, PathBuf};
use std::process::Command;

use frosh_build::{
    DiscoveredJsIsland, JsFrameworkAdapter, discover_js_islands, generate_js_island_entry_shim,
};

use frosh_server::content_hash;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};

use crate::build::{CommandRunner, CommandSpec};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JsBundler {
    #[default]
    Auto,
    Deno,
    Bun,
    Esbuild,
    CopyEsm,
}

pub(crate) fn tool_is_available(program: &str) -> bool {
    Command::new(program)
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

// [spec:frosh:req:islands.js-bundle+1]
pub fn resolve_js_bundler(preferred: JsBundler) -> JsBundler {
    match preferred {
        JsBundler::Auto => {
            if tool_is_available("deno") {
                JsBundler::Deno
            } else if tool_is_available("bun") {
                JsBundler::Bun
            } else if tool_is_available("esbuild") {
                JsBundler::Esbuild
            } else {
                JsBundler::CopyEsm
            }
        }
        other => other,
    }
}

pub(crate) fn detect_deno_config(project_dir: &Path) -> Option<PathBuf> {
    for candidate in ["deno.json", "deno.jsonc"] {
        let path = project_dir.join(candidate);
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

// [spec:frosh:req:islands.js-bundle+1]
pub fn plan_js_bundle_command(
    project_dir: &Path,
    entry_path: &Path,
    out_file: &Path,
    bundler: JsBundler,
    release: bool,
) -> Option<CommandSpec> {
    let entry_str = entry_path.to_string_lossy().into_owned();
    let out_str = out_file.to_string_lossy().into_owned();
    match bundler {
        JsBundler::Deno => {
            let mut args = vec![
                "bundle".to_owned(),
                "--platform=browser".to_owned(),
                "--format=esm".to_owned(),
            ];
            if release {
                args.push("--minify".to_owned());
            }
            if let Some(cfg) = detect_deno_config(project_dir) {
                args.push("-c".to_owned());
                args.push(cfg.to_string_lossy().into_owned());
            }
            args.push("-o".to_owned());
            args.push(out_str);
            args.push(entry_str);
            Some(CommandSpec {
                program: "deno".to_owned(),
                args,
                cwd: project_dir.to_path_buf(),
                env: BTreeMap::new(),
            })
        }
        JsBundler::Bun => {
            let mut args = vec![
                "build".to_owned(),
                entry_str,
                "--target=browser".to_owned(),
                "--format=esm".to_owned(),
                "--outfile".to_owned(),
                out_str,
            ];
            if release {
                args.push("--minify".to_owned());
            }
            Some(CommandSpec {
                program: "bun".to_owned(),
                args,
                cwd: project_dir.to_path_buf(),
                env: BTreeMap::new(),
            })
        }
        JsBundler::Esbuild => {
            let mut args = vec![
                entry_str,
                "--bundle".to_owned(),
                "--format=esm".to_owned(),
                "--platform=browser".to_owned(),
                format!("--outfile={out_str}"),
            ];
            if release {
                args.push("--minify".to_owned());
            }
            Some(CommandSpec {
                program: "esbuild".to_owned(),
                args,
                cwd: project_dir.to_path_buf(),
                env: BTreeMap::new(),
            })
        }
        JsBundler::CopyEsm | JsBundler::Auto => None,
    }
}

// [spec:frosh:req:islands.js-bundle+1]
pub fn plan_js_split_bundle_command(
    project_dir: &Path,
    entries: &[PathBuf],
    out_dir: &Path,
    bundler: JsBundler,
    release: bool,
) -> Option<CommandSpec> {
    if entries.is_empty() {
        return None;
    }
    let out_str = out_dir.to_string_lossy().into_owned();
    let entry_strs: Vec<String> = entries
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    match bundler {
        JsBundler::Deno => {
            let mut args = vec![
                "bundle".to_owned(),
                "--platform=browser".to_owned(),
                "--format=esm".to_owned(),
                "--code-splitting".to_owned(),
            ];
            if release {
                args.push("--minify".to_owned());
            }
            if let Some(cfg) = detect_deno_config(project_dir) {
                args.push("-c".to_owned());
                args.push(cfg.to_string_lossy().into_owned());
            }
            args.push("--outdir".to_owned());
            args.push(out_str);
            args.extend(entry_strs);
            Some(CommandSpec {
                program: "deno".to_owned(),
                args,
                cwd: project_dir.to_path_buf(),
                env: BTreeMap::new(),
            })
        }
        JsBundler::Bun => {
            let mut args = vec!["build".to_owned()];
            args.extend(entry_strs);
            args.extend([
                "--target=browser".to_owned(),
                "--format=esm".to_owned(),
                "--splitting".to_owned(),
                "--outdir".to_owned(),
                out_str,
            ]);
            if release {
                args.push("--minify".to_owned());
            }
            Some(CommandSpec {
                program: "bun".to_owned(),
                args,
                cwd: project_dir.to_path_buf(),
                env: BTreeMap::new(),
            })
        }
        JsBundler::Esbuild => {
            let mut args = entry_strs;
            args.extend([
                "--bundle".to_owned(),
                "--format=esm".to_owned(),
                "--platform=browser".to_owned(),
                "--splitting".to_owned(),
                format!("--outdir={out_str}"),
            ]);
            if release {
                args.push("--minify".to_owned());
            }
            Some(CommandSpec {
                program: "esbuild".to_owned(),
                args,
                cwd: project_dir.to_path_buf(),
                env: BTreeMap::new(),
            })
        }
        JsBundler::CopyEsm | JsBundler::Auto => None,
    }
}

/// How the module written for `bundler` imports `file`: Deno reads the import
/// as a URL, and the other bundlers read it as a path and know no `file:` URLs.
// [spec:frosh:req:cli.generated-names]
pub(crate) fn import_specifier(file: &Path, bundler: JsBundler) -> io::Result<String> {
    let path = fs::canonicalize(file)?;
    let path = path.to_string_lossy().replace(MAIN_SEPARATOR, "/");
    if bundler != JsBundler::Deno {
        return Ok(path);
    }
    const PATH_BYTES: &AsciiSet = &NON_ALPHANUMERIC
        .remove(b'/')
        .remove(b':')
        .remove(b'-')
        .remove(b'.')
        .remove(b'_')
        .remove(b'~');
    let root = if path.starts_with('/') { "" } else { "/" };
    let path = utf8_percent_encode(&path, PATH_BYTES);
    Ok(format!("file://{root}{path}"))
}

fn prepare_entry_file(
    island: &DiscoveredJsIsland,
    shim_dir: &Path,
    adapter_override: JsFrameworkAdapter,
    bundler: JsBundler,
) -> io::Result<PathBuf> {
    let import = import_specifier(&island.source_file, bundler)?;
    let Some(shim_src) = generate_js_island_entry_shim(island, adapter_override, &import) else {
        return Ok(island.source_file.clone());
    };
    fs::create_dir_all(shim_dir)?;
    let safe_name = island.name.replace('/', "__");
    let shim_path = shim_dir.join(format!("{safe_name}.entry.tsx"));
    fs::write(&shim_path, shim_src)?;
    Ok(shim_path)
}

fn prepare_split_entry_file(
    island: &DiscoveredJsIsland,
    shim_dir: &Path,
    adapter_override: JsFrameworkAdapter,
    bundler: JsBundler,
) -> io::Result<PathBuf> {
    let import = import_specifier(&island.source_file, bundler)?;
    let (ext, src) = match generate_js_island_entry_shim(island, adapter_override, &import) {
        Some(shim_src) => ("tsx", shim_src),
        None => {
            let has_default = fs::read_to_string(&island.source_file)
                .is_ok_and(|src| src.contains("export default"));
            let body = if has_default {
                format!(
                    "export * from {import:?};\n\
                     import * as __frosh_ns from {import:?};\n\
                     export default __frosh_ns.default;\n"
                )
            } else {
                format!("export * from {import:?};\n")
            };
            ("js", body)
        }
    };
    let entry_path = shim_dir.join(format!("{}.{ext}", island.name));
    if let Some(parent) = entry_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&entry_path, src)?;
    Ok(entry_path)
}

fn common_subdir_prefix(islands: &[DiscoveredJsIsland]) -> PathBuf {
    let mut parts: Option<Vec<&str>> = None;
    for island in islands {
        let segs: Vec<&str> = island.name.split('/').collect();
        let dir_segs = &segs[..segs.len().saturating_sub(1)];
        match &mut parts {
            None => parts = Some(dir_segs.to_vec()),
            Some(common) => {
                let len = common
                    .iter()
                    .zip(dir_segs.iter())
                    .take_while(|(a, b)| a == b)
                    .count();
                common.truncate(len);
            }
        }
    }
    let mut prefix = PathBuf::new();
    for seg in parts.unwrap_or_default() {
        prefix.push(seg);
    }
    prefix
}

fn collect_js_outputs(dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            collect_js_outputs(&path, out)?;
        } else if path.is_file() {
            out.push(path);
        }
    }
    Ok(())
}

/// Gives the files in `dir` back the names of their sources: Deno puts escapes in
/// the names of what it splits, as in `C%23.js`.
// [spec:frosh:req:islands.js-asset-urls]
fn unescape_output_names(dir: &Path, sources: &[BundledJsFile]) -> io::Result<()> {
    let mut emitted = Vec::new();
    collect_js_outputs(dir, &mut emitted)?;
    for path in emitted {
        let escaped = path.strip_prefix(dir).unwrap_or(&path).to_string_lossy();
        let source = dir.join(&*percent_decode_str(&escaped).decode_utf8_lossy());
        if source != path && sources.iter().any(|file| file.path == source) {
            if let Some(parent) = source.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::rename(path, source)?;
        }
    }
    Ok(())
}

pub(crate) struct BundledJsFile {
    pub url_path: String,
    pub path: PathBuf,
    pub is_chunk: bool,
}

struct JsSource<'a> {
    file: &'a mut BundledJsFile,
    text: String,
    is_changed: bool,
}

impl JsSource<'_> {
    /// How another file in the bundle spells the import of this one, up to
    /// the directory.
    fn specifier(&self) -> String {
        let name = self.file.url_path.rsplit('/').next().unwrap_or_default();
        format!("/{name}")
    }
}

/// Adds the hash of its content to the name of every shared chunk. The hash a
/// bundler puts there is its own, which the server cannot check, so it would
/// not let browsers keep the file.
///
/// A chunk's content names the chunks it imports, so those come first. Chunks
/// that import each other can never contain their own hashes and keep their
/// names, as does a file that no other one mentions.
// [spec:frosh:req:assets.chunk-names]
fn name_chunks_by_content(files: &mut [BundledJsFile]) -> io::Result<()> {
    let mut sources = Vec::with_capacity(files.len());
    for file in files {
        if file.path.extension().is_some_and(|ext| ext == "js") {
            sources.push(JsSource {
                text: fs::read_to_string(&file.path)?,
                file,
                is_changed: false,
            });
        }
    }

    let mut unnamed: Vec<usize> = (0..sources.len())
        .filter(|&i| {
            let specifier = sources[i].specifier();
            sources[i].file.is_chunk && sources.iter().any(|s| s.text.contains(&specifier))
        })
        .collect();
    while let Some(at) = unnamed.iter().position(|&i| {
        let mentions = |&other: &usize| sources[i].text.contains(&sources[other].specifier());
        !unnamed.iter().any(mentions)
    }) {
        let chunk = unnamed.remove(at);
        let old = sources[chunk].specifier();
        let stem = old.trim_end_matches(".js");
        let new = format!("{stem}.{}.js", content_hash(sources[chunk].text.as_bytes()));
        for source in &mut sources {
            if source.text.contains(&old) {
                source.text = source.text.replace(&old, &new);
                source.is_changed = true;
            }
        }
        let file = &mut *sources[chunk].file;
        file.url_path = file.url_path.replace(&old, &new);
        let renamed = file.path.with_file_name(&new[1..]);
        fs::rename(&file.path, &renamed)?;
        file.path = renamed;
    }

    for source in sources {
        if source.is_changed {
            fs::write(&source.file.path, source.text)?;
        }
    }
    Ok(())
}

// [spec:frosh:req:islands.js-bundle+1]
pub(crate) fn bundle_js_islands_detailed(
    project_dir: &Path,
    out_dir: &Path,
    preferred_bundler: JsBundler,
    adapter_override: JsFrameworkAdapter,
    release: bool,
    runner: &dyn CommandRunner,
) -> io::Result<Vec<BundledJsFile>> {
    // Bundlers run in the project directory, and take a path that starts with
    // `-` for an option.
    let project_dir = &path::absolute(project_dir)?;
    let out_dir = &path::absolute(out_dir)?;
    let islands = discover_js_islands(project_dir)?;
    if islands.is_empty() {
        return Ok(Vec::new());
    }

    let bundler = resolve_js_bundler(preferred_bundler);
    let js_out_dir = out_dir.join("js");
    let shim_dir = out_dir.join("js-shims");
    if js_out_dir.exists() {
        fs::remove_dir_all(&js_out_dir)?;
    }
    fs::create_dir_all(&js_out_dir)?;

    if bundler != JsBundler::CopyEsm && islands.len() > 1 {
        if shim_dir.exists() {
            fs::remove_dir_all(&shim_dir)?;
        }
        let mut entries = Vec::with_capacity(islands.len());
        let mut entry_urls = BTreeSet::new();
        let mut bundled = Vec::with_capacity(islands.len());
        for island in &islands {
            let entry_path =
                prepare_split_entry_file(island, &shim_dir, adapter_override, bundler)?;
            entries.push(entry_path);
            let url_path = format!("/_frosh/js/{}.js", island.name);
            let out_file = js_out_dir.join(format!("{}.js", island.name));
            entry_urls.insert(url_path.clone());
            bundled.push(BundledJsFile {
                url_path,
                path: out_file,
                is_chunk: false,
            });
        }
        let prefix = common_subdir_prefix(&islands);
        let bundle_out_dir = if prefix.as_os_str().is_empty() {
            js_out_dir.clone()
        } else {
            let nested = js_out_dir.join(&prefix);
            fs::create_dir_all(&nested)?;
            nested
        };
        if let Some(spec) =
            plan_js_split_bundle_command(project_dir, &entries, &bundle_out_dir, bundler, release)
        {
            runner.run(&spec)?;
        }
        if bundler == JsBundler::Deno {
            unescape_output_names(&js_out_dir, &bundled)?;
        }

        let mut emitted = Vec::new();
        collect_js_outputs(&js_out_dir, &mut emitted)?;
        for path in emitted {
            let rel = path
                .strip_prefix(&js_out_dir)
                .map_err(io::Error::other)?
                .to_string_lossy()
                .replace(MAIN_SEPARATOR, "/");
            let url_path = format!("/_frosh/js/{rel}");
            if !entry_urls.contains(&url_path) {
                bundled.push(BundledJsFile {
                    url_path,
                    path,
                    is_chunk: true,
                });
            }
        }
        name_chunks_by_content(&mut bundled)?;
        return Ok(bundled);
    }

    let mut bundled = Vec::with_capacity(islands.len());
    let mut batch_specs = Vec::with_capacity(islands.len());
    for island in &islands {
        let out_file = js_out_dir.join(format!("{}.js", island.name));
        if let Some(parent) = out_file.parent() {
            fs::create_dir_all(parent)?;
        }
        let url_path = format!("/_frosh/js/{}.js", island.name);

        if bundler == JsBundler::CopyEsm {
            let ext = island
                .source_file
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("");
            if !matches!(ext, "js" | "mjs")
                || generate_js_island_entry_shim(island, adapter_override, "").is_some()
            {
                return Err(io::Error::other(format!(
                    "JS island `{}` requires a bundler (deno, bun, or esbuild) for `.{ext}` / framework adapter",
                    island.name
                )));
            }
            fs::copy(&island.source_file, &out_file)?;
        } else {
            let entry_path = prepare_entry_file(island, &shim_dir, adapter_override, bundler)?;
            if let Some(spec) =
                plan_js_bundle_command(project_dir, &entry_path, &out_file, bundler, release)
            {
                batch_specs.push(spec);
            }
        }
        bundled.push(BundledJsFile {
            url_path,
            path: out_file,
            is_chunk: false,
        });
    }

    if !batch_specs.is_empty() {
        runner.run_batch(&batch_specs)?;
    }

    Ok(bundled)
}

// [spec:frosh:req:islands.js-bundle+1]
pub fn bundle_js_islands(
    project_dir: &Path,
    out_dir: &Path,
    preferred_bundler: JsBundler,
    adapter_override: JsFrameworkAdapter,
    release: bool,
    runner: &dyn CommandRunner,
) -> io::Result<Vec<(String, PathBuf)>> {
    Ok(bundle_js_islands_detailed(
        project_dir,
        out_dir,
        preferred_bundler,
        adapter_override,
        release,
        runner,
    )?
    .into_iter()
    .map(|item| (item.url_path, item.path))
    .collect())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::fs;
    use std::io;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use frosh_build::JsFrameworkAdapter;

    use super::{
        JsBundler, bundle_js_islands, content_hash, plan_js_bundle_command,
        plan_js_split_bundle_command,
    };
    use crate::build::{CommandRunner, CommandSpec, SystemRunner};

    struct RecordingBundler {
        recorded: RefCell<Vec<CommandSpec>>,
    }

    impl CommandRunner for RecordingBundler {
        fn run(&self, spec: &CommandSpec) -> io::Result<()> {
            self.recorded.borrow_mut().push(spec.clone());
            if let Some(out_idx) = spec.args.iter().position(|a| a == "-o")
                && let Some(out_path) = spec.args.get(out_idx + 1)
            {
                fs::write(out_path, "export function mount() {}\n")?;
            } else if let Some(out_idx) = spec.args.iter().position(|a| a == "--outdir")
                && let Some(out_dir) = spec.args.get(out_idx + 1)
            {
                let out_dir = PathBuf::from(out_dir);
                fs::create_dir_all(&out_dir)?;
                fs::write(out_dir.join("chunk-SHARED.js"), "export const s = 1;\n")?;
                for entry in &spec.args[out_idx + 2..] {
                    let stem = PathBuf::from(entry)
                        .file_stem()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned();
                    fs::write(
                        out_dir.join(format!("{stem}.js")),
                        "import { s } from './chunk-SHARED.js'; export function mount() { return s; }\n",
                    )?;
                }
            }
            Ok(())
        }
    }

    // [spec:frosh:req:islands.js-bundle+1/test]
    #[test]
    fn bundles_js_islands_with_shims_and_copy_fallback() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("frosh-js-bundle-{unique}"));
        let out = dir.join("dist");
        fs::create_dir_all(dir.join("js_islands")).unwrap();
        fs::write(dir.join("deno.json"), "{}\n").unwrap();
        fs::write(
            dir.join("js_islands/Widget.tsx"),
            "export default function Widget() { return null; }\n",
        )
        .unwrap();
        fs::write(
            dir.join("js_islands/Chart.tsx"),
            "export default function Chart() { return null; }\n",
        )
        .unwrap();

        let runner = RecordingBundler {
            recorded: RefCell::new(Vec::new()),
        };
        let outputs = bundle_js_islands(
            &dir,
            &out,
            JsBundler::Deno,
            JsFrameworkAdapter::Auto,
            true,
            &runner,
        )
        .unwrap();

        assert_eq!(outputs.len(), 3);
        assert_eq!(outputs[0].0, "/_frosh/js/Chart.js");
        assert_eq!(outputs[1].0, "/_frosh/js/Widget.js");
        assert!(outputs[2].0.starts_with("/_frosh/js/chunk-SHARED."));
        assert!(outputs[0].1.is_file());
        assert!(outputs[1].1.is_file());
        assert!(outputs[2].1.is_file());

        let cmds = runner.recorded.borrow();
        assert_eq!(cmds.len(), 1);
        assert_eq!(cmds[0].program, "deno");
        assert!(cmds[0].args.contains(&"bundle".to_owned()));
        assert!(cmds[0].args.contains(&"--platform=browser".to_owned()));
        assert!(cmds[0].args.contains(&"--code-splitting".to_owned()));
        assert!(cmds[0].args.contains(&"--minify".to_owned()));
        assert!(cmds[0].args.iter().any(|a| a.ends_with("deno.json")));
        assert!(cmds[0].args.iter().any(|a| a.ends_with("Widget.tsx")));
        assert!(cmds[0].args.iter().any(|a| a.ends_with("Chart.tsx")));

        let bun_cmd = plan_js_bundle_command(
            &dir,
            &PathBuf::from("in.ts"),
            &PathBuf::from("out.js"),
            JsBundler::Bun,
            false,
        )
        .unwrap();
        assert_eq!(bun_cmd.program, "bun");
        assert!(bun_cmd.args.contains(&"--target=browser".to_owned()));

        let bun_split = plan_js_split_bundle_command(
            &dir,
            &[PathBuf::from("a.ts"), PathBuf::from("b.ts")],
            &PathBuf::from("out"),
            JsBundler::Bun,
            true,
        )
        .unwrap();
        assert!(bun_split.args.contains(&"--splitting".to_owned()));
        assert!(bun_split.args.contains(&"--outdir".to_owned()));

        let esbuild_cmd = plan_js_bundle_command(
            &dir,
            &PathBuf::from("in.ts"),
            &PathBuf::from("out.js"),
            JsBundler::Esbuild,
            true,
        )
        .unwrap();
        assert_eq!(esbuild_cmd.program, "esbuild");
        assert!(esbuild_cmd.args.contains(&"--minify".to_owned()));

        let esbuild_split = plan_js_split_bundle_command(
            &dir,
            &[PathBuf::from("a.ts"), PathBuf::from("b.ts")],
            &PathBuf::from("out"),
            JsBundler::Esbuild,
            true,
        )
        .unwrap();
        assert!(esbuild_split.args.contains(&"--splitting".to_owned()));
        assert!(esbuild_split.args.contains(&"--outdir=out".to_owned()));

        let copy_dir = std::env::temp_dir().join(format!("frosh-js-copy-{unique}"));
        fs::create_dir_all(copy_dir.join("js_islands")).unwrap();
        fs::write(
            copy_dir.join("js_islands/Plain.js"),
            "export function mount(el) { el.textContent = 'ok'; }\n",
        )
        .unwrap();
        let copied = bundle_js_islands(
            &copy_dir,
            &copy_dir.join("dist"),
            JsBundler::CopyEsm,
            JsFrameworkAdapter::Auto,
            false,
            &runner,
        )
        .unwrap();
        assert_eq!(copied[0].0, "/_frosh/js/Plain.js");
        assert!(fs::read_to_string(&copied[0].1).unwrap().contains("mount"));

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&copy_dir);
    }

    // [spec:frosh:req:assets.chunk-names/test]
    #[test]
    fn chunk_names_carry_their_content_hash() -> Result<(), String> {
        const OUTPUTS: [(&str, &str); 7] = [
            ("One.js", "import './chunk-A.js'; import('./Lazy-1.js');"),
            ("Two.js", "import './chunk-A.js'; import './ring-1.js';"),
            ("One.css", "p { color: red }"),
            ("Lazy-1.js", "import './chunk-B.js'; export const lazy = 1;"),
            ("chunk-A.js", "import './chunk-B.js'; export const a = 1;"),
            ("chunk-B.js", "export const b = 1;"),
            ("ring-1.js", "import './ring-1.js'; import './chunk-B.js';"),
        ];

        struct SplittingBundler;

        impl CommandRunner for SplittingBundler {
            fn run(&self, spec: &CommandSpec) -> io::Result<()> {
                let out_dir = spec.args.iter().skip_while(|arg| *arg != "--outdir").nth(1);
                let out_dir = PathBuf::from(out_dir.unwrap());
                OUTPUTS
                    .iter()
                    .try_for_each(|(name, text)| fs::write(out_dir.join(name), text))
            }
        }

        struct Report {
            files: BTreeMap<String, String>,
        }

        fn produce() -> Report {
            let dir = std::env::temp_dir().join(format!("frosh-js-chunks-{}", std::process::id()));
            fs::create_dir_all(dir.join("js_islands")).unwrap();
            for island in ["One", "Two"] {
                let source = dir.join(format!("js_islands/{island}.js"));
                fs::write(source, "export function mount() {}").unwrap();
            }
            let outputs = bundle_js_islands(
                &dir,
                &dir.join("dist"),
                JsBundler::Deno,
                JsFrameworkAdapter::Auto,
                false,
                &SplittingBundler,
            )
            .unwrap();
            let files = outputs
                .into_iter()
                .map(|(url, path)| {
                    let name = url.trim_start_matches("/_frosh/js/").to_owned();
                    (name, fs::read_to_string(path).unwrap())
                })
                .collect();
            let _ = fs::remove_dir_all(&dir);
            Report { files }
        }

        fn assert_report(Report { files }: Report) -> Result<(), String> {
            for (name, text) in &files {
                let imports = text.split("'./").skip(1);
                for import in imports.filter_map(|rest| rest.split('\'').next()) {
                    if !files.contains_key(import) {
                        return Err(format!("{name} imports a missing {import}: {files:?}"));
                    }
                }
                let keeps_its_name = ["One.js", "Two.js", "One.css", "ring-1.js"];
                let hash = format!(".{}.js", content_hash(text.as_bytes()));
                if !keeps_its_name.contains(&name.as_str()) && !name.ends_with(&hash) {
                    return Err(format!("{name} must end in {hash}"));
                }
            }
            for name in ["One.js", "Two.js", "One.css", "ring-1.js"] {
                if !files.contains_key(name) {
                    return Err(format!("{name} must keep its name: {files:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:islands.js-bundle+1/test]
    // [spec:frosh:req:cli.generated-names/test]
    #[test]
    fn bundlers_find_islands_under_any_path() -> Result<(), String> {
        struct Report {
            bundles: Vec<(JsBundler, io::Result<String>)>,
        }

        fn bundle(bundler: JsBundler) -> io::Result<String> {
            let dir = std::env::temp_dir()
                .join(format!("frosh 100% #{bundler:?} {}", std::process::id()));
            fs::create_dir_all(dir.join("js_islands"))?;
            fs::create_dir_all(dir.join("js_islands/kart"))?;
            for (file, island) in [("One", "One"), ("kart/søk [50%] #2?", "Two")] {
                let source = format!("export function mount() {{ return 'from {island}'; }}");
                fs::write(dir.join(format!("js_islands/{file}.js")), source)?;
            }
            // As `frosh build --project-dir` may, name it from the current directory.
            let up: PathBuf = std::env::current_dir()?
                .iter()
                .skip(1)
                .map(|_| "..")
                .collect();
            let project_dir = up.join(dir.strip_prefix("/").unwrap_or(&dir));
            let out_dir = project_dir.join("dist");
            let auto = JsFrameworkAdapter::Auto;
            let text =
                bundle_js_islands(&project_dir, &out_dir, bundler, auto, false, &SystemRunner)
                    .and_then(|files| {
                        files
                            .iter()
                            .map(|(_, path)| fs::read_to_string(path))
                            .collect()
                    });
            let _ = fs::remove_dir_all(&dir);
            text
        }

        fn produce() -> Report {
            let installed = [("deno", JsBundler::Deno), ("bun", JsBundler::Bun)]
                .into_iter()
                .filter(|(program, _)| super::tool_is_available(program));
            Report {
                bundles: installed.map(|(_, tool)| (tool, bundle(tool))).collect(),
            }
        }

        fn assert_report(Report { bundles }: Report) -> Result<(), String> {
            for (bundler, text) in bundles {
                let text = text.map_err(|err| format!("{bundler:?}: {err}"))?;
                if !text.contains("from One") || !text.contains("from Two") {
                    return Err(format!("{bundler:?} left an island out: {text}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:islands.js-bundle+1/test]
    #[test]
    fn components_are_bundled_without_a_warning() -> Result<(), String> {
        /// Runs a bundler for real and keeps what it prints.
        #[derive(Default)]
        struct Listener(RefCell<String>);

        impl CommandRunner for Listener {
            fn run(&self, spec: &CommandSpec) -> io::Result<()> {
                let mut command = std::process::Command::new(&spec.program);
                let output = command.args(&spec.args).current_dir(&spec.cwd).output()?;
                let printed = [output.stdout, output.stderr].concat();
                self.0
                    .borrow_mut()
                    .push_str(&String::from_utf8_lossy(&printed));
                match output.status.success() {
                    true => Ok(()),
                    false => Err(io::Error::other(self.0.take())),
                }
            }
        }

        struct Report {
            printed: Vec<(JsBundler, io::Result<String>)>,
        }

        /// A component of each framework, one with a name and one without.
        fn bundle(bundler: JsBundler) -> io::Result<String> {
            let name = format!("frosh components {bundler:?} {}", std::process::id());
            let root = std::env::temp_dir().join(name);
            let package =
                r#"{ "type": "module", "exports": { ".": "./i.js", "./client": "./i.js" } }"#;
            for (file, text) in [
                ("deno.json", r#"{ "nodeModulesDir": "manual" }"#),
                (
                    "package.json",
                    r#"{ "dependencies": { "preact": "1", "react": "1", "react-dom": "1" } }"#,
                ),
                (
                    "js_islands/Named.jsx",
                    "export function Named() { return null; }",
                ),
                (
                    "js_islands/Main.jsx",
                    "import { use } from \"react\"; export default () => use;",
                ),
                ("node_modules/preact/package.json", package),
                (
                    "node_modules/preact/i.js",
                    "export const h = 1, hydrate = 1, render = 1;",
                ),
                ("node_modules/react/package.json", package),
                (
                    "node_modules/react/i.js",
                    "export const use = 1; export default {};",
                ),
                ("node_modules/react-dom/package.json", package),
                (
                    "node_modules/react-dom/i.js",
                    "export const createRoot = 1, hydrateRoot = 1;",
                ),
            ] {
                let file = root.join(file);
                fs::create_dir_all(file.parent().unwrap())?;
                fs::write(file, text)?;
            }
            let listener = Listener::default();
            let out_dir = root.join("dist");
            let adapter = JsFrameworkAdapter::Auto;
            bundle_js_islands(&root, &out_dir, bundler, adapter, false, &listener)?;
            fs::remove_dir_all(root)?;
            Ok(listener.0.take())
        }

        fn produce() -> Report {
            let tools = [
                ("deno", JsBundler::Deno),
                ("bun", JsBundler::Bun),
                ("esbuild", JsBundler::Esbuild),
            ];
            let tools = tools
                .into_iter()
                .filter(|(program, _)| super::tool_is_available(program));
            Report {
                printed: tools
                    .map(|(_, bundler)| (bundler, bundle(bundler)))
                    .collect(),
            }
        }

        fn assert_report(Report { printed }: Report) -> Result<(), String> {
            for (bundler, printed) in printed {
                let printed = printed.map_err(|err| format!("{bundler:?}: {err}"))?;
                if printed.contains("undefined") {
                    return Err(format!("{bundler:?} warns: {printed}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    #[test]
    fn deno_splitting_emits_shared_chunk() {
        if super::resolve_js_bundler(JsBundler::Auto) != JsBundler::Deno {
            return;
        }
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("frosh-js-split-live-{unique}"));
        let out = dir.join("dist");
        fs::create_dir_all(dir.join("js_islands")).unwrap();
        fs::write(
            dir.join("shared.js"),
            "export function sharedBanner(name) { return `banner:${name}`; }\n",
        )
        .unwrap();
        fs::write(
            dir.join("js_islands/Alpha.js"),
            "import { sharedBanner } from '../shared.js';\nexport function mount(el) { el.textContent = sharedBanner('alpha'); }\n",
        )
        .unwrap();
        fs::write(
            dir.join("js_islands/Beta.js"),
            "import { sharedBanner } from '../shared.js';\nexport function mount(el) { el.textContent = sharedBanner('beta'); }\n",
        )
        .unwrap();

        let outputs = bundle_js_islands(
            &dir,
            &out,
            JsBundler::Deno,
            JsFrameworkAdapter::Auto,
            false,
            &SystemRunner,
        )
        .unwrap();

        let chunk = outputs
            .iter()
            .find(|(url, _)| url.starts_with("/_frosh/js/chunk-"))
            .expect("expected a shared chunk file");
        let alpha_src = fs::read_to_string(
            &outputs
                .iter()
                .find(|(url, _)| url == "/_frosh/js/Alpha.js")
                .unwrap()
                .1,
        )
        .unwrap();
        let chunk_file = chunk.1.file_name().unwrap().to_str().unwrap();
        assert!(alpha_src.contains(chunk_file));

        let _ = fs::remove_dir_all(&dir);
    }
}
