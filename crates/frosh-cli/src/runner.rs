use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
}

pub trait CommandRunner {
    fn run(&self, spec: &CommandSpec) -> io::Result<()>;

    /// As `run`, with each line that the command writes to standard output handed
    /// over. A runner that cannot read them only runs the command.
    fn run_reading(&self, spec: &CommandSpec, _on_line: &mut dyn FnMut(&str)) -> io::Result<()> {
        self.run(spec)
    }

    fn run_batch(&self, specs: &[CommandSpec]) -> io::Result<()> {
        for spec in specs {
            self.run(spec)?;
        }
        Ok(())
    }
}

/// Names what the system's own error leaves out.
// [spec:frosh:req:cli.server-binary+1]
pub(crate) fn start_error(program: &str, cwd: &Path, err: io::Error) -> io::Error {
    let is_path = Path::new(program).is_absolute();
    let problem = match err.kind() {
        io::ErrorKind::NotFound if !cwd.is_dir() => {
            format!("there is no directory {}", cwd.display())
        }
        io::ErrorKind::NotFound if !is_path => "it is not on the PATH".to_owned(),
        _ => err.to_string(),
    };
    io::Error::new(err.kind(), format!("cannot start `{program}`: {problem}"))
}

pub struct SystemRunner;

impl SystemRunner {
    fn run_to(
        spec: &CommandSpec,
        stdout: Stdio,
        read: impl FnOnce(&mut Child) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args).current_dir(&spec.cwd).envs(&spec.env);
        let child = cmd.stdout(stdout).spawn();
        let mut child = child.map_err(|err| start_error(&spec.program, &spec.cwd, err))?;
        let was_read = read(&mut child);
        let status = child.wait()?;
        was_read?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "command `{}` failed with {status}",
                spec.program
            )))
        }
    }
}

impl CommandRunner for SystemRunner {
    fn run(&self, spec: &CommandSpec) -> io::Result<()> {
        Self::run_to(spec, Stdio::inherit(), |_| Ok(()))
    }

    fn run_reading(&self, spec: &CommandSpec, on_line: &mut dyn FnMut(&str)) -> io::Result<()> {
        Self::run_to(spec, Stdio::piped(), |child| {
            let stdout = child.stdout.take().into_iter();
            for line in stdout.flat_map(|stdout| BufReader::new(stdout).split(b'\n')) {
                on_line(&String::from_utf8_lossy(&line?));
            }
            Ok(())
        })
    }

    fn run_batch(&self, specs: &[CommandSpec]) -> io::Result<()> {
        if specs.len() <= 1 {
            return specs.first().map_or(Ok(()), |spec| self.run(spec));
        }
        let workers = thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .min(specs.len());
        let next_idx = AtomicUsize::new(0);
        let first_err: Mutex<Option<io::Error>> = Mutex::new(None);
        thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    loop {
                        if first_err
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .is_some()
                        {
                            break;
                        }
                        let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                        let Some(spec) = specs.get(idx) else {
                            break;
                        };
                        if let Err(err) = self.run(spec) {
                            let mut slot = first_err.lock().unwrap_or_else(|e| e.into_inner());
                            if slot.is_none() {
                                *slot = Some(err);
                            }
                            break;
                        }
                    }
                });
            }
        });
        if let Some(err) = first_err.into_inner().unwrap_or_else(|e| e.into_inner()) {
            return Err(err);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::io;

    use super::{CommandRunner, CommandSpec, SystemRunner};

    // [spec:frosh:req:cli.server-binary+1/test]
    #[test]
    fn system_runner_reports_what_went_wrong() -> Result<(), String> {
        struct Report {
            ok_batch: bool,
            err_batch: bool,
            missing_program: io::Error,
            missing_file: io::Error,
            missing_dir: io::Error,
            /// What a command that fails has written before.
            read: Vec<String>,
            read_error: Option<String>,
        }

        fn produce() -> Report {
            let cwd = std::env::temp_dir();
            let make = |args: &[&str]| CommandSpec {
                program: "sh".to_owned(),
                args: args.iter().map(|s| (*s).to_owned()).collect(),
                cwd: cwd.clone(),
                env: BTreeMap::new(),
            };
            let ok_specs = vec![make(&["-c", "exit 0"]), make(&["-c", "exit 0"])];
            let err_specs = vec![make(&["-c", "exit 1"]), make(&["-c", "exit 0"])];
            let missing = CommandSpec {
                program: "frosh-no-such-program".to_owned(),
                ..make(&[])
            };
            let missing_file = CommandSpec {
                program: "/frosh/no/such/server".to_owned(),
                ..make(&[])
            };
            let missing_dir = CommandSpec {
                cwd: cwd.join("frosh-no-such-dir"),
                ..make(&[])
            };
            let mut read = Vec::new();
            let failing = make(&["-c", "echo one; printf 'tw\\377o\\n'; exit 1"]);
            let was_read =
                SystemRunner.run_reading(&failing, &mut |line| read.push(line.to_owned()));
            Report {
                read,
                read_error: was_read.err().map(|err| err.to_string()),
                ok_batch: SystemRunner.run_batch(&ok_specs).is_ok(),
                err_batch: SystemRunner.run_batch(&err_specs).is_err(),
                missing_program: SystemRunner.run(&missing).unwrap_err(),
                missing_file: SystemRunner.run(&missing_file).unwrap_err(),
                missing_dir: SystemRunner.run(&missing_dir).unwrap_err(),
            }
        }

        fn assert_report(
            Report {
                ok_batch,
                err_batch,
                missing_program,
                missing_file,
                missing_dir,
                read,
                read_error,
            }: Report,
        ) -> Result<(), String> {
            if !ok_batch {
                return Err("passing command batch should succeed".to_owned());
            }
            if !err_batch {
                return Err("failing command batch should return error".to_owned());
            }
            // Windows calls it an exit code.
            let is_plain = |err: &String| err.starts_with("command `sh` failed with exit ");
            if read != ["one", "tw\u{fffd}o"] || !read_error.as_ref().is_some_and(is_plain) {
                return Err(format!("read {read:?}, then {read_error:?}"));
            }
            for (err, named) in [
                (
                    missing_program,
                    "`frosh-no-such-program`: it is not on the PATH",
                ),
                (missing_file, "`/frosh/no/such/server`"),
                (missing_dir, "frosh-no-such-dir"),
            ] {
                if err.kind() != io::ErrorKind::NotFound || !err.to_string().contains(named) {
                    return Err(format!("expected {named} to be missing: {err:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }
}
