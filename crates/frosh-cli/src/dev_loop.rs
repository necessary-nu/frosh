//! Runs an app and builds it again after each edit.

use std::io;
use std::time::SystemTime;

use crate::build::CommandRunner;
use crate::dev::{ChildServerProcess, DevConfig, DevSession};
use crate::watch::SourceWatch;

pub fn run_dev_loop(config: DevConfig, runner: &dyn CommandRunner) -> io::Result<()> {
    let interval = config.poll_interval;
    let mut session = DevSession::new(config, runner, ChildServerProcess::default())?;
    // Before the build, which takes long enough to make edits in.
    let mut watch = SourceWatch::start(session.project_dir(), &session.outputs(), interval)?;
    let mut build_began = SystemTime::now();
    session.initial_start()?;
    loop {
        watch.follow(session.outside_sources(), build_began);
        let changed = watch.next_changes();
        build_began = SystemTime::now();
        if let Err(err) = session.handle_changes(&changed) {
            eprintln!("error: {err}");
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs;
    use std::io;
    use std::path::PathBuf;
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};

    use serde_json::json;

    use super::run_dev_loop;
    use crate::build::{CommandRunner, CommandSpec};
    use crate::dev::DevConfig;
    use crate::metadata::{Workspace, cargo_metadata, read_metadata};

    fn temp_app() -> PathBuf {
        let name = format!("frosh-dev-loop-{}", std::process::id());
        let root = std::env::temp_dir().join(name);
        let manifest = "[package]\nname = \"live-demo\"\n[lib]\ncrate-type = [\"cdylib\"]\n";
        for (file, text) in [
            ("Cargo.toml", manifest),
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
                    "kind": ["bin"], "crate_types": ["bin"], "name": "live-demo", "src_path": "",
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
            let root = temp_app();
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
}
