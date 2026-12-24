//! Makes the scripts that start the client small for a release.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::Path;

use crate::build::{CommandRunner, CommandSpec, collect_dir_files};
use crate::js_bundle::{JsBundler, plan_js_bundle_command, resolve_js_bundler};

/// Minifies `runtime` and `glue` in place. The glue, which `wasm-bindgen` wrote,
/// takes in the snippets beside it. After an error, each of the two is either
/// done or as it was, so the client works with what is there.
// [spec:frosh:req:cli.minified-client-js]
pub fn minify_client_js(
    runtime: &Path,
    glue: &Path,
    preferred_bundler: JsBundler,
    runner: &dyn CommandRunner,
) -> io::Result<()> {
    let bundler = resolve_js_bundler(preferred_bundler);
    // Everything beside the glue gets published, also what a bundler that fails
    // leaves behind.
    let work_dir = runtime.parent().unwrap_or(runtime);
    minify(runtime, work_dir, &BTreeSet::new(), bundler, runner)?;

    let pkg_dir = glue.parent().unwrap_or(glue);
    let snippets = pkg_dir.join("snippets");
    let mut files = Vec::new();
    collect_dir_files(&snippets, &mut files)?;
    let mut elsewhere = foreign_imports(&fs::read_to_string(glue)?);
    for file in &files {
        let script = String::from_utf8_lossy(&fs::read(file)?).into_owned();
        // It finds other files by its own address, or tells it to someone.
        if script.contains("import.meta") {
            return Err(io::Error::other(format!(
                "{} uses `import.meta`, so it has to stay a file of its own",
                file.strip_prefix(pkg_dir).unwrap_or(file).display()
            )));
        }
        elsewhere.extend(foreign_imports(&script));
    }
    minify(glue, work_dir, &elsewhere, bundler, runner)?;
    if !files.is_empty() {
        fs::remove_dir_all(snippets)?;
    }
    Ok(())
}

fn minify(
    script: &Path,
    work_dir: &Path,
    elsewhere: &BTreeSet<String>,
    bundler: JsBundler,
    runner: &dyn CommandRunner,
) -> io::Result<()> {
    let name = script.file_name().unwrap_or_default();
    let minified = work_dir.join(name).with_extension("min.js");
    let Some(command) = plan_minify_command(script, &minified, elsewhere, bundler) else {
        return Err(io::Error::other(
            "Deno, Bun and esbuild can minify it, and none of them is installed",
        ));
    };
    runner.run(&command)?;
    fs::rename(minified, script)
}

/// Imports named in `elsewhere` stay imports. Bundlers go by the exact name: a
/// pattern such as `/*` would also match the path on disk of every other file.
fn plan_minify_command(
    script: &Path,
    minified: &Path,
    elsewhere: &BTreeSet<String>,
    bundler: JsBundler,
) -> Option<CommandSpec> {
    let dir = script.parent().unwrap_or(script);
    let mut command = plan_js_bundle_command(dir, script, minified, bundler, true)?;
    let (own_args, external): (&[&str], _) = match bundler {
        // The app's `deno.json` is for the app's own scripts.
        JsBundler::Deno => (&["--quiet", "--no-config"], "--external="),
        // The glue lists some imports twice, which is a warning each time.
        JsBundler::Esbuild => (&["--log-level=error"], "--external:"),
        _ => (&[], "--external="),
    };
    let external = elsewhere.iter().map(|name| format!("{external}{name}"));
    let own_args = own_args.iter().map(|arg| arg.to_string());
    command.args.extend(own_args.chain(external));
    Some(command)
}

