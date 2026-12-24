//! What Cargo says about a project, whose manifests and configuration only it can
//! read with all their rules.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use toml_edit::DocumentMut;

use crate::runner::start_error;

pub(crate) fn cargo_metadata(project_dir: &Path) -> Command {
    let mut command = Command::new("cargo");
    command
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .current_dir(project_dir);
    command
}

pub(crate) fn read_metadata<T: DeserializeOwned>(metadata: &mut Command) -> io::Result<T> {
    let output = metadata.output().map_err(|err| {
        let program = metadata.get_program().to_string_lossy();
        let cwd = metadata.get_current_dir().unwrap_or(Path::new("."));
        start_error(&program, cwd, err)
    })?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "`cargo metadata` failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    serde_json::from_slice(&output.stdout).map_err(io::Error::other)
}

/// What a project's own manifest does not settle. `.cargo/config.toml` files
/// and the environment have a say in where its builds go.
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Workspace {
    #[serde(rename = "workspace_root")]
    pub(crate) root: PathBuf,
    #[serde(rename = "target_directory")]
    pub(crate) target_dir: PathBuf,
    pub(crate) packages: Vec<Package>,
}

impl Workspace {
    pub(crate) fn package_in(&self, dir: &Path) -> Option<&Package> {
        let dir = fs::canonicalize(dir).ok()?;
        let mut packages = self.packages.iter();
        packages.find(|package| package.dir().as_ref() == Some(&dir))
    }

    /// Cargo looks for a manifest above `dir` too, and that of a workspace may be no
    /// package.
    // [spec:frosh:req:cli.server-binary+1]
    pub(crate) fn app_in(&self, dir: &Path) -> io::Result<&Package> {
        self.package_in(dir).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "there is no package in {}, so there is no app to build. Name the directory \
                     of the app with --project-dir",
                    dir.display()
                ),
            )
        })
    }

    /// Cargo ignores the profiles of every other manifest.
    pub(crate) fn has_wasm_release_profile(&self) -> bool {
        let manifest = fs::read_to_string(self.root.join("Cargo.toml")).unwrap_or_default();
        let manifest: DocumentMut = manifest.parse().unwrap_or_default();
        let profile = manifest.get("profile");
        profile.is_some_and(|profiles| profiles.get("wasm-release").is_some())
    }
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Package {
    /// The name that Cargo's messages have for it.
    pub(crate) id: String,
    pub(crate) name: String,
    manifest_path: PathBuf,
    targets: Vec<Target>,
    pub(crate) dependencies: Vec<Dependency>,
    default_run: Option<String>,
    metadata: Option<Value>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Target {
    kind: Vec<String>,
    crate_types: Vec<String>,
    pub(crate) name: String,
    pub(crate) src_path: PathBuf,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Dependency {
    pub(crate) name: String,
    pub(crate) rename: Option<String>,
    /// `None` for one that every build needs.
    pub(crate) kind: Option<String>,
    pub(crate) path: Option<PathBuf>,
}

impl Package {
    pub(crate) fn library(&self) -> Option<&Target> {
        let is_other = |kind: &String| {
            ["bin", "example", "test", "bench", "custom-build"].contains(&kind.as_str())
        };
        let mut targets = self.targets.iter();
        targets.find(|target| !target.kind.iter().any(is_other))
    }

    /// The name of the library that Cargo makes the WASM file of.
    // [spec:frosh:req:cli.lib-name]
    // [spec:frosh:req:cli.library-type]
    pub(crate) fn client_library(&self) -> io::Result<&str> {
        let what = match self.library() {
            Some(library) if library.crate_types.iter().any(|it| it == "cdylib") => {
                return Ok(&library.name);
            }
            Some(_) => "Cargo makes no WASM file of the app's library. Write",
            None => {
                "the app has no library, which is what runs in the browser. Add src/lib.rs, and write"
            }
        };
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{}: {what} `crate-type = [\"cdylib\", \"rlib\"]` under `[lib]`",
                self.manifest_path.display()
            ),
        ))
    }

    /// The binary that is the app's server. An app can do without one, when
    /// another crate has its server.
    // [spec:frosh:req:cli.server-binary+1]
    pub(crate) fn server_binary(&self) -> io::Result<Option<&str>> {
        if let Some(name) = &self.default_run {
            return Ok(Some(name));
        }
        let is_binary = |target: &&Target| target.kind.iter().any(|kind| kind == "bin");
        let binaries = self.targets.iter().filter(is_binary);
        let binaries: Vec<&str> = binaries.map(|target| target.name.as_str()).collect();
        match binaries[..] {
            [] => Ok(None),
            [name] => Ok(Some(name)),
            _ if binaries.contains(&self.name.as_str()) => Ok(Some(&self.name)),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{} has several binaries: {}. Set `default-run` under `[package]` to the name \
                     of the one that is the server",
                    self.manifest_path.display(),
                    binaries.join(", ")
                ),
            )),
        }
    }

    pub(crate) fn build_script(&self) -> Option<&Path> {
        let is_script = |target: &&Target| target.kind.iter().any(|kind| kind == "custom-build");
        Some(&self.targets.iter().find(is_script)?.src_path)
    }

    /// What the manifest has for `name` under `[package.metadata.frosh]`.
    pub(crate) fn frosh_setting(&self, name: &str) -> Option<&Value> {
        self.metadata.as_ref()?.get("frosh")?.get(name)
    }

    pub(crate) fn dir(&self) -> Option<PathBuf> {
        fs::canonicalize(self.manifest_path.parent()?).ok()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::build::{BuildConfig, plan_build_commands};

    /// An app with these files, and with `rest` in its manifest after the name.
    fn app(rest: &str, files: &[&str]) -> PathBuf {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("frosh_app_{}_{id}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for file in files {
            let file = root.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "").unwrap();
        }
        let manifest = format!("[package]\nname = \"my-app\"\nedition = \"2024\"\n{rest}");
        fs::write(root.join("Cargo.toml"), manifest).unwrap();
        root
    }

    // [spec:frosh:req:cli.library-type/test]
    #[test]
    fn libraries_without_a_module_are_refused() -> Result<(), String> {
        struct Report {
            /// The module, or why there would be none.
            planned: Vec<io::Result<PathBuf>>,
        }

        const APPS: [(&str, &[&str]); 4] = [
            (
                "[lib]\ncrate-type = [\"cdylib\", \"rlib\"]",
                &["src/lib.rs"],
            ),
            ("", &["src/lib.rs", "src/main.rs"]),
            ("[lib]\ncrate-type = [\"rlib\"]", &["src/lib.rs"]),
            ("", &["src/main.rs"]),
        ];

        fn produce() -> Report {
            let planned = APPS.map(|(rest, files)| {
                let root = app(rest, files);
                let plan = plan_build_commands(&BuildConfig::for_project(&root), None);
                let _ = fs::remove_dir_all(&root);
                plan.map(|plan| plan.wasm)
            });
            Report {
                planned: planned.into(),
            }
        }

        fn assert_report(Report { planned }: Report) -> Result<(), String> {
            let missing = ["", "no WASM file", "no WASM file", "Add src/lib.rs"];
            for ((app, plan), missing) in APPS.iter().zip(planned).zip(missing) {
                let is_right = match &plan {
                    Ok(wasm) => missing.is_empty() && wasm.ends_with("debug/my_app.wasm"),
                    Err(err) => [missing, "Cargo.toml", "crate-type = [\"cdylib\", \"rlib\"]"]
                        .iter()
                        .all(|part| !part.is_empty() && err.to_string().contains(part)),
                };
                if !is_right {
                    return Err(format!("{app:?} gave {plan:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }
}
