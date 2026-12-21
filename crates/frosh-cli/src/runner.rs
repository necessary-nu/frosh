use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::process::Command;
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

    fn run_batch(&self, specs: &[CommandSpec]) -> io::Result<()> {
        for spec in specs {
            self.run(spec)?;
        }
        Ok(())
    }
}

pub struct SystemRunner;

impl CommandRunner for SystemRunner {
    fn run(&self, spec: &CommandSpec) -> io::Result<()> {
        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args).current_dir(&spec.cwd).envs(&spec.env);
        let status = cmd.status()?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "command `{}` exited with status {status}",
                spec.program
            )))
        }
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
                            .expect("batch error lock poisoned")
                            .is_some()
                        {
                            break;
                        }
                        let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                        let Some(spec) = specs.get(idx) else {
                            break;
                        };
                        if let Err(err) = self.run(spec) {
                            let mut slot = first_err.lock().expect("batch error lock poisoned");
                            if slot.is_none() {
                                *slot = Some(err);
                            }
                            break;
                        }
                    }
                });
            }
        });
        if let Some(err) = first_err.into_inner().expect("batch error lock poisoned") {
            return Err(err);
        }
        Ok(())
    }
}
