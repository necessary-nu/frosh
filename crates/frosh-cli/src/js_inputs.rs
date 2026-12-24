//! Asks the bundler which files it reads for the JavaScript islands. Only it
//! knows where an import map or a linked package leads.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Deserialize;

use crate::js_bundle::{JsBundler, detect_deno_config, import_specifier, resolve_js_bundler};

/// The scripts that the JavaScript islands are built from, except for installed
/// packages. A bundler that cannot list them leaves those that islands import by
/// a relative path.
// [spec:frosh:req:cli.smart-dev-watcher+12]
pub(crate) fn js_sources(
    project_dir: &Path,
    work_dir: &Path,
    preferred_bundler: JsBundler,
) -> io::Result<BTreeSet<PathBuf>> {
    let mut sources = frosh_build::js_island_sources(project_dir)?;
    let islands = frosh_build::discover_js_islands(project_dir)?;
    let entries: Vec<PathBuf> = islands.into_iter().map(|i| i.source_file).collect();
    if entries.is_empty() {
        return Ok(sources);
    }
    let read = match resolve_js_bundler(preferred_bundler) {
        JsBundler::Deno => read_by_deno(project_dir, work_dir, &entries),
        JsBundler::Bun => read_by_bun(project_dir, work_dir, &entries),
        JsBundler::Esbuild => read_by_esbuild(project_dir, work_dir, &entries),
        JsBundler::CopyEsm | JsBundler::Auto => Ok(Vec::new()),
    };
    let read = read.unwrap_or_default().into_iter();
    // A linked package has its own place outside of `node_modules`.
    let read = read.filter_map(|file| fs::canonicalize(file).ok());
    sources.extend(
        read.filter(|file| file.is_file() && !file.iter().any(|dir| dir == "node_modules")),
    );
    Ok(sources)
}

/// The files from which a bundler knows where the imports in `scripts` lead, and
/// those that would tell it if they were there.
// [spec:frosh:req:cli.smart-dev-watcher+12]
pub(crate) fn config_files(scripts: &BTreeSet<PathBuf>) -> BTreeSet<PathBuf> {
    const KINDS: [&[&str]; 4] = [
        &["deno.json", "deno.jsonc"],
        &["package.json"],
        &["tsconfig.json"],
        &["jsconfig.json"],
    ];
    let dirs: BTreeSet<&Path> = scripts.iter().filter_map(|file| file.parent()).collect();
    let dirs_above: BTreeSet<&Path> = dirs.iter().flat_map(|dir| dir.ancestors()).collect();
    let names = KINDS.concat();
    let everywhere = dirs_above
        .iter()
        .flat_map(|dir| names.iter().map(|name| dir.join(name)));
    let mut configs: BTreeSet<PathBuf> = everywhere.filter(|file| !file.exists()).collect();
    let mut pending = Vec::new();
    for (dir, names) in dirs.iter().flat_map(|dir| KINDS.map(|names| (dir, names))) {
        let candidates = dir
            .ancestors()
            .flat_map(|dir| names.iter().map(|name| dir.join(name)));
        let mut found = candidates.filter(|file| file.is_file());
        pending.extend(found.next());
        // The root of a workspace has a say as well.
        pending.extend(found.filter(|file| {
            fs::read_to_string(file).is_ok_and(|text| text.contains("\"workspace"))
        }));
    }
    while let Some(file) = pending.pop() {
        let Ok(file) = fs::canonicalize(&file) else {
            configs.insert(file);
            continue;
        };
        let text = fs::read_to_string(&file).unwrap_or_default();
        let dir = file.parent().map(Path::to_path_buf).unwrap_or_default();
        if !configs.insert(file) {
            continue;
        }
        // It may name an import map, or a file that it extends.
        let named = text.split('"').map(|text| dir.join(text));
        pending.extend(named.flat_map(|file| {
            let is_config = file
                .extension()
                .is_some_and(|ext| ext == "json" || ext == "jsonc");
            let complete = PathBuf::from(format!("{}.json", file.display()));
            let complete = complete.is_file().then_some(complete);
            is_config.then_some(file).into_iter().chain(complete)
        }));
    }
    configs
}

