//! Chooses the toolchain that compiles the client of a release.

use std::io;
use std::path::PathBuf;
use std::process::Command;

use serde_json::Value;

use crate::local_crates::Package;

/// Only a nightly can compile the standard library, and each may break it. This
/// one was tried with frosh.
const NIGHTLY: &str = "nightly-2026-11-30";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ClientToolchain {
    /// The nightly of the app's manifest, or else that of frosh. When it is not
    /// installed, or the manifest wants none, the project's own toolchain.
    #[default]
    Auto,
    Nightly(String),
    Project,
}

/// The nightly to use, if any, and what to tell people when one is not there.
pub(crate) struct ChosenToolchain {
    pub(crate) nightly: Option<String>,
    pub(crate) note: Option<String>,
}

// [spec:frosh:req:cli.std-for-size]
pub(crate) fn choose_client_toolchain(
    preferred: &ClientToolchain,
    package: Option<&Package>,
) -> io::Result<ChosenToolchain> {
    let chosen = |nightly| ChosenToolchain {
        nightly,
        note: None,
    };
    let nightly = match preferred {
        ClientToolchain::Auto => named_nightly(package)?,
        ClientToolchain::Nightly(name) => return Ok(chosen(Some(name.clone()))),
        ClientToolchain::Project => None,
    };
    let Some(nightly) = nightly else {
        return Ok(chosen(None));
    };
    Ok(match missing_step("rustup", &nightly) {
        None => chosen(Some(nightly)),
        Some(step) => ChosenToolchain {
            nightly: None,
            note: Some(format!(
                "the WASM bundle is larger than it has to be. Compiling the standard library for\n\
                 size takes {nightly} with its `rust-src`, which is not installed. To get it,\n{step}"
            )),
        },
    })
}

// [spec:frosh:req:cli.std-for-size]
fn named_nightly(package: Option<&Package>) -> io::Result<Option<String>> {
    match package.and_then(|package| package.frosh_setting("client-nightly")) {
        None => Ok(Some(NIGHTLY.to_owned())),
        Some(Value::Bool(false)) => Ok(None),
        Some(Value::String(name)) if !name.is_empty() => Ok(Some(name.clone())),
        Some(other) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "`client-nightly` under `[package.metadata.frosh]` is {other}, which is neither \
                 the name of a toolchain, such as \"{NIGHTLY}\", nor false"
            ),
        )),
    }
}

