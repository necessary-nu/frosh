//! Reads what Cargo says while it compiles.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Deserialize;

use crate::build::{BuildPlan, CommandRunner, CommandSpec};
use crate::metadata::Target;
use crate::runner::start_error;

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

/// Where Cargo says that the server is, by the build target it is for. There are
/// several if Cargo's configuration names several.
#[derive(Default)]
pub(crate) struct Servers(BTreeMap<String, PathBuf>);

// [spec:frosh:req:cli.server-path+1]
impl Servers {
    /// The one to start. A single one is taken as it is: it may run here even if it
    /// is for another machine, as Macs can do. Of several, nothing tells which does.
    pub(crate) fn to_start(&self, project_dir: &Path) -> io::Result<Option<PathBuf>> {
        if self.0.len() < 2 {
            return Ok(self.0.values().next().cloned());
        }
        let host = host_target(project_dir)?;
        if let Some(server) = self.0.get(&host) {
            return Ok(Some(server.clone()));
        }
        let targets: Vec<&str> = self.0.keys().map(String::as_str).collect();
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "Cargo is configured to build the server for {}, and not for this machine, which \
                 is {host}. Add that to `target` under `[build]` in .cargo/config.toml, or set \
                 CARGO_BUILD_TARGET={host} for frosh dev",
                targets.join(", ")
            ),
        ))
    }

    /// The one to name after a build. It does not have to run here.
    pub(crate) fn to_report(&self, project_dir: &Path) -> Option<PathBuf> {
        let is_one_of_several = self.0.len() > 1;
        let host = is_one_of_several.then(|| host_target(project_dir).ok());
        let own = host.flatten().and_then(|host| self.0.get(&host));
        own.or_else(|| self.0.values().next()).cloned()
    }
}

/// The build target that Cargo has for this machine.
fn host_target(project_dir: &Path) -> io::Result<String> {
    let mut cargo = Command::new("cargo");
    let output = cargo.arg("-vV").current_dir(project_dir).output();
    let output = output.map_err(|err| start_error("cargo", project_dir, err))?;
    let version = String::from_utf8_lossy(&output.stdout);
    let host = version.lines().find_map(|line| line.strip_prefix("host: "));
    host.map(str::to_owned)
        .ok_or_else(|| io::Error::other("`cargo -vV` does not name this machine"))
}

// [spec:frosh:req:cli.server-path+1]
pub(crate) fn compile_server(
    runner: &dyn CommandRunner,
    plan: &BuildPlan,
    on_message: &mut dyn FnMut(&CargoMessage),
) -> io::Result<Servers> {
    let app = plan.workspace.app_in(&plan.compile_server.cwd)?;
    let server = app.server_binary()?;
    let mut servers = Servers::default();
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
            // The path ends in `<target>/debug/shop`.
            let target = file.ancestors().nth(2).and_then(Path::file_name);
            let target = target.unwrap_or_default().to_string_lossy();
            servers.0.insert(target.into_owned(), file.clone());
        }
        on_message(message);
    })?;
    Ok(servers)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};

    use serde_json::json;

    use super::host_target;
    use crate::build::{BuildConfig, CommandRunner, CommandSpec, run_build};
    use crate::dev::{DevConfig, DevSession};
    use crate::server_process::ServerProcess;

    /// Puts the server where the build targets in its configuration would have it.
    struct CargoWithTargets {
        root: PathBuf,
        /// In the order in which Cargo is done with them.
        targets: Vec<String>,
    }

    impl CargoWithTargets {
        fn server(&self, target: &str) -> PathBuf {
            self.root.join(format!("target/{target}/debug/shop"))
        }
    }

    impl CommandRunner for CargoWithTargets {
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
            let others = [
                (
                    "path+file:///elsewhere#shop@0.0.0",
                    "bin",
                    "shop",
                    other.clone(),
                ),
                (&app, "example", "shop", other.clone()),
                (&app, "bin", "migrate", other),
            ];
            let targets = self.targets.iter();
            let servers = targets.map(|target| (&*app, "bin", "shop", self.server(target)));
            for (package, kind, name, executable) in others.into_iter().chain(servers) {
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

    // [spec:frosh:req:cli.server-path+1/test]
    #[test]
    fn servers_are_where_cargo_puts_them() -> Result<(), String> {
        struct Case {
            targets: Vec<String>,
            /// The target of the server that `frosh build` names.
            built: Option<String>,
            /// That of the one that `frosh dev` starts, or why it starts none.
            started: Result<Option<String>, String>,
        }

        struct Report {
            host: String,
            cases: Vec<Case>,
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
            let host = host_target(&root).unwrap();
            let targets = [
                vec!["z-other"],
                vec!["a-other", &host, "z-other"],
                vec!["z-other", "a-other"],
            ];
            let cases = targets.map(|targets| {
                let targets: Vec<String> = targets.into_iter().map(str::to_owned).collect();
                let cargo = CargoWithTargets {
                    root: root.clone(),
                    targets: targets.clone(),
                };
                let target_of = |server: PathBuf| {
                    let mut targets = targets.iter();
                    targets.find(|it| cargo.server(it) == server).cloned()
                };
                let built = run_build(&BuildConfig::for_project(&root), &cargo).unwrap();
                let mut server = StartedServer::default();
                let config = DevConfig::for_project(&root);
                let mut session = DevSession::new(config, &cargo, &mut server).unwrap();
                let started = session.initial_start().map_err(|err| err.to_string());
                drop(session);
                Case {
                    built: built.server_binary.and_then(target_of),
                    started: started.map(|()| server.0.and_then(target_of)),
                    targets,
                }
            });
            let _ = fs::remove_dir_all(&root);
            Report {
                host,
                cases: cases.into(),
            }
        }

        fn assert_report(Report { host, cases }: Report) -> Result<(), String> {
            for Case {
                targets,
                built,
                started,
            } in cases
            {
                let own = targets.iter().find(|target| **target == host);
                let expected = own.or(targets.iter().min());
                if built.as_ref() != expected {
                    return Err(format!("of {targets:?}, frosh build names {built:?}"));
                }
                let is_startable = own.is_some() || targets.len() == 1;
                let is_right = match &started {
                    Ok(started) => is_startable && started.as_ref() == expected,
                    Err(err) => {
                        let mut names = targets.iter().chain([&host]);
                        !is_startable && names.all(|name| err.contains(name))
                    }
                };
                if !is_right {
                    return Err(format!("of {targets:?}, frosh dev starts {started:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }
}
