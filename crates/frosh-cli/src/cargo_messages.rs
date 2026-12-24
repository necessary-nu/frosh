//! Reads what Cargo says while it compiles.

use std::io;
use std::path::PathBuf;

use serde::Deserialize;

use crate::build::{BuildPlan, CommandRunner, CommandSpec};
use crate::metadata::Target;

#[derive(Deserialize)]
#[serde(tag = "reason", rename_all = "kebab-case")]
pub(crate) enum CargoMessage {
    /// A build script is done, or did not have to run again.
    BuildScriptExecuted {
        package_id: String,
        out_dir: PathBuf,
    },
    /// Something is compiled, or was already.
    CompilerArtifact {
        package_id: String,
        target: Target,
        /// `None` for what cannot be started.
        executable: Option<PathBuf>,
    },
    #[serde(other)]
    Other,
}

/// People get to see what they always do. A runner that cannot read the messages
/// hands none over.
pub(crate) fn run_cargo(
    runner: &dyn CommandRunner,
    spec: &CommandSpec,
    on_message: &mut dyn FnMut(&CargoMessage),
) -> io::Result<()> {
    let mut spec = spec.clone();
    let format = "--message-format=json-render-diagnostics";
    spec.args.push(format.to_owned());
    runner.run_reading(&spec, &mut |line| {
        if let Ok(message) = serde_json::from_str(line) {
            on_message(&message);
        }
    })
}

/// Answers where Cargo says that the server is. Its directory has another name if
/// Cargo's configuration names a build target.
// [spec:frosh:req:cli.server-path]
pub(crate) fn compile_server(
    runner: &dyn CommandRunner,
    plan: &BuildPlan,
    on_message: &mut dyn FnMut(&CargoMessage),
) -> io::Result<Option<PathBuf>> {
    let app = plan.workspace.app_in(&plan.compile_server.cwd)?;
    let server = app.server_binary()?;
    let mut found = None;
    run_cargo(runner, &plan.compile_server, &mut |message| {
        if let CargoMessage::CompilerArtifact {
            package_id,
            target,
            executable: Some(file),
        } = message
            && *package_id == app.id
            && target.is_binary()
            && server == Some(target.name.as_str())
        {
            found.get_or_insert_with(|| file.clone());
        }
        on_message(message);
    })?;
    Ok(found)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};

    use serde_json::json;

    use crate::build::{BuildConfig, CommandRunner, CommandSpec, run_build};
    use crate::dev::{DevConfig, DevSession};
    use crate::server_process::ServerProcess;

    /// Puts the server where a build target in its configuration would have it.
    struct CargoWithTarget {
        root: PathBuf,
    }

    impl CargoWithTarget {
        fn server(&self) -> PathBuf {
            self.root.join("target/some-triple/debug/shop")
        }
    }

    impl CommandRunner for CargoWithTarget {
        fn run(&self, _spec: &CommandSpec) -> io::Result<()> {
            Ok(())
        }

        fn run_reading(&self, spec: &CommandSpec, on_line: &mut dyn FnMut(&str)) -> io::Result<()> {
            if !spec
                .args
                .iter()
                .any(|arg| arg.starts_with("--message-format=json"))
            {
                return Err(io::Error::other("Cargo was not asked to say anything"));
            }
            if spec.args.iter().any(|arg| arg == "--lib") {
                return Ok(());
            }
            let app = format!("path+file://{}#shop@0.0.0", self.root.display());
            let other = self.root.join("other");
            on_line("Not a message");
            for (package, kind, name, executable) in [
                ("path+file:///elsewhere#shop@0.0.0", "bin", "shop", &other),
                (&app, "example", "shop", &other),
                (&app, "bin", "migrate", &other),
                (&app, "bin", "shop", &self.server()),
            ] {
                let target = json!({
                    "kind": [kind], "crate_types": ["bin"], "name": name, "src_path": "/a.rs",
                });
                let message = json!({
                    "reason": "compiler-artifact", "package_id": package, "target": target,
                    "executable": executable, "fresh": true,
                });
                on_line(&message.to_string());
            }
            on_line(r#"{ "reason": "build-finished", "success": true }"#);
            Ok(())
        }
    }

    #[derive(Default)]
    struct StartedServer(Option<PathBuf>);

    impl ServerProcess for &mut StartedServer {
        fn start(&mut self, spec: &CommandSpec) -> io::Result<()> {
            self.0 = Some(PathBuf::from(&spec.program));
            Ok(())
        }
        fn stop(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    // [spec:frosh:req:cli.server-path/test]
    #[test]
    fn servers_are_where_cargo_puts_them() -> Result<(), String> {
        struct Report {
            server: PathBuf,
            built: Option<PathBuf>,
            started: Option<PathBuf>,
        }

        fn write(root: &Path, file: &str, text: &str) {
            fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
            fs::write(root.join(file), text).unwrap();
        }

        fn produce() -> Report {
            let name = format!("frosh-messages-{}", std::process::id());
            let root = std::env::temp_dir().join(name);
            write(&root, "src/lib.rs", "");
            write(&root, "src/main.rs", "");
            write(&root, "src/bin/migrate.rs", "");
            let manifest = "[package]\nname = \"shop\"\n[lib]\ncrate-type = [\"cdylib\"]\n";
            write(&root, "Cargo.toml", manifest);
            // As Cargo spells it in its messages.
            let root = fs::canonicalize(root).unwrap();
            let cargo = CargoWithTarget { root: root.clone() };
            let built = run_build(&BuildConfig::for_project(&root), &cargo).unwrap();
            let mut started = StartedServer::default();
            let session = DevSession::new(DevConfig::for_project(&root), &cargo, &mut started);
            session.unwrap().initial_start().unwrap();
            let _ = fs::remove_dir_all(&root);
            Report {
                server: cargo.server(),
                built: built.server_binary,
                started: started.0,
            }
        }

        fn assert_report(
            Report {
                server,
                built,
                started,
            }: Report,
        ) -> Result<(), String> {
            if [&built, &started] != [&Some(server.clone()); 2] {
                return Err(format!(
                    "{server:?} is the server, but frosh built {built:?} and started {started:?}"
                ));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
