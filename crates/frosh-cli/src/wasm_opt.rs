//! Runs `wasm-opt` over what a release sends.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use crate::runner::{CommandRunner, CommandSpec};

/// Makes the `module` smaller where it is. Answers what to tell people when `wasm-opt` is not there.
pub(crate) fn optimize_wasm(
    module: &Path,
    runner: &dyn CommandRunner,
) -> io::Result<Option<String>> {
    match runner.run(&plan_wasm_opt(module)) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Some(
            "wasm-opt is not installed, so the WASM bundle is larger than it has to be, and each\n\
             page loads all islands. It comes with Binaryen, for example `brew install binaryen`"
                .to_owned(),
        )),
        outcome => outcome.map(|()| None),
    }
}

fn plan_wasm_opt(module: &Path) -> CommandSpec {
    let module = module.to_string_lossy();
    let args = [
        "-Oz",
        "--enable-bulk-memory",
        "--enable-nontrapping-float-to-int",
        "--enable-sign-ext",
        "--enable-mutable-globals",
        "--enable-multivalue",
        "--enable-reference-types",
        "--strip-debug",
        "--strip-producers",
        &module,
        "-o",
        &module,
    ];
    CommandSpec {
        program: "wasm-opt".to_owned(),
        args: args.map(str::to_owned).to_vec(),
        cwd: PathBuf::from("."),
        env: BTreeMap::new(),
    }
}