/// What `script` imports from anywhere but a path relative to its own.
fn foreign_imports(script: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let mut before = "";
    for text in script.split(['"', '\'', '`']) {
        let keywords = ["from", "import", "import("];
        let is_import = keywords.iter().any(|it| before.trim_end().ends_with(it));
        if is_import && !text.starts_with('.') {
            names.insert(text.to_owned());
        }
        before = text;
    }
    names
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use frosh_server::client_runtime_js;

    use super::minify_client_js;
    use crate::build::{CommandRunner, CommandSpec, SystemRunner, collect_dir_files};
    use crate::js_bundle::{JsBundler, tool_is_available};

    /// As `wasm-bindgen` writes it, with an import that the app has elsewhere.
    const GLUE: &str = r#"import { greet } from './snippets/app-1/inline0.js';
import * as import1 from "./snippets/app-1/inline0.js"
import * as import2 from "/vendor/map.js"
export function frosh_hydrate_document() { return greet(import2); }
export function frosh_hydrate_root(root, state_json) { return [root, state_json]; }
const imports = { "./snippets/app-1/inline0.js": import1, "./snippets/app-1/inline0.js": import1 };
async function __wbg_init(module_or_path) {
    ({module_or_path} = module_or_path);
    return [imports, module_or_path ?? new URL('app_bg.wasm', import.meta.url)];
}
export { __wbg_init as default };
"#;
    const SNIPPET: &str = "import far from \"https://example.com/far.js\";\n\
                           // Says hello.\nexport const greet = (map) => [\"hello\", far, map];\n";

    /// A client before it is minified, in a directory with an unusual name.
    struct Client {
        dir: PathBuf,
        runtime: PathBuf,
        glue: PathBuf,
    }

    impl Client {
        fn new(name: &str, snippet: &str) -> Self {
            let name = format!("frosh client 100% #{name} {}", std::process::id());
            let dir = std::env::temp_dir().join(name);
            let snippets = dir.join("pkg/snippets/app-1");
            fs::create_dir_all(&snippets).unwrap();
            fs::write(snippets.join("inline0.js"), snippet).unwrap();
            let (runtime, glue) = (dir.join("runtime.js"), dir.join("pkg/app.js"));
            fs::write(&runtime, client_runtime_js()).unwrap();
            fs::write(&glue, GLUE).unwrap();
            Self { dir, runtime, glue }
        }

        fn files(&self) -> Vec<String> {
            let mut files = Vec::new();
            collect_dir_files(&self.dir.join("pkg"), &mut files).unwrap();
            let names = files.iter().map(|file| file.file_name().unwrap());
            names
                .map(|name| name.to_string_lossy().into_owned())
                .collect()
        }
    }

    impl Drop for Client {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    // [spec:frosh:req:cli.minified-client-js/test]
    #[test]
    fn minified_scripts_do_what_the_sources_do() -> Result<(), String> {
        struct Minified {
            bundler: JsBundler,
            outcome: io::Result<()>,
            files: Vec<String>,
            glue: String,
            runtime: String,
            /// What the tests in `js/` say of the minified runtime.
            failures: Option<String>,
        }

        struct Report {
            minified: Vec<Minified>,
        }

        fn test_runtime(client: &Client) -> Option<String> {
            fs::rename(&client.runtime, client.dir.join("served.js")).unwrap();
            let sources = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../js");
            for file in fs::read_dir(sources).unwrap() {
                let file = file.unwrap();
                fs::copy(file.path(), client.dir.join(file.file_name())).unwrap();
            }
            // Not for `own_markup.js`: the fake browser imports it before there is
            // a document, which the runtime reads as it loads.
            for module in ["page_head", "runtime", "client_nav"] {
                let module = client.dir.join(format!("{module}.js"));
                fs::write(module, "export * from \"./served.js\";\n").unwrap();
            }
            fs::write(client.dir.join("package.json"), r#"{ "type": "module" }"#).unwrap();
            let mut node = Command::new("node");
            let output = node.arg("--test").current_dir(&client.dir).output();
            let output = output.expect("this test needs Node.js");
            let printed = String::from_utf8_lossy(&output.stdout).into_owned();
            let has_passed = output.status.success() && !printed.contains("tests 0");
            (!has_passed).then_some(printed)
        }

        fn produce() -> Report {
            let installed = [
                ("deno", JsBundler::Deno),
                ("bun", JsBundler::Bun),
                ("esbuild", JsBundler::Esbuild),
            ];
            let installed = installed
                .into_iter()
                .filter(|(program, _)| tool_is_available(program));
            let minified = installed.map(|(program, bundler)| {
                let client = Client::new(program, SNIPPET);
                let outcome =
                    minify_client_js(&client.runtime, &client.glue, bundler, &SystemRunner);
                Minified {
                    bundler,
                    outcome,
                    files: client.files(),
                    glue: fs::read_to_string(&client.glue).unwrap(),
                    runtime: fs::read_to_string(&client.runtime).unwrap(),
                    failures: test_runtime(&client),
                }
            });
            Report {
                minified: minified.collect(),
            }
        }

        fn assert_report(Report { minified }: Report) -> Result<(), String> {
            for Minified {
                bundler,
                outcome,
                files,
                glue,
                runtime,
                failures,
            } in minified
            {
                outcome.map_err(|err| format!("{bundler:?}: {err}"))?;
                if files != ["app.js"] {
                    return Err(format!("{bundler:?} leaves {files:?} to serve"));
                }
                for text in [
                    "from\"/vendor/map.js\"",
                    "from\"https://example.com/far.js\"",
                    "\"hello\"",
                    "module_or_path",
                    " as default",
                    " as frosh_hydrate_document",
                    " as frosh_hydrate_root",
                ] {
                    if !glue.contains(text) {
                        return Err(format!("{bundler:?} drops `{text}`: {glue}"));
                    }
                }
                if glue.contains("Says hello") || runtime.len() * 2 > client_runtime_js().len() {
                    return Err(format!("{bundler:?} does not minify: {glue}\n{runtime}"));
                }
                if let Some(failures) = failures {
                    return Err(format!("{bundler:?} breaks the runtime: {failures}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.minified-client-js/test]
    #[test]
    fn scripts_stay_whole_when_they_cannot_be_minified() -> Result<(), String> {
        /// Fails for the script that has this in it, halfway.
        struct BrokenBundler(&'static str);

        impl CommandRunner for BrokenBundler {
            fn run(&self, spec: &CommandSpec) -> io::Result<()> {
                let is_file = |arg: &&String| Path::new(arg.as_str()).is_file();
                let script = spec.args.iter().find(is_file).unwrap();
                let option = spec
                    .args
                    .iter()
                    .find_map(|it| it.strip_prefix("--outfile="));
                let is_broken = fs::read_to_string(script)?.contains(self.0);
                fs::write(option.unwrap(), if is_broken { "ma" } else { "made" })?;
                match is_broken {
                    true => Err(io::Error::other("broken")),
                    false => Ok(()),
                }
            }
        }

        struct Attempt {
            why: &'static str,
            error: String,
            files: Vec<String>,
            keeps_glue: bool,
            runtime: String,
        }

        struct Report {
            attempts: Vec<Attempt>,
        }

        const WORKER: &str = "export const worker = () => new Worker(\n\
                              new URL(\"./worker.js\", import.meta.url));\n";

        fn produce() -> Report {
            let nothing = "found in no script";
            let cases = [
                ("installed", JsBundler::CopyEsm, SNIPPET, nothing),
                ("import.meta", JsBundler::Esbuild, WORKER, nothing),
                ("broken", JsBundler::Esbuild, SNIPPET, "hydrateJsIslands"),
                ("broken", JsBundler::Esbuild, SNIPPET, "__wbg_init"),
            ];
            let attempts = cases.map(|(why, bundler, snippet, breaks_on)| {
                let client = Client::new(breaks_on, snippet);
                let runner = BrokenBundler(breaks_on);
                let outcome = minify_client_js(&client.runtime, &client.glue, bundler, &runner);
                Attempt {
                    why,
                    error: outcome.err().map(|err| err.to_string()).unwrap_or_default(),
                    files: client.files(),
                    keeps_glue: fs::read_to_string(&client.glue).unwrap() == GLUE,
                    runtime: fs::read_to_string(&client.runtime).unwrap(),
                }
            });
            Report {
                attempts: attempts.into(),
            }
        }

        fn assert_report(Report { attempts }: Report) -> Result<(), String> {
            for Attempt {
                why,
                error,
                files,
                keeps_glue,
                runtime,
            } in attempts
            {
                if !error.contains(why) {
                    return Err(format!("`{why}` was reported as `{error}`"));
                }
                if files != ["app.js", "inline0.js"] || !keeps_glue {
                    return Err(format!("{error}: the glue changed, beside {files:?}"));
                }
                if runtime != "made" && runtime != client_runtime_js() {
                    return Err(format!("{error}: half a runtime is left: {runtime}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }
}