/// What to do before `nightly` can compile the standard library. Most commands
/// of rustup install a toolchain that is missing. `run` does not.
fn missing_step(rustup: &str, nightly: &str) -> Option<String> {
    let mut command = Command::new(rustup);
    command.args(["run", nightly, "rustc", "--print", "sysroot"]);
    let install =
        format!("rustup toolchain install {nightly} --profile minimal --component rust-src");
    let Ok(output) = command.output() else {
        return Some(format!(
            "install rustup from https://rustup.rs and run\n`{install}`"
        ));
    };
    if !output.status.success() {
        return Some(format!("run `{install}`"));
    }
    let sysroot = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    let has_std = sysroot
        .join("lib/rustlib/src/rust/library/Cargo.lock")
        .is_file();
    let add_std = format!("run `rustup component add rust-src --toolchain {nightly}`");
    (!has_std).then_some(add_std)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io;

    use super::{NIGHTLY, missing_step, named_nightly};
    use crate::build::{Workspace, cargo_metadata, read_metadata};

    // [spec:frosh:req:cli.std-for-size/test]
    #[test]
    fn apps_choose_their_nightly() -> Result<(), String> {
        struct Report {
            /// By the line that the manifest has under `[package.metadata.frosh]`.
            chosen: Vec<(&'static str, io::Result<Option<String>>)>,
        }

        const LINES: [&str; 6] = [
            "",
            "state = \"State\"",
            "client-nightly = \"nightly-2026-10-01\"",
            "client-nightly = false",
            "client-nightly = true",
            "client-nightly = \"\"",
        ];

        fn produce() -> Report {
            let dir = std::env::temp_dir().join(format!("frosh-nightly-{}", std::process::id()));
            fs::create_dir_all(dir.join("src")).unwrap();
            fs::write(dir.join("src/lib.rs"), "").unwrap();
            let chosen = LINES.map(|line| {
                let manifest =
                    format!("[package]\nname = \"app\"\n[package.metadata.frosh]\n{line}");
                fs::write(dir.join("Cargo.toml"), manifest).unwrap();
                let workspace: Workspace = read_metadata(&mut cargo_metadata(&dir)).unwrap();
                (line, named_nightly(workspace.package_in(&dir)))
            });
            let _ = fs::remove_dir_all(&dir);
            Report {
                chosen: chosen.into(),
            }
        }

        fn assert_report(Report { chosen }: Report) -> Result<(), String> {
            let expected = [
                Some(Some(NIGHTLY)),
                Some(Some(NIGHTLY)),
                Some(Some("nightly-2026-10-01")),
                Some(None),
                None,
                None,
            ];
            for ((line, chosen), expected) in chosen.into_iter().zip(expected) {
                match (chosen, expected) {
                    (Ok(chosen), Some(expected)) if chosen.as_deref() == expected => {}
                    (Err(err), None) if err.to_string().contains("client-nightly") => {}
                    (chosen, _) => return Err(format!("`{line}` chose {chosen:?}")),
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.std-for-size/test]
    #[cfg(unix)]
    #[test]
    fn what_is_not_installed_is_only_named() -> Result<(), String> {
        use std::os::unix::fs::PermissionsExt;

        struct Report {
            /// What to do with one of these: no rustup, no nightly, one without
            /// its `rust-src`, and all there is to have.
            steps: [Option<String>; 4],
            commands: Vec<String>,
        }

        fn produce() -> Report {
            let dir = std::env::temp_dir().join(format!("frosh rustup {}", std::process::id()));
            let std = dir.join("complete/lib/rustlib/src/rust/library");
            fs::create_dir_all(&std).unwrap();
            fs::write(std.join("Cargo.lock"), "").unwrap();
            let step = |answer: &str| {
                let rustup = dir.join("rustup");
                let log = dir.join("log");
                let script = format!("#!/bin/sh\necho \"$@\" >> '{}'\n{answer}\n", log.display());
                fs::write(&rustup, script).unwrap();
                fs::set_permissions(&rustup, fs::Permissions::from_mode(0o755)).unwrap();
                missing_step(&rustup.to_string_lossy(), "nightly-x")
            };
            let steps = [
                missing_step(&dir.join("missing").to_string_lossy(), "nightly-x"),
                step("exit 1"),
                step(&format!("echo '{}'", dir.join("bare").display())),
                step(&format!("echo '{}'", dir.join("complete").display())),
            ];
            let commands = fs::read_to_string(dir.join("log")).unwrap();
            let _ = fs::remove_dir_all(&dir);
            Report {
                steps,
                commands: commands.lines().map(str::to_owned).collect(),
            }
        }

        fn assert_report(Report { steps, commands }: Report) -> Result<(), String> {
            let install = "`rustup toolchain install nightly-x --profile minimal \
                           --component rust-src`";
            let expected = [
                Some(format!(
                    "install rustup from https://rustup.rs and run\n{install}"
                )),
                Some(format!("run {install}")),
                Some("run `rustup component add rust-src --toolchain nightly-x`".to_owned()),
                None,
            ];
            if steps != expected {
                return Err(format!("people are told {steps:?}"));
            }
            // Anything else could install the toolchain.
            if commands != ["run nightly-x rustc --print sysroot"; 3] {
                return Err(format!("rustup was asked for {commands:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.std-for-size/test]
    #[test]
    fn the_guide_installs_the_same_nightly() -> Result<(), String> {
        const PAGES: [(&str, &str); 2] = [
            (
                "getting-started/index.md",
                include_str!("../../../docs/getting-started/index.md"),
            ),
            (
                "advanced/cli-and-deployment.md",
                include_str!("../../../docs/advanced/cli-and-deployment.md"),
            ),
        ];

        struct Report {
            installed: Vec<(&'static str, Vec<&'static str>)>,
            step: Option<String>,
        }

        fn produce() -> Report {
            let commands = |text: &'static str| {
                let commands = text.split("rustup toolchain install ").skip(1);
                commands.filter_map(|rest| rest.split(['`', '\n']).next())
            };
            let installed = PAGES.map(|(page, text)| (page, commands(text).collect()));
            Report {
                installed: installed.into(),
                step: missing_step("frosh-no-such-program", NIGHTLY),
            }
        }

        fn assert_report(Report { installed, step }: Report) -> Result<(), String> {
            let step = step.ok_or("a program that is not there has a nightly")?;
            for (page, commands) in installed {
                if commands.is_empty() || !commands.iter().all(|command| step.contains(command)) {
                    return Err(format!(
                        "{page} installs {commands:?}, and the CLI says {step}"
                    ));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }
}
