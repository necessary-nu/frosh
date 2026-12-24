//! How a server learns where its client is.

use std::io;

use crate::build::{BuildConfig, resolve_path};

/// Names the directory to an app that `frosh init` made. A build does not write it
/// into the binary: the files may be somewhere else by the time the server starts.
pub(crate) const DIST_DIR_ENV: &str = "DIST_DIR";

/// What to do when the server would not find the client that was built.
// [spec:frosh:req:cli.dist-dir]
pub(crate) fn elsewhere_note(config: &BuildConfig) -> io::Result<Option<String>> {
    let expected = resolve_path(&config.project_dir.join("dist"))?;
    let out_dir = resolve_path(&config.out_dir)?;
    if config.embed || out_dir == expected {
        return Ok(None);
    }
    Ok(Some(format!(
        "the server looks for its client in `dist/`, in the directory where it is started. To\n\
         have it use this one, start it with\n\
         `{DIST_DIR_ENV}={out_dir:?}`\n\
         An app that `frosh init` did not make, or did earlier, has to read {DIST_DIR_ENV} itself.\n\
         See\n\
         https://github.com/necessary-nu/frosh/blob/main/docs/advanced/cli-and-deployment.md"
    )))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io;
    use std::path::PathBuf;

    use crate::build::{BuildConfig, CommandRunner, CommandSpec, run_build};
    use crate::dev::{DevConfig, DevSession};
    use crate::init::{InitConfig, run_init};
    use crate::server_process::ServerProcess;

    struct NoCompiler;

    impl CommandRunner for NoCompiler {
        fn run(&self, _spec: &CommandSpec) -> io::Result<()> {
            Ok(())
        }
    }

    #[derive(Default)]
    struct StartedServer(Option<CommandSpec>);

    impl ServerProcess for &mut StartedServer {
        fn start(&mut self, spec: &CommandSpec) -> io::Result<()> {
            self.0 = Some(spec.clone());
            Ok(())
        }
        fn stop(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    // [spec:frosh:req:cli.dist-dir/test]
    #[test]
    fn servers_learn_where_their_client_is() -> Result<(), String> {
        struct Report {
            other_dir: PathBuf,
            /// What a build says for `--out-dir`, and with `--embed`.
            notes: Vec<(&'static str, bool, String)>,
            /// What `frosh dev` tells the server.
            told: Option<String>,
            app: String,
        }

        const BUILDS: [(&str, bool); 4] = [
            ("dist", false),
            ("src/../dist", false),
            ("out", false),
            ("out", true),
        ];

        fn produce() -> Report {
            let name = format!("frosh dist {}", std::process::id());
            let root = std::env::temp_dir().join(name);
            let init = InitConfig {
                target_dir: root.clone(),
                name: Some("shop".to_owned()),
                force: false,
                frosh_path: Some(PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))),
            };
            run_init(&init).unwrap();
            let root = fs::canonicalize(root).unwrap();
            let notes = BUILDS.map(|(out_dir, embed)| {
                let config = BuildConfig {
                    out_dir: root.join(out_dir),
                    embed,
                    ..BuildConfig::for_project(&root)
                };
                let output = run_build(&config, &NoCompiler).unwrap();
                (out_dir, embed, output.notes.join("\n"))
            });
            let config = DevConfig {
                out_dir: root.join("out"),
                ..DevConfig::for_project(&root)
            };
            let mut server = StartedServer::default();
            let session = DevSession::new(config, &NoCompiler, &mut server);
            session.unwrap().initial_start().unwrap();
            let started = server.0.unwrap();
            let app = fs::read_to_string(root.join("src/app.rs")).unwrap();
            let _ = fs::remove_dir_all(&root);
            Report {
                other_dir: root.join("out"),
                notes: notes.into(),
                told: started.env.get("DIST_DIR").cloned(),
                app,
            }
        }

        fn assert_report(
            Report {
                other_dir,
                notes,
                told,
                app,
            }: Report,
        ) -> Result<(), String> {
            for (out_dir, embed, note) in notes {
                let wanted = format!("DIST_DIR={other_dir:?}");
                let is_right = match out_dir == "out" && !embed {
                    true => note.contains(&wanted),
                    false => note.is_empty(),
                };
                if !is_right {
                    return Err(format!("into {out_dir}, embedded {embed}: {note:?}"));
                }
            }
            if told.map(PathBuf::from) != Some(other_dir) {
                return Err("frosh dev does not name its directory".to_owned());
            }
            if !app.contains("std::env::var(\"DIST_DIR\")") {
                return Err(format!("a new app does not read DIST_DIR: {app}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
