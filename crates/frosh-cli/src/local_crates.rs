//! Tells which crates a build has from disk, and what each calls the others.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use frosh_build::LocalCrate;
use serde::Deserialize;

use crate::build::{cargo_metadata, read_metadata};

#[derive(Deserialize)]
struct Metadata {
    packages: Vec<Package>,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    manifest_path: PathBuf,
    targets: Vec<Target>,
    dependencies: Vec<Dependency>,
}

#[derive(Deserialize)]
struct Target {
    kind: Vec<String>,
    name: String,
    src_path: PathBuf,
}

#[derive(Deserialize)]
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

    fn dir(&self) -> Option<PathBuf> {
        fs::canonicalize(self.manifest_path.parent()?).ok()
    }
}

/// The crates that the canonical paths in `compiled` belong to, or none if all
/// of them are in the one of `project`.
// [spec:frosh:req:cli.stale-assets-warning+2]
pub(crate) fn local_crates(project: &Path, compiled: &BTreeSet<PathBuf>) -> Vec<LocalCrate> {
    let package_dir = |file: &PathBuf| {
        let mut dirs = file.ancestors().skip(1);
        let dir = dirs.find(|dir| dir.join("Cargo.toml").is_file())?;
        Some(dir.to_path_buf())
    };
    let dirs: BTreeSet<PathBuf> = compiled.iter().filter_map(package_dir).collect();
    if dirs.iter().all(|dir| dir == project) {
        return Vec::new();
    }
    let mut packages: BTreeMap<PathBuf, Package> = BTreeMap::new();
    for dir in &dirs {
        // Another crate of the same workspace may have brought it.
        if packages.contains_key(dir) {
            continue;
        }
        // What a build script wrote may be anywhere, below any manifest.
        if let Ok(metadata) = read_metadata::<Metadata>(&mut cargo_metadata(dir)) {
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
