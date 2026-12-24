//! Runs an app and builds it again after each edit.

use std::io;
use std::time::SystemTime;

use crate::build::CommandRunner;
use crate::dev::{DevConfig, DevSession};
use crate::server_process::ChildServerProcess;
use crate::watch::SourceWatch;

pub fn run_dev_loop(config: DevConfig, runner: &dyn CommandRunner) -> io::Result<()> {
    let interval = config.poll_interval;
    let mut session = DevSession::new(config, runner, ChildServerProcess::default())?;
    // Before the build, which takes long enough to make edits in.
    let mut watch = SourceWatch::start(session.project_dir(), session.outputs(), interval)?;
    let mut build_began = SystemTime::now();
    session.initial_start()?;
    loop {
        watch.follow(session.outside_sources(), build_began);
        let changed = watch.next_changes();
        build_began = SystemTime::now();
        if let Err(err) = session.handle_changes(&changed) {
            eprintln!("error: {err}");
        }
        watch.leave_out(session.outputs());
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs;
    use std::io;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};

    use serde_json::json;

    use super::run_dev_loop;
    use crate::build::{CommandRunner, CommandSpec};
    use crate::dev::DevConfig;
    use crate::metadata::{Workspace, cargo_metadata, read_metadata};

    /// Its names are used nowhere else, since tests may share a target directory with
    /// each other and with real builds.
    fn temp_app(test: &str) -> PathBuf {
        let name = format!("frosh-dev-loop-{test}-{}", std::process::id());
        let root = std::env::temp_dir().join(name);
        let manifest =
            format!("[package]\nname = \"loop-{test}\"\n[lib]\ncrate-type = [\"cdylib\"]\n");
        for (file, text) in [
            ("Cargo.toml", manifest.as_str()),
            ("src/lib.rs", ""),
            ("src/main.rs", "fn main() {}"),
        ] {
            let file = root.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }
        root
    }

    // [spec:frosh:req:cli.dev-outputs/test]
    #[test]
    fn builds_cause_no_builds() -> Result<(), String> {
        /// Writes to a build directory of its own, as its configuration says, and
        /// tells of each build.
        struct TidyCargo {
            root: PathBuf,
            builds: mpsc::Sender<()>,
        }

        impl CommandRunner for TidyCargo {
            fn run(&self, spec: &CommandSpec) -> io::Result<()> {
                if spec.program == "cargo" && !spec.args.contains(&"--lib".to_owned()) {
                    let written = format!("{:?}", Instant::now());
                    fs::create_dir_all(self.root.join("out/build"))?;
                    fs::write(self.root.join("out/build/unit.o"), written)?;
                    self.builds.send(()).map_err(io::Error::other)?;
                }
                Ok(())
            }

            fn run_reading(
                &self,
                spec: &CommandSpec,
                on_line: &mut dyn FnMut(&str),
            ) -> io::Result<()> {
                let workspace: Workspace = read_metadata(&mut cargo_metadata(&self.root))?;
                let target = json!({
                    "kind": ["bin"], "crate_types": ["bin"], "name": "loop-quiet", "src_path": "",
                });
                // A server that ends at once, wherever the system has it.
                let message = json!({
                    "reason": "compiler-artifact", "package_id": workspace.packages[0].id,
                    "target": target, "executable": "true",
                });
                on_line(&message.to_string());
                self.run(spec)
            }
        }

        struct Report {
            has_started: bool,
            without_an_edit: usize,
            after_an_edit: usize,
        }

        fn produce() -> Report {
            let root = temp_app("quiet");
            fs::create_dir_all(root.join(".cargo")).unwrap();
            let config = "[build]\nbuild-dir = \"out/build\"\n";
            fs::write(root.join(".cargo/config.toml"), config).unwrap();
            let (builds, seen) = mpsc::channel();
            let cargo = TidyCargo {
                root: root.clone(),
                builds,
            };
            let config = DevConfig {
                poll_interval: Duration::from_millis(20),
                ..DevConfig::for_project(&root)
            };
            // It goes on until this process ends.
            thread::spawn(move || run_dev_loop(config, &cargo));
            let has_started = seen.recv_timeout(Duration::from_secs(20)).is_ok();
            let count = || {
                let next = || seen.recv_timeout(Duration::from_secs(1)).ok();
                std::iter::from_fn(next).take(3).count()
            };
            let without_an_edit = count();
            fs::write(root.join("src/lib.rs"), "// Edited.").unwrap();
            let after_an_edit = count();
            // It finds no manifest from now on, and builds nothing more.
            let _ = fs::remove_dir_all(&root);
            Report {
                has_started,
                without_an_edit,
                after_an_edit,
            }
        }

        fn assert_report(
            Report {
                has_started,
                without_an_edit,
                after_an_edit,
            }: Report,
        ) -> Result<(), String> {
            if !has_started {
                return Err("nothing was built".to_owned());
            }
            if (without_an_edit, after_an_edit) != (0, 1) {
                return Err(format!(
                    "{without_an_edit} builds without an edit, and {after_an_edit} after one"
                ));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.dev-names/test]
    #[test]
    fn renamed_apps_are_followed() -> Result<(), String> {
        /// Makes a server that logs its path, where the configuration of the moment
        /// wants it, unless the library is `broken`.
        struct RenamedCargo {
            root: PathBuf,
            packaged: mpsc::Sender<PathBuf>,
        }

        impl CommandRunner for RenamedCargo {
            fn run(&self, spec: &CommandSpec) -> io::Result<()> {
                if spec.program != "cargo" {
                    let module = PathBuf::from(&spec.args[0]);
                    return self.packaged.send(module).map_err(io::Error::other);
                }
                if fs::read_to_string(self.root.join("src/lib.rs"))? == "broken" {
                    return Err(io::Error::other("does not compile"));
                }
                let workspace: Workspace = read_metadata(&mut cargo_metadata(&self.root))?;
                let name = workspace.packages[0].server_binary()?.unwrap();
                let server = workspace.target_dir.join("debug").join(name);
                let log = self.root.join("target/started");
                let script = format!("#!/bin/sh\necho \"$0\" >> '{}'\n", log.display());
                fs::create_dir_all(server.parent().unwrap())?;
                fs::create_dir_all(log.parent().unwrap())?;
                fs::write(&server, script)?;
                fs::set_permissions(server, fs::Permissions::from_mode(0o755))
            }
        }

        struct Report {
            /// What was packaged after each edit, and should have been.
            modules: Vec<(Option<PathBuf>, PathBuf)>,
            /// Without its directory, and without repetitions.
            servers: Vec<String>,
            builds_while_broken: usize,
        }

        fn produce() -> Report {
            let root = temp_app("renamed");
            let (packaged, seen) = mpsc::channel();
            let cargo = RenamedCargo {
                root: root.clone(),
                packaged,
            };
            let config = DevConfig {
                poll_interval: Duration::from_millis(20),
                ..DevConfig::for_project(&root)
            };
            // It goes on until this process ends.
            thread::spawn(move || run_dev_loop(config, &cargo));
            let module = |library: &str| {
                let packaged = seen.recv_timeout(Duration::from_secs(20)).ok();
                let workspace = read_metadata::<Workspace>(&mut cargo_metadata(&root)).unwrap();
                let modules = workspace.target_dir.join("wasm32-unknown-unknown/debug");
                (packaged, modules.join(format!("{library}.wasm")))
            };
            let mut modules = vec![module("loop_renamed")];

            let manifest = "[package]\nname = \"loop-renamed\"\n\
                            [lib]\nname = \"loop_web\"\ncrate-type = [\"cdylib\"]\n\
                            [[bin]]\nname = \"loop-server\"\npath = \"src/main.rs\"\n";
            fs::write(root.join("Cargo.toml"), manifest).unwrap();
            modules.push(module("loop_web"));

            fs::write(root.join("src/lib.rs"), "broken").unwrap();
            fs::create_dir_all(root.join(".cargo")).unwrap();
            let config = "[build]\ntarget-dir = \"out/cargo\"\n";
            fs::write(root.join(".cargo/config.toml"), config).unwrap();
            let next = || seen.recv_timeout(Duration::from_secs(1)).ok();
            let builds_while_broken = std::iter::from_fn(next).take(3).count();
            fs::write(root.join("src/lib.rs"), "// Repaired.").unwrap();
            modules.push(module("loop_web"));
            // The last server may not have written its line yet.
            let started = || fs::read_to_string(root.join("target/started")).unwrap_or_default();
            let deadline = Instant::now() + Duration::from_secs(10);
            while started().lines().count() < 3 && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(20));
            }
            let started = started();
            for server in started.lines() {
                let _ = fs::remove_file(server);
            }
            let servers = started
                .lines()
                .filter_map(|server| server.rsplit('/').next());
            let servers = servers.map(str::to_owned).collect();
            // It finds no manifest from now on, and builds nothing more.
            let _ = fs::remove_dir_all(&root);
            Report {
                modules,
                servers,
                builds_while_broken,
            }
        }

        fn assert_report(
            Report {
                modules,
                servers,
                builds_while_broken,
            }: Report,
        ) -> Result<(), String> {
            for (packaged, expected) in modules {
                if packaged.as_ref() != Some(&expected) {
                    return Err(format!(
                        "the client is {expected:?}, but {packaged:?} was taken"
                    ));
                }
            }
            if servers != ["loop-renamed", "loop-server", "loop-server"] {
                return Err(format!("the servers that ran are {servers:?}"));
            }
            if builds_while_broken != 0 {
                return Err("a client was packaged that does not compile".to_owned());
            }
            Ok(())
        }

        assert_report(produce())
    }
}
