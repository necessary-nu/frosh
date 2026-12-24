use std::io;
use std::path::PathBuf;
use std::time::Duration;

use crate::build::{BuildConfig, CommandRunner, run_build};
use crate::dev::DevConfig;
use crate::dev_loop::run_dev_loop;
use crate::init::{FroshSource, InitConfig, run_init};
use crate::precompress::unused_embed_warning;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CliCommand {
    Init {
        target_dir: PathBuf,
        name: Option<String>,
        force: bool,
        frosh_path: Option<PathBuf>,
    },
    Gen {
        project_dir: PathBuf,
    },
    Build {
        project_dir: PathBuf,
        out_dir: Option<PathBuf>,
        release: bool,
        embed: bool,
    },
    Dev {
        project_dir: PathBuf,
        poll_ms: u64,
    },
    Help,
}

pub fn parse_args<I, S>(args: I) -> Result<CliCommand, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let raw: Vec<String> = args.into_iter().map(|s| s.as_ref().to_owned()).collect();
    let mut iter = raw.into_iter();
    let Some(subcmd) = iter.next() else {
        return Ok(CliCommand::Help);
    };

    match subcmd.as_str() {
        "help" | "-h" | "--help" => Ok(CliCommand::Help),
        "init" => {
            let mut target_dir: Option<PathBuf> = None;
            let mut name = None;
            let mut force = false;
            let mut frosh_path = None;

            while let Some(arg) = iter.next() {
                match arg.as_str() {
                    "--name" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "--name requires a package name".to_owned())?;
                        name = Some(val);
                    }
                    "--force" => force = true,
                    "--frosh-path" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "--frosh-path requires a path".to_owned())?;
                        frosh_path = Some(PathBuf::from(val));
                    }
                    "-h" | "--help" => return Ok(CliCommand::Help),
                    other if other.starts_with('-') => {
                        return Err(format!("unknown init flag `{other}`"));
                    }
                    positional => {
                        if target_dir.is_some() {
                            return Err(format!("unexpected extra init argument `{positional}`"));
                        }
                        target_dir = Some(PathBuf::from(positional));
                    }
                }
            }

            Ok(CliCommand::Init {
                target_dir: target_dir.unwrap_or_else(|| PathBuf::from(".")),
                name,
                force,
                frosh_path,
            })
        }
        "gen" => {
            let mut project_dir = PathBuf::from(".");

            while let Some(flag) = iter.next() {
                match flag.as_str() {
                    "--project-dir" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "--project-dir requires a path".to_owned())?;
                        project_dir = PathBuf::from(val);
                    }
                    "-h" | "--help" => return Ok(CliCommand::Help),
                    other => return Err(format!("unknown gen flag `{other}`")),
                }
            }

            Ok(CliCommand::Gen { project_dir })
        }
        "build" => {
            let mut project_dir = PathBuf::from(".");
            let mut out_dir = None;
            let mut release = false;
            let mut embed = false;

            while let Some(flag) = iter.next() {
                match flag.as_str() {
                    "--release" => release = true,
                    "--embed" => embed = true,
                    "--project-dir" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "--project-dir requires a path".to_owned())?;
                        project_dir = PathBuf::from(val);
                    }
                    "--out-dir" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "--out-dir requires a path".to_owned())?;
                        out_dir = Some(PathBuf::from(val));
                    }
                    "-h" | "--help" => return Ok(CliCommand::Help),
                    other => return Err(format!("unknown build flag `{other}`")),
                }
            }

            Ok(CliCommand::Build {
                project_dir,
                out_dir,
                release,
                embed,
            })
        }
        "dev" => {
            let mut project_dir = PathBuf::from(".");
            let mut poll_ms = 200u64;

            while let Some(flag) = iter.next() {
                match flag.as_str() {
                    "--project-dir" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "--project-dir requires a path".to_owned())?;
                        project_dir = PathBuf::from(val);
                    }
                    "--poll-ms" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "--poll-ms requires milliseconds".to_owned())?;
                        poll_ms = val
                            .parse::<u64>()
                            .map_err(|_| format!("invalid --poll-ms `{val}`"))?;
                    }
                    "-h" | "--help" => return Ok(CliCommand::Help),
                    other => return Err(format!("unknown dev flag `{other}`")),
                }
            }

            Ok(CliCommand::Dev {
                project_dir,
                poll_ms,
            })
        }
        other => Err(format!("unknown subcommand `{other}`")),
    }
}

