//! Tells which crates a build has from disk, and what each calls the others.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use frosh_build::LocalCrate;
use serde::Deserialize;
use serde_json::Value;

use crate::build::{Workspace, cargo_metadata, read_metadata};

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Package {
    /// The name that Cargo's messages have for it.
    pub(crate) id: String,
    name: String,
    manifest_path: PathBuf,
    targets: Vec<Target>,
    dependencies: Vec<Dependency>,
    metadata: Option<Value>,
}

#[derive(Clone, Debug, Deserialize)]
struct Target {
    kind: Vec<String>,
    name: String,
    src_path: PathBuf,
}

#[derive(Clone, Debug, Deserialize)]
struct Dependency {
    name: String,
    rename: Option<String>,
    /// `None` for one that every build needs.
    kind: Option<String>,
    path: Option<PathBuf>,
}

impl Package {
    fn library(&self) -> Option<&Target> {
        let is_other = |kind: &String| {
            ["bin", "example", "test", "bench", "custom-build"].contains(&kind.as_str())
        };
        let mut targets = self.targets.iter();
        targets.find(|target| !target.kind.iter().any(is_other))
    }

    /// The name in the names of the library's files, where it has no hyphen.
    pub(crate) fn library_name(&self) -> Option<&str> {
        Some(&self.library()?.name)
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

/// The crates that the canonical paths in `compiled` belong to. `own` is the one
/// in `project`.
// [spec:frosh:req:cli.stale-assets-warning+3]
pub(crate) fn local_crates(
    project: &Path,
    own: Option<&Package>,
    compiled: &BTreeSet<PathBuf>,
) -> Vec<LocalCrate> {
    let package_dir = |file: &PathBuf| {
        let mut dirs = file.ancestors().skip(1);
        let dir = dirs.find(|dir| dir.join("Cargo.toml").is_file())?;
        Some(dir.to_path_buf())
    };
    let dirs: BTreeSet<PathBuf> = compiled.iter().filter_map(package_dir).collect();
    if dirs.iter().all(|dir| dir == project) {
        let root = own.and_then(|own| fs::canonicalize(&own.library()?.src_path).ok());
        let own = root.map(|root| LocalCrate {
            dir: project.to_path_buf(),
            root,
            dependencies: BTreeMap::new(),
        });
        return own.into_iter().collect();
    }
    let mut packages: BTreeMap<PathBuf, Package> = BTreeMap::new();
    for dir in &dirs {
        // Another crate of the same workspace may have brought it.
        if packages.contains_key(dir) {
            continue;
        }
        // What a build script wrote may be anywhere, below any manifest.
        if let Ok(metadata) = read_metadata::<Workspace>(&mut cargo_metadata(dir)) {
            let found = metadata.packages.into_iter();
            packages.extend(found.filter_map(|package| Some((package.dir()?, package))));
        }
    }
    packages.retain(|dir, _| dirs.contains(dir));

    // A `[patch]` leads to a crate on disk too, and only its name says so.
    let find = |dependency: &Dependency| {
        let path = dependency.path.as_ref();
        let by_path = path.and_then(|path| packages.get(&fs::canonicalize(path).ok()?));
        let is_named = |package: &&Package| package.name == dependency.name;
        by_path.or_else(|| packages.values().find(is_named))
    };
    let crates = packages.iter().filter_map(|(dir, package)| {
        let needed = package.dependencies.iter().filter(|it| it.kind.is_none());
        let dependencies = needed.filter_map(|dependency| {
            let library = find(dependency)?.library()?;
            let name = dependency.rename.as_ref().unwrap_or(&library.name);
            let root = fs::canonicalize(&library.src_path).ok()?;
            Some((name.replace('-', "_"), root))
        });
        Some(LocalCrate {
            dir: dir.clone(),
            root: fs::canonicalize(&package.library()?.src_path).ok()?,
            dependencies: dependencies.collect(),
        })
    });
    crates.collect()
}
