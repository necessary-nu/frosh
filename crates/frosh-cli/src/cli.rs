use std::io;
use std::path::PathBuf;

use crate::build::{BuildConfig, CommandRunner, run_build};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CliCommand {
    Build {
        project_dir: PathBuf,
        out_dir: Option<PathBuf>,
        release: bool,
        embed: bool,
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
        other => Err(format!("unknown subcommand `{other}`")),
    }
}

pub fn dispatch(command: CliCommand, runner: &dyn CommandRunner) -> io::Result<String> {
    match command {
        CliCommand::Help => Ok(
            "frosh — Fresh 2 islands framework CLI\n\nUsage:\n  frosh build [--release] [--embed] [--project-dir <dir>] [--out-dir <dir>]\n"
                .to_owned(),
        ),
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
            Ok(format!(
                "Built {} hashed assets into {} (manifest: {})",
                output.manifest.entries.len(),
                output.assets_dir.display(),
                output.manifest_path.display()
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{CliCommand, dispatch, parse_args};
    use crate::build::{CommandRunner, CommandSpec};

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
        assert!(parse_args(["unknown"]).is_err());
        assert!(parse_args(["build", "--bogus"]).is_err());
        let help = dispatch(CliCommand::Help, &NoopRunner).unwrap();
        assert!(help.contains("frosh build"));
    }
}