fn output_of(command: &mut Command) -> io::Result<Vec<u8>> {
    let output = command.output()?;
    match output.status.success() {
        true => Ok(output.stdout),
        false => Err(io::Error::other(
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )),
    }
}

#[derive(Deserialize)]
struct Metafile {
    inputs: BTreeMap<String, serde::de::IgnoredAny>,
}

/// Asks through a plugin, which every Bun since 1.0 has, unlike `--metafile`. A
/// build that fails has read some of the scripts, too.
const LIST_BUN_INPUTS: &str = r#"
const inputs = [];
const list = {
  name: "list",
  setup: (build) => void build.onLoad({ filter: /.*/ }, ({ path }) => void inputs.push(path)),
};
const entrypoints = process.argv.slice(2);
await Bun.build({ entrypoints, target: "browser", plugins: [list] }).catch(() => {});
console.log(JSON.stringify(inputs));
"#;

fn read_by_bun(
    project_dir: &Path,
    work_dir: &Path,
    entries: &[PathBuf],
) -> io::Result<Vec<PathBuf>> {
    let script = work_dir.join("js-inputs.mjs");
    fs::write(&script, LIST_BUN_INPUTS)?;
    let mut command = Command::new("bun");
    command.current_dir(project_dir).arg(&script).args(entries);
    let inputs = output_of(&mut command)?;
    fs::remove_file(script)?;
    serde_json::from_slice(&inputs).map_err(io::Error::other)
}

fn read_by_esbuild(
    project_dir: &Path,
    work_dir: &Path,
    entries: &[PathBuf],
) -> io::Result<Vec<PathBuf>> {
    let out_dir = work_dir.join("js-inputs");
    let metafile = out_dir.join("meta.json");
    fs::create_dir_all(&out_dir)?;
    let mut command = Command::new("esbuild");
    command.current_dir(project_dir).args(entries);
    command.args([
        "--bundle",
        "--platform=browser",
        "--format=esm",
        "--splitting",
    ]);
    for (flag, path) in [("outdir", &out_dir), ("metafile", &metafile)] {
        command.arg(format!("--{flag}={}", path.display()));
    }
    output_of(&mut command)?;
    let metafile: Metafile = serde_json::from_slice(&fs::read(metafile)?)?;
    let inputs = metafile.inputs.into_keys();
    Ok(inputs.map(|input| project_dir.join(input)).collect())
}

#[derive(Deserialize)]
struct ModuleGraph {
    modules: Vec<Module>,
}

#[derive(Deserialize)]
struct Module {
    specifier: String,
    local: Option<PathBuf>,
}

