//! Finds the workspace that a new app will be a member of.

use std::fs;
use std::io;
use std::path::{MAIN_SEPARATOR, Path, PathBuf};

use toml_edit::DocumentMut;

use crate::build::resolve_path;

/// The profiles that a debug and a release build use.
const PROFILES: [&str; 2] = ["dev", "release"];

/// Has Cargo optimize what generates the grammars for syntax highlighting.
// [spec:frosh:req:cli.init-first-build+1]
fn grammar_profile(profile: &str) -> String {
    format!(
        "[profile.{profile}.package]\n\
         tree-sitter-generate = {{ opt-level = 2 }}\n\
         smallbitvec = {{ opt-level = 2 }}\n"
    )
}

pub(crate) fn grammar_profiles() -> String {
    PROFILES.map(grammar_profile).join("\n")
}

/// A workspace whose root is above a new app. Cargo reads the profiles of the
/// root alone, and warns about those of a member in every build.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnclosingWorkspace {
    pub manifest: PathBuf,
    /// The directory of the app, as `members` would name it.
    pub member: String,
    /// The tables that make the first build faster and are not in `manifest`.
    pub missing_profiles: String,
}

/// Goes by the rules of Cargo, which only tells once the app has a manifest.
// [spec:frosh:req:cli.init-first-build+1]
pub(crate) fn enclosing_workspace(app_dir: &Path) -> io::Result<Option<EnclosingWorkspace>> {
    let app = resolve_path(&std::path::absolute(app_dir)?)?;
    Ok(app.ancestors().skip(1).find_map(|root| {
        let manifest = root.join("Cargo.toml");
        let contents: DocumentMut = fs::read_to_string(&manifest).ok()?.parse().ok()?;
        let workspace = contents.get("workspace")?;
        let names_app = |key: &str| {
            let dirs = workspace.get(key).and_then(|dirs| dirs.as_array());
            let mut dirs = dirs.into_iter().flatten().filter_map(|dir| dir.as_str());
            dirs.any(|dir| app.starts_with(root.join(dir)))
        };
        if names_app("exclude") && !names_app("members") {
            return None;
        }
        let is_missing = |profile: &&str| {
            let profile = contents.get("profile").and_then(|all| all.get(profile));
            let packages = profile.and_then(|profile| profile.get("package"));
            packages.is_none_or(|packages| packages.get("tree-sitter-generate").is_none())
        };
        let missing = PROFILES.into_iter().filter(is_missing);
        let missing: Vec<String> = missing.map(grammar_profile).collect();
        let member = app.strip_prefix(root).ok()?.to_string_lossy();
        Some(EnclosingWorkspace {
            manifest,
            member: member.replace(MAIN_SEPARATOR, "/"),
            missing_profiles: missing.join("\n"),
        })
    }))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use crate::build::cargo_metadata;
    use crate::init::{InitConfig, run_init};

    // [spec:frosh:req:cli.init-first-build+1/test]
    #[test]
    fn workspace_members_get_no_profiles_of_their_own() -> Result<(), String> {
        struct App {
            dir: &'static str,
            /// What Cargo says about its manifest.
            warnings: String,
            profiles: usize,
            member: Option<String>,
            missing: Vec<String>,
        }

        /// Workspaces and packages by their directories, then the apps in them,
        /// with whether each is a member, and what the root lacks.
        const MANIFESTS: [(&str, &str); 4] = [
            (
                "",
                "[workspace]\nresolver = \"3\"\nmembers = [\"apps/*\", \"old/kept\"]\n\
                 exclude = [\"apps/alone\", \"old\"]\n\
                 [profile.dev.package.tree-sitter-generate]\nopt-level = 3",
            ),
            ("apps/shop", "[package]\nname = \"shop\""),
            (
                "other",
                "[workspace]\nresolver = \"3\"\nmembers = [\"site\"]",
            ),
            ("done", DONE),
        ];
        const DONE: &str = "[workspace]\nresolver = \"3\"\nmembers = [\"site\"]\n\
            [profile]\ndev.package.tree-sitter-generate.opt-level = 2\n\
            release.package.tree-sitter-generate.opt-level = 2";
        const APPS: [(&str, Option<&str>, &[&str]); 6] = [
            ("apps/site", Some("apps/site"), &["release"]),
            ("old/kept", Some("old/kept"), &["release"]),
            ("old/site", None, &[]),
            ("apps/alone", None, &[]),
            ("other/site", Some("site"), &["dev", "release"]),
            ("done/../done/site", Some("site"), &[]),
        ];

        fn produce() -> Vec<App> {
            let root = std::env::temp_dir().join(format!("frosh-members-{}", std::process::id()));
            for (dir, manifest) in MANIFESTS {
                fs::create_dir_all(root.join(dir).join("src")).unwrap();
                fs::write(root.join(dir).join("src/lib.rs"), "").unwrap();
                fs::write(root.join(dir).join("Cargo.toml"), manifest).unwrap();
            }
            // Cargo reads none of them before all `members` are there.
            let apps = APPS.map(|(dir, ..)| {
                let mut config = InitConfig::for_dir(root.join(dir));
                config.frosh_path = Some("../..".into());
                (dir, run_init(&config).unwrap().workspace)
            });
            let apps = apps.map(|(dir, workspace)| {
                let manifest = fs::read_to_string(root.join(dir).join("Cargo.toml")).unwrap();
                let checked = cargo_metadata(&root.join(dir)).output().unwrap();
                let missing = workspace.iter().flat_map(|it| it.missing_profiles.lines());
                let missing = missing.filter_map(|line| line.strip_prefix("[profile."));
                App {
                    dir,
                    warnings: String::from_utf8(checked.stderr).unwrap(),
                    profiles: manifest.matches("[profile.").count(),
                    missing: missing.map(|line| line.replace(".package]", "")).collect(),
                    member: workspace.map(|it| it.member),
                }
            });
            let _ = fs::remove_dir_all(&root);
            apps.into()
        }

        fn assert_report(apps: Vec<App>) -> Result<(), String> {
            for (app, (dir, member, missing)) in apps.iter().zip(APPS) {
                if !app.warnings.is_empty() {
                    return Err(format!("Cargo warns about {dir}: {}", app.warnings));
                }
                if app.profiles != if member.is_some() { 0 } else { 3 } {
                    return Err(format!("{dir} has {} profiles", app.profiles));
                }
                if app.member.as_deref() != member || app.missing != missing {
                    let found = (&app.member, &app.missing);
                    return Err(format!("{}: the user is told {found:?}", app.dir));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }
}
