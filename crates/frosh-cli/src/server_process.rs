//! Holds the server that `frosh dev` runs.

use std::io;
use std::process::{Child, Command};

use crate::build::CommandSpec;
#[cfg(windows)]
use crate::job::Job;
use crate::runner::start_error;

pub trait ServerProcess {
    fn start(&mut self, spec: &CommandSpec) -> io::Result<()>;
    fn stop(&mut self) -> io::Result<()>;
}

#[derive(Default)]
pub struct ChildServerProcess {
    child: Option<Child>,
    #[cfg(windows)]
    job: Option<Job>,
}

impl ServerProcess for ChildServerProcess {
    fn start(&mut self, spec: &CommandSpec) -> io::Result<()> {
        let child = Command::new(&spec.program)
            .args(&spec.args)
            .current_dir(&spec.cwd)
            .envs(&spec.env)
            .spawn()
            .map_err(|err| start_error(&spec.program, &spec.cwd, err))?;
        #[cfg(windows)]
        match Job::holding(&child) {
            Ok(job) => self.job = Some(job),
            Err(err) => eprintln!("warning: the server may outlive frosh dev: {err}"),
        }
        self.child = Some(child);
        Ok(())
    }

    fn stop(&mut self) -> io::Result<()> {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        // Ends what the server has started, too.
        #[cfg(windows)]
        drop(self.job.take());
        Ok(())
    }
}

impl Drop for ChildServerProcess {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}