fn read_by_deno(
    project_dir: &Path,
    work_dir: &Path,
    entries: &[PathBuf],
) -> io::Result<Vec<PathBuf>> {
    // `deno info` takes one module.
    let root = work_dir.join("js-inputs.js");
    let mut imports = String::new();
    for entry in entries {
        imports.push_str(&format!(
            "import {:?};\n",
            import_specifier(entry, JsBundler::Deno)?
        ));
    }
    fs::write(&root, imports)?;
    let mut command = Command::new("deno");
    command.current_dir(project_dir).args(["info", "--json"]);
    if let Some(config) = detect_deno_config(project_dir) {
        command.arg("--config").arg(config);
    }
    let graph: ModuleGraph = serde_json::from_slice(&output_of(command.arg(&root))?)?;
    fs::remove_file(root)?;
    // Those of other sites have a copy on disk.
    let modules = graph.modules.into_iter();
    let modules = modules.filter(|module| module.specifier.starts_with("file:"));
    Ok(modules.filter_map(|module| module.local).collect())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};

    use super::{config_files, js_sources};
    use crate::js_bundle::{JsBundler, tool_is_available};

    // [spec:frosh:req:cli.smart-dev-watcher+12/test]
    #[test]
    fn configs_are_found_around_the_scripts() -> Result<(), String> {
        const FILES: [(&str, &str); 17] = [
            ("package.json", "{ \"workspaces\": [\"web\"] }"),
            ("deno.json", "{ \"workspace\": [\"./web/app\"] }"),
            ("web/deno.json", "{ \"tasks\": {} }"),
            (
                "web/app/deno.jsonc",
                "{ // Shared.\n \"importMap\": \"../maps/imports.json\" }",
            ),
            (
                "web/maps/imports.json",
                "{ \"imports\": { \"a\": \"./a.ts\" } }",
            ),
            ("web/maps/other.json", "{}"),
            ("web/app/js_islands/One.ts", ""),
            (
                "web/tsconfig.json",
                "{ \"extends\": [\"../base\", \"@tsconfig/x.json\"] }",
            ),
            ("base.json", "{ \"extends\": \"./base.json\" }"),
            ("web/package.json", "{ \"workspaces\": [\"app\"] }"),
            ("web/app/package.json", "{}"),
            ("web/app/jsconfig.json", "{}"),
            ("ui/package.json", "{}"),
            ("ui/jsconfig.json", "{ \"extends\": \"./common\" }"),
            ("ui/common.json", "{}"),
            (
                "ui/src/tsconfig.json",
                "{ \"extends\": \"./gone.json\", in the middle of an edit",
            ),
            ("ui/src/index.js", ""),
        ];

        struct Report {
            /// Those that are there, and those that are not.
            configs: [Vec<String>; 2],
        }

        fn produce() -> Report {
            let root = std::env::temp_dir().join(format!("frosh-configs-{}", std::process::id()));
            for (file, text) in FILES {
                let file = root.join(file);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, text).unwrap();
            }
            let root = fs::canonicalize(root).unwrap();
            let scripts = ["web/app/js_islands/One.ts", "ui/src/index.js"];
            let configs = config_files(&scripts.map(|file| root.join(file)).into());
            // The machine may have some above its folder for temporary files.
            let configs = configs
                .iter()
                .filter_map(|file| file.strip_prefix(&root).ok());
            let is_there = |file: &&Path| root.join(file).is_file();
            let (there, awaited): (Vec<_>, Vec<_>) = configs.partition(is_there);
            let configs = [there, awaited].map(|files| {
                let files = files.iter().map(|file| file.display().to_string());
                files.collect()
            });
            let _ = fs::remove_dir_all(&root);
            Report { configs }
        }

        fn assert_report(Report { configs }: Report) -> Result<(), String> {
            let expected = [
                "base.json",
                "deno.json",
                "package.json",
                "ui/common.json",
                "ui/jsconfig.json",
                "ui/package.json",
                "ui/src/tsconfig.json",
                "web/app/deno.jsonc",
                "web/app/jsconfig.json",
                "web/app/package.json",
                "web/maps/imports.json",
                "web/package.json",
                "web/tsconfig.json",
            ];
            let [there, awaited] = configs;
            if there != expected {
                return Err(format!("the configs are {there:?}"));
            }
            for file in [
                "jsconfig.json",
                "ui/src/./gone.json",
                "web/app/deno.json",
                "web/app/js_islands/tsconfig.json",
            ] {
                if !awaited.contains(&file.to_owned()) {
                    return Err(format!(
                        "{file} could appear, but only {awaited:?} are awaited"
                    ));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.smart-dev-watcher+12/test]
    #[test]
    fn bundlers_list_mapped_and_linked_scripts() -> Result<(), String> {
        const FILES: [(&str, &str); 10] = [
            (
                "app/js_islands/Hello.ts",
                "import { icon } from '@shared/icon.ts';\nimport { word } from 'ui';\n\
                 import { near } from './_near.ts';\n\
                 export function mount(el: Element) { el.textContent = icon + word + near; }",
            ),
            ("app/js_islands/_near.ts", "export const near = 1;"),
            (
                "app/js_islands/Two.js",
                "import { word } from 'ui'; import { old } from 'old';\n\
                 export function mount(el) { el.textContent = word + old; }",
            ),
            (
                "app/deno.json",
                "{\"nodeModulesDir\":\"manual\",\"imports\":{\"@shared/\":\"../shared/\"}}",
            ),
            (
                "app/tsconfig.json",
                "{\"compilerOptions\":{\"paths\":{\"@shared/*\":[\"../shared/*\"]}}}",
            ),
            (
                "app/package.json",
                "{\"dependencies\":{\"ui\":\"file:../ui\",\"old\":\"1.0.0\"}}",
            ),
            ("app/node_modules/old/index.js", "export const old = 1;"),
            ("shared/icon.ts", ""),
            ("ui/index.js", "export * from './word.js';"),
            ("ui/word.js", "export const word = 'w';"),
        ];

        struct Report {
            listed: Vec<(JsBundler, io::Result<Vec<String>>)>,
            /// By those that can tell, when a script does not build.
            listed_broken: Vec<(JsBundler, io::Result<Vec<String>>)>,
        }

        fn list(bundler: JsBundler, icon: &str) -> io::Result<Vec<String>> {
            let name = format!("frosh inputs {bundler:?} {}", std::process::id());
            let root = std::env::temp_dir().join(name);
            for (file, text) in FILES {
                let file = root.join(file);
                fs::create_dir_all(file.parent().unwrap())?;
                fs::write(file, text)?;
            }
            fs::write(root.join("shared/icon.ts"), icon)?;
            for (dir, name) in [("ui", "ui"), ("app/node_modules/old", "old")] {
                let package = format!(
                    "{{\"name\":\"{name}\",\"version\":\"1.0.0\",\"type\":\"module\",\"main\":\"index.js\"}}"
                );
                fs::write(root.join(dir).join("package.json"), package)?;
            }
            #[cfg(unix)]
            std::os::unix::fs::symlink(root.join("ui"), root.join("app/node_modules/ui"))?;
            let root = fs::canonicalize(root)?;
            let work_dir = root.join("app/dist/.frosh");
            fs::create_dir_all(&work_dir)?;
            let sources = js_sources(&root.join("app"), &work_dir, bundler)?;
            let relative = |file: PathBuf| {
                let file = file.strip_prefix(&root).unwrap_or(&file).to_path_buf();
                file.to_string_lossy().into_owned()
            };
            let sources = sources.into_iter().map(relative).collect();
            fs::remove_dir_all(root)?;
            Ok(sources)
        }

        fn produce() -> Report {
            let tools = [
                ("deno", JsBundler::Deno),
                ("bun", JsBundler::Bun),
                ("esbuild", JsBundler::Esbuild),
            ];
            let tools = tools
                .into_iter()
                .filter(|(program, _)| tool_is_available(program));
            let tools: Vec<_> = tools.map(|(_, bundler)| bundler).collect();
            let sound = |bundler| (bundler, list(bundler, "export const icon: string = 'i';"));
            let broken = |bundler| (bundler, list(bundler, "import './gone.ts';"));
            let listed_broken = tools.iter().filter(|it| **it != JsBundler::Esbuild);
            Report {
                listed_broken: listed_broken.copied().map(broken).collect(),
                listed: tools
                    .into_iter()
                    .chain([JsBundler::CopyEsm])
                    .map(sound)
                    .collect(),
            }
        }

        fn assert_report(
            Report {
                listed,
                listed_broken,
            }: Report,
        ) -> Result<(), String> {
            for (bundler, sources) in listed_broken {
                let sources = sources.map_err(|err| format!("{bundler:?}: {err}"))?;
                if !sources.contains(&"shared/icon.ts".to_owned()) {
                    return Err(format!(
                        "{bundler:?} leaves out the broken one: {sources:?}"
                    ));
                }
            }
            let islands = [
                "app/js_islands/Hello.ts",
                "app/js_islands/Two.js",
                "app/js_islands/_near.ts",
            ];
            let elsewhere = ["shared/icon.ts", "ui/index.js", "ui/word.js"];
            for (bundler, sources) in listed {
                let sources = sources.map_err(|err| format!("{bundler:?}: {err}"))?;
                let expected = match bundler {
                    JsBundler::CopyEsm => islands.to_vec(),
                    _ => [islands, elsewhere].concat(),
                };
                if sources != expected {
                    return Err(format!("{bundler:?} reads {sources:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }
}