pub fn dispatch(command: CliCommand, runner: &dyn CommandRunner) -> io::Result<String> {
    match command {
        CliCommand::Help => Ok(
            "frosh — Fresh 2 islands framework CLI\n\nUsage:\n  frosh init [dir] [--name <pkg>] [--force] [--frosh-path <path>]\n  frosh gen [--project-dir <dir>]\n  frosh build [--release] [--embed] [--project-dir <dir>] [--out-dir <dir>]\n  frosh dev [--project-dir <dir>] [--poll-ms <ms>]\n"
                .to_owned(),
        ),
        // [spec:frosh:req:cli.init+1]
        CliCommand::Init {
            target_dir,
            name,
            force,
            frosh_path,
        } => {
            let chose_frosh = frosh_path.is_some();
            let cfg = InitConfig {
                target_dir,
                name,
                force,
                frosh_path,
            };
            let out = run_init(&cfg)?;
            let mut summary = format!(
                "Initialized Frosh project `{}` in {} ({} files)\n",
                out.package_name,
                out.project_dir.display(),
                out.created_files.len() + out.replaced_files.len(),
            );
            if !chose_frosh {
                let reason = match out.frosh {
                    FroshSource::Commit { .. } => "the commit this CLI was built from",
                    FroshSource::Checkout(_) => {
                        "where this CLI was built, from code that is not published"
                    }
                };
                summary.push_str(&format!("\nDepends on {}\n  ({reason})\n", out.frosh.describe()));
            }
            if !out.replaced_files.is_empty() {
                summary.push_str("\nReplaced:\n");
                for file in &out.replaced_files {
                    summary.push_str(&format!("  {}\n", file.display()));
                }
            }
            if !out.gitignore_additions.is_empty() {
                summary.push_str(&format!(
                    "\nAdded to .gitignore: {}\n",
                    out.gitignore_additions.join(" ")
                ));
            }
            if let Some(workspace) = out.workspace {
                summary.push_str(&format!(
                    "\nIn the workspace of {}\n  \
                     Add \"{}\" to its `members`, unless they include it already.\n",
                    workspace.manifest.display(),
                    workspace.member,
                ));
                if workspace.mixes_features {
                    summary.push_str(
                        "  Set `resolver = \"3\"` under [workspace]. Otherwise Cargo builds crates for \
                         the browser with\n  the features that they have on the server.\n",
                    );
                }
                if !workspace.missing_profiles.is_empty() {
                    summary.push_str(&format!(
                        "  Add these lines too. The first build can take twice as long without \
                         them, and Cargo\n  ignores them in any other manifest:\n\n{}",
                        workspace.missing_profiles
                    ));
                }
            }
            summary.push_str(&format!(
                "\nNext steps:\n  cd {}\n  frosh dev",
                out.project_dir.display()
            ));
            Ok(summary)
        }
        // [spec:frosh:req:routing.generated-module+1]
        CliCommand::Gen { project_dir } => {
            match frosh_build::write_routes_module(&project_dir)? {
                Some(path) => Ok(format!("Generated routes module at {}", path.display())),
                None => Ok(format!(
                    "No routes directory found in {}",
                    project_dir.display()
                )),
            }
        }
        CliCommand::Dev {
            project_dir,
            poll_ms,
        } => {
            let mut cfg = DevConfig::for_project(project_dir);
            cfg.poll_interval = Duration::from_millis(poll_ms);
            run_dev_loop(cfg, runner)?;
            Ok("Dev server stopped".to_owned())
        }
        CliCommand::Build {
            project_dir,
            out_dir,
            release,
            embed,
        } => {
            let mut cfg = BuildConfig::for_project(project_dir);
            if let Some(dir) = out_dir {
                cfg.out_dir = dir;
            }
            cfg.release = release;
            cfg.embed = embed;
            let output = run_build(&cfg, runner)?;
            let mut summary = format!(
                "Built {} hashed assets into {} (manifest: {})",
                output.manifest.entries.len(),
                output.assets_dir.display(),
                output.manifest_path.display()
            );
            if let Some(warning) = unused_embed_warning(&output) {
                summary.push_str(&format!("\n\n{warning}"));
            }
            for note in &output.notes {
                summary.push_str(&format!("\n\nnote: {note}"));
            }
            Ok(summary)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{CliCommand, dispatch, parse_args};
    use crate::build::{CommandRunner, CommandSpec, sync_generated_routes_module};
    use crate::metadata::{Workspace, cargo_metadata, read_metadata};

    struct NoopRunner;
    impl CommandRunner for NoopRunner {
        fn run(&self, _spec: &CommandSpec) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn parse_args_handles_build_flags_and_errors() {
        let cmd = parse_args([
            "build",
            "--release",
            "--embed",
            "--project-dir",
            "/tmp/app",
            "--out-dir",
            "/tmp/out",
        ])
        .unwrap();
        assert_eq!(
            cmd,
            CliCommand::Build {
                project_dir: PathBuf::from("/tmp/app"),
                out_dir: Some(PathBuf::from("/tmp/out")),
                release: true,
                embed: true,
            }
        );

        assert_eq!(parse_args::<_, &str>([]).unwrap(), CliCommand::Help);
        assert_eq!(
            parse_args(["dev", "--project-dir", "/tmp/web", "--poll-ms", "50"]).unwrap(),
            CliCommand::Dev {
                project_dir: PathBuf::from("/tmp/web"),
                poll_ms: 50,
            }
        );
        assert_eq!(
            parse_args(["gen", "--project-dir", "/tmp/web"]).unwrap(),
            CliCommand::Gen {
                project_dir: PathBuf::from("/tmp/web"),
            }
        );
        assert!(parse_args(["unknown"]).is_err());
        assert!(parse_args(["build", "--bogus"]).is_err());
        assert!(parse_args(["init", "--bogus"]).is_err());
        assert!(parse_args(["init", "a", "b"]).is_err());
        assert_eq!(
            parse_args([
                "init",
                "my-site",
                "--name",
                "site-pkg",
                "--force",
                "--frosh-path",
                "../frosh",
            ])
            .unwrap(),
            CliCommand::Init {
                target_dir: PathBuf::from("my-site"),
                name: Some("site-pkg".to_owned()),
                force: true,
                frosh_path: Some(PathBuf::from("../frosh")),
            }
        );
        let help = dispatch(CliCommand::Help, &NoopRunner).unwrap();
        assert!(help.contains("frosh init"));
        assert!(help.contains("frosh gen"));
        assert!(help.contains("frosh build"));
        assert!(help.contains("frosh dev"));
    }

    #[test]
    fn dev_runs_without_a_reload_port() -> Result<(), String> {
        struct Report {
            help: String,
            port_flag: Result<CliCommand, String>,
            missing_project: Option<std::io::ErrorKind>,
        }

        fn produce() -> Report {
            let missing = std::env::temp_dir().join("frosh-cli-no-such-project");
            let dev = parse_args(["dev", "--project-dir", &missing.to_string_lossy()]).unwrap();
            Report {
                help: dispatch(CliCommand::Help, &NoopRunner).unwrap(),
                port_flag: parse_args(["dev", "--reload-port", "4000"]),
                missing_project: dispatch(dev, &NoopRunner).err().map(|err| err.kind()),
            }
        }

        fn assert_report(
            Report {
                help,
                port_flag,
                missing_project,
            }: Report,
        ) -> Result<(), String> {
            if !help.contains("frosh dev [--project-dir <dir>] [--poll-ms <ms>]") {
                return Err(format!("the usage of dev is missing from {help}"));
            }
            if port_flag != Err("unknown dev flag `--reload-port`".to_owned()) {
                return Err(format!("--reload-port gave {port_flag:?}"));
            }
            if missing_project != Some(std::io::ErrorKind::NotFound) {
                return Err(format!("a missing project gave {missing_project:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:routing.generated-module+1/test]
    #[test]
    fn gen_and_build_agree_on_the_state() -> Result<(), String> {
        struct Report {
            message: String,
            generated: String,
            rebuilt: String,
            help: String,
            state_flag: Result<CliCommand, String>,
        }

        fn produce() -> Report {
            let dir = std::env::temp_dir().join(format!("frosh-cli-gen-{}", std::process::id()));
            std::fs::create_dir_all(dir.join("src/routes/[[lang]]")).unwrap();
            let manifest = "[package]\nmetadata.frosh.state = \"crate::State\"\n";
            std::fs::write(dir.join("Cargo.toml"), manifest).unwrap();
            let page = dir.join("src/routes/[[lang]]/index.rs");
            std::fs::write(page, "pub async fn page() {}\n").unwrap();

            let module = || std::fs::read_to_string(dir.join("src/routes/mod.rs")).unwrap();
            let gen_args = ["gen", "--project-dir", &dir.to_string_lossy()];
            let message = dispatch(parse_args(gen_args).unwrap(), &NoopRunner).unwrap();
            let generated = module();
            sync_generated_routes_module(&dir).unwrap();
            let rebuilt = module();
            let _ = std::fs::remove_dir_all(&dir);
            Report {
                message,
                generated,
                rebuilt,
                help: dispatch(CliCommand::Help, &NoopRunner).unwrap(),
                state_flag: parse_args(["gen", "--state", "crate::Other"]),
            }
        }

        fn assert_report(
            Report {
                message,
                generated,
                rebuilt,
                help,
                state_flag,
            }: Report,
        ) -> Result<(), String> {
            if !message.contains("Generated routes module") {
                return Err(format!("frosh gen said {message:?}"));
            }
            for line in [
                "#[path = \"[[lang]]/index.rs\"]\npub mod lang_opt_index;",
                "pub fn build_fs_router() -> ::frosh::FsRouter<crate::State>",
            ] {
                if !generated.contains(line) {
                    return Err(format!("expected {line} in {generated}"));
                }
            }
            if generated != rebuilt {
                return Err(format!("frosh build changed the module: {rebuilt}"));
            }
            // A state that only `frosh gen` knows is lost in the next build.
            if state_flag.is_ok() || help.contains("--state") {
                return Err(format!("the state has a second source: {state_flag:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.init+1/test]
    #[test]
    fn init_prints_every_file_it_replaced() -> Result<(), String> {
        struct Report {
            summary: String,
            replaced: String,
        }

        fn produce() -> Report {
            let dir = std::env::temp_dir().join(format!("frosh-cli-force-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("src")).unwrap();
            std::fs::write(dir.join("src/lib.rs"), "// mine\n").unwrap();
            std::fs::write(dir.join(".gitignore"), "/dist\n").unwrap();
            let target = dir.to_string_lossy();
            let command = parse_args(["init", &target, "--force", "--frosh-path", "../.."]);
            let summary = dispatch(command.unwrap(), &NoopRunner).unwrap();
            let replaced = dir.join("src/lib.rs").display().to_string();
            let _ = std::fs::remove_dir_all(&dir);
            Report { summary, replaced }
        }

        fn assert_report(Report { summary, replaced }: Report) -> Result<(), String> {
            let expected = format!(
                "(16 files)\n\nReplaced:\n  {replaced}\n\n\
                 Added to .gitignore: /target /static/styles.css .DS_Store\n"
            );
            if !summary.contains(&expected) {
                return Err(format!("the summary leaves out a change: {summary}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.init-first-build+2/test]
    #[test]
    fn init_prints_what_the_workspace_lacks() -> Result<(), String> {
        struct Report {
            /// What the summary says about the workspace, for each root.
            advice: [String; 3],
        }

        const PROFILES: &str = "[profile.dev.package]\n\
             tree-sitter-generate = { opt-level = 2 }\n\
             smallbitvec = { opt-level = 2 }\n\n\
             [profile.release.package]\n\
             tree-sitter-generate = { opt-level = 2 }\n\
             smallbitvec = { opt-level = 2 }\n";

        fn produce() -> Report {
            let root =
                std::env::temp_dir().join(format!("frosh-cli-member-{}", std::process::id()));
            std::fs::create_dir_all(&root).unwrap();
            let root = std::fs::canonicalize(root).unwrap();
            let with_profiles = format!("[workspace]\nresolver = \"2\"\n{PROFILES}");
            let advice = ["[workspace]", &with_profiles, "[package]"].map(|manifest| {
                std::fs::write(root.join("Cargo.toml"), manifest).unwrap();
                let dir = root.join("sites/blog");
                let target = dir.to_string_lossy();
                let command = parse_args(["init", &target, "--frosh-path", "../.."]);
                let summary = dispatch(command.unwrap(), &NoopRunner).unwrap();
                std::fs::remove_dir_all(&dir).unwrap();
                let root = root.join("Cargo.toml").display().to_string();
                let (_, advice) = summary.split_once("files)\n").unwrap();
                advice.replace(&root, "ROOT")
            });
            let _ = std::fs::remove_dir_all(&root);
            Report { advice }
        }

        fn assert_report(Report { advice }: Report) -> Result<(), String> {
            let [with_nothing, with_profiles, alone] = advice;
            let member = "\nIn the workspace of ROOT\n  \
                Add \"sites/blog\" to its `members`, unless they include it already.\n";
            let resolver = "  Set `resolver = \"3\"` under [workspace].";
            if !with_nothing.starts_with(&format!("{member}{resolver}"))
                || !with_nothing.contains(PROFILES)
            {
                return Err(format!("the user has to guess: {with_nothing}"));
            }
            if !with_profiles.starts_with(&format!("{member}\nNext steps")) {
                return Err(format!(
                    "the root has the profiles already: {with_profiles}"
                ));
            }
            if !alone.starts_with("\nNext steps") {
                return Err(format!("there is no workspace: {alone}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.single-binary-output+1/test]
    #[test]
    fn embed_warns_when_the_app_ignores_it() -> Result<(), String> {
        /// Leaves the dependency list that Cargo writes beside a binary, naming
        /// the module or not. `None` takes it away again.
        struct CargoRunner {
            includes_module: Option<bool>,
        }

        impl CommandRunner for CargoRunner {
            fn run(&self, spec: &CommandSpec) -> std::io::Result<()> {
                let Some(module) = spec.env.get("FROSH_EMBEDDED_ASSETS") else {
                    return Ok(());
                };
                // The environment may name a target directory that others share.
                let workspace: Workspace = read_metadata(&mut cargo_metadata(&spec.cwd))?;
                let file = workspace.target_dir.join("debug/embed-demo.d");
                let Some(includes_module) = self.includes_module else {
                    return std::fs::remove_file(file);
                };
                std::fs::create_dir_all(file.parent().unwrap())?;
                let mut dep_info = "/app/target/debug/embed-demo: /app/src/main.rs".to_owned();
                if includes_module {
                    dep_info.push_str(&format!(" {}", module.replace(' ', "\\ ")));
                }
                std::fs::write(file, dep_info + "\n")
            }
        }

        struct Report {
            ignored: String,
            included: String,
            not_embedded: String,
            unknown: String,
        }

        fn produce() -> Report {
            let dir = std::env::temp_dir().join(format!("frosh cli embed {}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("src")).unwrap();
            std::fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();
            std::fs::write(dir.join("src/lib.rs"), "").unwrap();
            let manifest = "[package]\nname = \"embed-demo\"\n[lib]\ncrate-type = [\"cdylib\"]\n";
            std::fs::write(dir.join("Cargo.toml"), manifest).unwrap();
            let build = |embed: bool, includes_module: Option<bool>| {
                let command = CliCommand::Build {
                    project_dir: dir.clone(),
                    out_dir: None,
                    release: false,
                    embed,
                };
                dispatch(command, &CargoRunner { includes_module }).unwrap()
            };
            let report = Report {
                ignored: build(true, Some(false)),
                included: build(true, Some(true)),
                not_embedded: build(false, Some(false)),
                unknown: build(true, None),
            };
            let _ = std::fs::remove_dir_all(&dir);
            report
        }

        fn assert_report(
            Report {
                ignored,
                included,
                not_embedded,
                unknown,
            }: Report,
        ) -> Result<(), String> {
            if !ignored.contains("warning: --embed had no effect") {
                return Err(format!("no warning about the unused module: {ignored}"));
            }
            for summary in [included, not_embedded, unknown] {
                if summary.contains("warning") {
                    return Err(format!("a false warning: {summary}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.dual-target-build+2/test]
    // [spec:frosh:req:cli.minified-client-js/test]
    #[test]
    fn releases_do_without_the_tools_that_shrink_them() -> Result<(), String> {
        /// Has every program but one.
        struct ToolboxRunner {
            missing: &'static str,
        }

        impl CommandRunner for ToolboxRunner {
            fn run(&self, spec: &CommandSpec) -> std::io::Result<()> {
                if spec.program == self.missing {
                    return Err(std::io::ErrorKind::NotFound.into());
                }
                Ok(())
            }
        }

        struct Report {
            without_wasm_opt: Result<String, String>,
            without_wasm_bindgen: Result<String, String>,
            debug_without_wasm_opt: Result<String, String>,
        }

        fn produce() -> Report {
            let dir = std::env::temp_dir().join(format!("frosh-cli-tools-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("src")).unwrap();
            std::fs::write(dir.join("src/lib.rs"), "").unwrap();
            let manifest = "[package]\nname = \"demo\"\n[lib]\ncrate-type = [\"cdylib\"]\n";
            std::fs::write(dir.join("Cargo.toml"), manifest).unwrap();
            let build = |release: bool, missing: &'static str| {
                let command = CliCommand::Build {
                    project_dir: dir.clone(),
                    out_dir: None,
                    release,
                    embed: false,
                };
                dispatch(command, &ToolboxRunner { missing }).map_err(|err| err.to_string())
            };
            let report = Report {
                without_wasm_opt: build(true, "wasm-opt"),
                without_wasm_bindgen: build(true, "wasm-bindgen"),
                debug_without_wasm_opt: build(false, "wasm-opt"),
            };
            let _ = std::fs::remove_dir_all(&dir);
            report
        }

        fn assert_report(
            Report {
                without_wasm_opt,
                without_wasm_bindgen,
                debug_without_wasm_opt,
            }: Report,
        ) -> Result<(), String> {
            // The stand-ins for the bundlers write nothing either.
            let summary = without_wasm_opt?;
            for note in [
                "wasm-opt is not installed",
                "the client's JavaScript is larger",
            ] {
                if !summary.contains(&format!("\n\nnote: {note}")) {
                    return Err(format!("nothing says that {note}: {summary}"));
                }
            }
            if without_wasm_bindgen.is_ok() {
                return Err("a build without wasm-bindgen succeeded".to_owned());
            }
            let debug = debug_without_wasm_opt?;
            if debug.contains("note:") {
                return Err(format!("a debug build misses a tool: {debug}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.init-pinned-source/test]
    #[test]
    fn init_prints_the_frosh_it_chose() -> Result<(), String> {
        struct Report {
            summary: String,
            manifest: String,
        }

        fn produce() -> Report {
            let dir = std::env::temp_dir().join(format!("frosh-cli-source-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let command = parse_args(["init", &dir.to_string_lossy()]).unwrap();
            let summary = dispatch(command, &NoopRunner).unwrap();
            let manifest = std::fs::read_to_string(dir.join("Cargo.toml")).unwrap();
            let _ = std::fs::remove_dir_all(&dir);
            Report { summary, manifest }
        }

        fn assert_report(Report { summary, manifest }: Report) -> Result<(), String> {
            let source = summary
                .split_once("\nDepends on ")
                .and_then(|(_, rest)| rest.split_whitespace().next())
                .ok_or_else(|| format!("the summary does not name the source: {summary}"))?;
            if !manifest.contains(source) {
                return Err(format!("Cargo.toml does not use {source}: {manifest}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
