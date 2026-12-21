use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use frosh_build::{
    DiscoveredJsIsland, JsFrameworkAdapter, discover_js_islands, generate_js_island_entry_shim,
};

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

fn tool_is_available(program: &str) -> bool {
    Command::new(program)
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

// [spec:frosh:req:islands.js-bundle]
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

fn detect_deno_config(project_dir: &Path) -> Option<PathBuf> {
    for candidate in ["deno.json", "deno.jsonc"] {
        let path = project_dir.join(candidate);
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

// [spec:frosh:req:islands.js-bundle]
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

fn prepare_entry_file(
    island: &DiscoveredJsIsland,
    shim_dir: &Path,
    adapter_override: JsFrameworkAdapter,
) -> io::Result<PathBuf> {
    let Some(shim_src) = generate_js_island_entry_shim(island, adapter_override) else {
        return Ok(island.source_file.clone());
    };
    fs::create_dir_all(shim_dir)?;
    let safe_name = island.name.replace('/', "__");
    let shim_path = shim_dir.join(format!("{safe_name}.entry.tsx"));
    fs::write(&shim_path, shim_src)?;
    Ok(shim_path)
}

// [spec:frosh:req:islands.js-bundle]
pub fn bundle_js_islands(
    project_dir: &Path,
    out_dir: &Path,
    preferred_bundler: JsBundler,
    adapter_override: JsFrameworkAdapter,
    release: bool,
    runner: &dyn CommandRunner,
) -> io::Result<Vec<(String, PathBuf)>> {
    let islands = discover_js_islands(project_dir)?;
    if islands.is_empty() {
        return Ok(Vec::new());
    }

    let bundler = resolve_js_bundler(preferred_bundler);
    let js_out_dir = out_dir.join("js");
    let shim_dir = out_dir.join("js-shims");
    fs::create_dir_all(&js_out_dir)?;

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
                || generate_js_island_entry_shim(island, adapter_override).is_some()
            {
                return Err(io::Error::other(format!(
                    "JS island `{}` requires a bundler (deno, bun, or esbuild) for `.{ext}` / framework adapter",
                    island.name
                )));
            }
            fs::copy(&island.source_file, &out_file)?;
        } else {
            let entry_path = prepare_entry_file(island, &shim_dir, adapter_override)?;
            if let Some(spec) =
                plan_js_bundle_command(project_dir, &entry_path, &out_file, bundler, release)
            {
                batch_specs.push(spec);
            }
        }
        bundled.push((url_path, out_file));
    }

    if !batch_specs.is_empty() {
        runner.run_batch(&batch_specs)?;
    }

    Ok(bundled)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;
    use std::io;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use frosh_build::JsFrameworkAdapter;

    use super::{JsBundler, bundle_js_islands, plan_js_bundle_command};
    use crate::build::{CommandRunner, CommandSpec};

    struct RecordingBundler {
        recorded: RefCell<Vec<CommandSpec>>,
        batches: RefCell<Vec<usize>>,
    }

    impl CommandRunner for RecordingBundler {
        fn run(&self, spec: &CommandSpec) -> io::Result<()> {
            self.recorded.borrow_mut().push(spec.clone());
            if let Some(out_idx) = spec.args.iter().position(|a| a == "-o")
                && let Some(out_path) = spec.args.get(out_idx + 1)
            {
                fs::write(out_path, "export function mount() {}\n")?;
            }
            Ok(())
        }

        fn run_batch(&self, specs: &[CommandSpec]) -> io::Result<()> {
            self.batches.borrow_mut().push(specs.len());
            for spec in specs {
                self.run(spec)?;
            }
            Ok(())
        }
    }

    // [spec:frosh:req:islands.js-bundle/test]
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
            batches: RefCell::new(Vec::new()),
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

        assert_eq!(outputs.len(), 2);
        assert_eq!(outputs[0].0, "/_frosh/js/Chart.js");
        assert_eq!(outputs[1].0, "/_frosh/js/Widget.js");
        assert!(outputs[0].1.is_file());
        assert!(outputs[1].1.is_file());
        assert_eq!(*runner.batches.borrow(), vec![2]);

        let cmds = runner.recorded.borrow();
        assert_eq!(cmds.len(), 2);
        assert_eq!(cmds[1].program, "deno");
        assert!(cmds[1].args.contains(&"bundle".to_owned()));
        assert!(cmds[1].args.contains(&"--platform=browser".to_owned()));
        assert!(cmds[1].args.contains(&"--minify".to_owned()));
        assert!(cmds[1].args.iter().any(|a| a.ends_with("deno.json")));
        assert!(cmds[1].args.iter().any(|a| a.ends_with("Widget.entry.tsx")));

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
}
