//! What Cargo says about a project, whose manifests and configuration only it can
//! read with all their rules.

use std::collections::{BTreeMap, BTreeSet};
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
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub(crate) struct Workspace {
    #[serde(rename = "workspace_root")]
    pub(crate) root: PathBuf,
    #[serde(rename = "target_directory")]
    pub(crate) target_dir: PathBuf,
    /// Where Cargo keeps what only it needs. Older versions have no name for it, and
    /// use the target directory.
    #[serde(rename = "build_directory")]
    pub(crate) build_dir: Option<PathBuf>,
    pub(crate) packages: Vec<Package>,
    /// The ids of what Cargo builds in the root when no package is named.
    #[serde(rename = "workspace_default_members")]
    default_members: Vec<String>,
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

    /// Whether `cargo build` in the directory of `app` builds other packages only.
    // [spec:frosh:req:cli.app-package]
    pub(crate) fn leaves_out(&self, app: &Package) -> bool {
        app.dir() == fs::canonicalize(&self.root).ok() && !self.default_members.contains(&app.id)
    }

    /// Cargo ignores the profiles of every other manifest.
    pub(crate) fn has_wasm_release_profile(&self) -> bool {
        let manifest = fs::read_to_string(self.root.join("Cargo.toml")).unwrap_or_default();
        let manifest: DocumentMut = manifest.parse().unwrap_or_default();
        let profile = manifest.get("profile");
        profile.is_some_and(|profiles| profiles.get("wasm-release").is_some())
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub(crate) struct Package {
    /// The name that Cargo's messages have for it.
    pub(crate) id: String,
    pub(crate) name: String,
    manifest_path: PathBuf,
    targets: Vec<Target>,
    pub(crate) dependencies: Vec<Dependency>,
    default_run: Option<String>,
    /// What each turns on.
    features: BTreeMap<String, Vec<String>>,
    metadata: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub(crate) struct Target {
    kind: Vec<String>,
    crate_types: Vec<String>,
    #[serde(default, rename = "required-features")]
    required_features: Vec<String>,
    pub(crate) name: String,
    pub(crate) src_path: PathBuf,
}

impl Target {
    pub(crate) fn is_binary(&self) -> bool {
        self.kind.iter().any(|kind| kind == "bin")
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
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
    // [spec:frosh:req:cli.server-features]
    pub(crate) fn server_binary(&self) -> io::Result<Option<&str>> {
        let binaries = self.targets.iter().filter(|target| target.is_binary());
        let binaries: Vec<&Target> = binaries.collect();
        let named = |name: &str| binaries.iter().copied().find(|target| target.name == name);
        let server = match (&self.default_run, &binaries[..]) {
            (Some(name), _) => named(name),
            (None, []) => return Ok(None),
            (None, [only]) => Some(*only),
            (None, _) => named(&self.name),
        };
        let refuse = |why: String| {
            let manifest = self.manifest_path.display();
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{manifest} {why}"),
            ))
        };
        let Some(server) = server else {
            let names: Vec<&str> = binaries.iter().map(|target| target.name.as_str()).collect();
            return refuse(format!(
                "has several binaries: {}. Set `default-run` under `[package]` to the name of the \
                 one that is the server",
                names.join(", ")
            ));
        };
        let on = self.default_features();
        let mut required = server.required_features.iter();
        // One of a dependency, as in `serde/std`, is Cargo's to judge.
        match required.find(|feature| !on.contains(feature.as_str()) && !feature.contains('/')) {
            None => Ok(Some(&server.name)),
            Some(feature) => refuse(format!(
                "has `required-features` for the server `{}`, and `{feature}` is not on, so Cargo \
                 does not build it. Add `{feature}` to `default` under `[features]`",
                server.name
            )),
        }
    }

    /// Those that are on in a build that asks for none.
    fn default_features(&self) -> BTreeSet<&str> {
        let mut on = BTreeSet::new();
        let mut pending = vec!["default"];
        while let Some(feature) = pending.pop() {
            if on.insert(feature) {
                let turns_on = self.features.get(feature).into_iter().flatten();
                // Turning on a feature of an optional dependency turns that on, too.
                pending.extend(turns_on.map(|name| name.split('/').next().unwrap_or(name)));
            }
        }
        on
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

    use crate::build::{BuildConfig, CommandSpec, plan_build_commands};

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

    // [spec:frosh:req:cli.server-features/test]
    #[test]
    fn servers_need_features_that_are_on() -> Result<(), String> {
        struct Report {
            /// The server's binary, or why Cargo makes none, by the app's features.
            planned: Vec<(&'static str, io::Result<Option<PathBuf>>)>,
        }

        const FEATURES: [&str; 5] = [
            "",
            "default = [\"base\"]\nbase = []",
            "default = [\"serve\"]",
            "default = [\"base\"]\nbase = [\"all\"]\nall = [\"serve\", \"base\"]",
            "default = [\"extra?/x\"]",
        ];

        fn produce() -> Report {
            let planned = FEATURES.map(|features| {
                let rest = format!(
                    "[lib]\ncrate-type = [\"cdylib\"]\n\
                     [[bin]]\nname = \"web\"\npath = \"src/web.rs\"\n\
                     required-features = [\"serve\", \"extra/x\"]\n\
                     [dependencies]\nextra = {{ path = \"extra\", optional = true }}\n\
                     [features]\nserve = []\n{features}\n"
                );
                let root = app(&rest, &["src/lib.rs", "src/web.rs"]);
                let plan = plan_build_commands(&BuildConfig::for_project(&root), None);
                let _ = fs::remove_dir_all(&root);
                (features, plan.map(|plan| plan.server_binary))
            });
            Report {
                planned: planned.into(),
            }
        }

        fn assert_report(Report { planned }: Report) -> Result<(), String> {
            let are_on = [false, false, true, true, false];
            for ((features, server), is_on) in planned.into_iter().zip(are_on) {
                let is_right = match &server {
                    Ok(server) => is_on && server.is_some(),
                    Err(err) => {
                        let err = err.to_string();
                        !is_on && err.contains("`web`") && err.contains("Add `serve` to `default`")
                    }
                };
                if !is_right {
                    return Err(format!("with {features:?}, the server is {server:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.app-package/test]
    #[test]
    fn apps_are_built_among_other_packages() -> Result<(), String> {
        struct Report {
            /// Whether the client and the server are asked for by name, by what the
            /// workspace builds without a name.
            named: Vec<(&'static str, [bool; 2])>,
        }

        const WORKSPACES: [&str; 4] = [
            "",
            "[workspace]\nmembers = [\"tool\"]",
            "[workspace]\nmembers = [\"tool\"]\ndefault-members = [\".\", \"tool\"]",
            "[workspace]\nmembers = [\"tool\"]\ndefault-members = [\"tool\"]",
        ];

        fn produce() -> Report {
            let named = WORKSPACES.map(|workspace| {
                let rest = format!("[lib]\ncrate-type = [\"cdylib\"]\n{workspace}\n");
                let root = app(&rest, &["src/lib.rs", "src/main.rs", "tool/src/main.rs"]);
                fs::write(root.join("tool/Cargo.toml"), "[package]\nname = \"tool\"\n").unwrap();
                let plan = plan_build_commands(&BuildConfig::for_project(&root), None).unwrap();
                let id = &plan.workspace.package_in(&root).unwrap().id;
                let is_named = |command: &CommandSpec| {
                    let mut options = command.args.windows(2);
                    options.any(|option| option[0] == "--package" && option[1] == *id)
                };
                let commands = [&plan.compile_wasm, &plan.compile_server];
                let named = commands.map(is_named);
                let _ = fs::remove_dir_all(&root);
                (workspace, named)
            });
            Report {
                named: named.into(),
            }
        }

        fn assert_report(Report { named }: Report) -> Result<(), String> {
            for (workspace, [is_client_named, is_server_named]) in named {
                if !is_client_named {
                    return Err(format!("{workspace:?} compiles others for the browser"));
                }
                // The other default members are built with the server, as Cargo does.
                if is_server_named
                    != workspace.ends_with("[\"tool\"]\ndefault-members = [\"tool\"]")
                {
                    return Err(format!(
                        "in {workspace:?}, the server is named: {is_server_named}"
                    ));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }
}
