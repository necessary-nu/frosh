use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use toml_edit::DocumentMut;

/// The one that `cargo fmt` runs.
pub(crate) fn program() -> OsString {
    env::var_os("RUSTFMT").unwrap_or_else(|| "rustfmt".into())
}

/// The edition of the package that `dir` is in. rustfmt itself does not read
/// `Cargo.toml`, and lays out code by the oldest edition if it is not told.
fn edition_in(dir: &Path) -> Option<String> {
    let manifests = dir.ancestors().filter_map(|dir| {
        let text = fs::read_to_string(dir.join("Cargo.toml")).ok()?;
        text.parse::<DocumentMut>().ok()
    });
    let mut manifests = manifests.peekable();
    let own = manifests.peek()?.get("package")?.get("edition")?;
    if let Some(edition) = own.as_str() {
        return Some(edition.to_owned());
    }
    manifests.find_map(|manifest| {
        let shared = manifest.get("workspace")?.get("package")?;
        Some(shared.get("edition")?.as_str()?.to_owned())
    })
}

/// `source` in the layout that `cargo fmt` gives a file in `dir`, or `None` where
/// rustfmt does not run, as in an image with a minimal toolchain.
// [spec:frosh:req:routing.generated-format]
pub(crate) fn formatted(source: &str, dir: &Path, rustfmt: &OsStr) -> Option<String> {
    let dir = fs::canonicalize(dir).ok()?;
    let mut command = Command::new(rustfmt);
    if let Some(edition) = edition_in(&dir) {
        command.args(["--edition", &edition]);
    }
    // rustfmt looks for `rustfmt.toml` from the directory that it runs in.
    let mut child = command
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let sent = child.stdin.take()?.write_all(source.as_bytes());
    let output = child.wait_with_output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    let succeeded = sent.is_ok() && output.status.success() && !text.is_empty();
    succeeded.then_some(text)
}

/// Whether two sources differ in no more than what rustfmt changes: whitespace,
/// and commas at the end of a list.
// [spec:frosh:req:routing.generated-format]
pub(crate) fn is_same_code(a: &str, b: &str) -> bool {
    let is_code = |c: &char| !c.is_whitespace() && *c != ',';
    a.chars().filter(is_code).eq(b.chars().filter(is_code))
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::routes::{generate_routes_module, scan_routes, write_module, write_routes_module};

    struct Project(PathBuf);

    impl Project {
        fn new(files: &[(&str, &str)]) -> Self {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let root = env::temp_dir().join(format!("frosh_fmt_{}_{id}", std::process::id()));
            let project = Self(root);
            for (path, text) in files {
                project.write(path, text);
            }
            project
        }

        fn write(&self, path: &str, text: &str) {
            let file = self.0.join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }

        /// What `cargo fmt` would change.
        fn unformatted(&self, app: &str) -> String {
            let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
            let mut check = Command::new(cargo);
            check.args(["fmt", "--", "--check"]);
            let output = check.current_dir(self.0.join(app)).output().unwrap();
            let changes = String::from_utf8_lossy(&output.stdout);
            let problems = String::from_utf8_lossy(&output.stderr);
            format!("{changes}{problems}")
        }
    }

    impl Drop for Project {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const PAGE: &str = "pub async fn page() {}\n";
    const WRAPPER: &str = "pub fn app_wrapper() {}\n";

    // [spec:frosh:req:routing.generated-format/test]
    #[test]
    fn cargo_fmt_leaves_the_module_alone() -> Result<(), String> {
        struct Report {
            changes: Vec<(&'static str, String)>,
            narrow: String,
            generated: String,
        }

        fn produce() -> Report {
            let app = Project::new(&[
                (
                    "Cargo.toml",
                    "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
                ),
                ("src/lib.rs", "pub mod routes;\n"),
                ("src/routes/_app.rs", WRAPPER),
                ("src/routes/index.rs", PAGE),
                ("src/routes/cicada.rs", PAGE),
                ("src/routes/a/much/longer/path/to/a/page.rs", PAGE),
            ]);
            let member = Project::new(&[
                (
                    "Cargo.toml",
                    "[workspace]\nmembers = [\"site\"]\nresolver = \"3\"\n\n\
                     [workspace.package]\nedition = \"2024\"\n",
                ),
                ("rustfmt.toml", "max_width = 70\ntab_spaces = 2\n"),
                (
                    "site/Cargo.toml",
                    "[package]\nname = \"site\"\nversion = \"0.1.0\"\nedition.workspace = true\n",
                ),
                ("site/src/lib.rs", "pub mod routes;\n"),
                ("site/src/routes/_app.rs", WRAPPER),
                ("site/src/routes/index.rs", PAGE),
                ("site/src/routes/[slug].rs", PAGE),
            ]);
            write_routes_module(&app.0).unwrap();
            write_routes_module(&member.0.join("site")).unwrap();
            let site = member.0.join("site");
            let narrow = fs::read_to_string(site.join("src/routes/mod.rs"));
            let generated = generate_routes_module(&scan_routes(&site).unwrap(), "()");
            Report {
                changes: vec![
                    ("a package", app.unformatted("")),
                    ("a member with a rustfmt.toml", member.unformatted("site")),
                ],
                narrow: narrow.unwrap(),
                generated: generated.unwrap(),
            }
        }

        fn assert_report(
            Report {
                changes,
                narrow,
                generated,
            }: Report,
        ) -> Result<(), String> {
            if let Some((case, changes)) = changes.iter().find(|(_, text)| !text.is_empty()) {
                return Err(format!("cargo fmt would change {case}: {changes}"));
            }
            if !narrow.contains("\n  let mut router") {
                return Err(format!("rustfmt.toml was not read: {narrow}"));
            }
            if generated != narrow {
                return Err(format!(
                    "what is generated is not what is written: {generated}"
                ));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:routing.generated-format/test]
    #[test]
    fn modules_are_written_without_rustfmt() -> Result<(), String> {
        struct Report {
            first: String,
            kept: String,
            updated: String,
        }

        fn produce() -> Report {
            let app = Project::new(&[
                (
                    "Cargo.toml",
                    "[package]\nname = \"app\"\nedition = \"2024\"\n",
                ),
                ("src/routes/_app.rs", WRAPPER),
                ("src/routes/index.rs", PAGE),
            ]);
            let module = |root: &Path| fs::read_to_string(root.join("src/routes/mod.rs")).unwrap();
            let without = || write_module(&app.0, "no-such-rustfmt".as_ref()).unwrap();
            without();
            let first = module(&app.0);
            let other_layout = first.replace("(\n        ", "(").replace(",\n    );", ");");
            app.write("src/routes/mod.rs", &other_layout);
            without();
            let kept = module(&app.0);
            app.write("src/routes/about.rs", PAGE);
            without();
            Report {
                kept: if kept == other_layout {
                    String::new()
                } else {
                    kept
                },
                updated: module(&app.0),
                first,
            }
        }

        fn assert_report(
            Report {
                first,
                kept,
                updated,
            }: Report,
        ) -> Result<(), String> {
            if !first.contains("index::page") || first.contains("about::page") {
                return Err(format!("the module was not written: {first}"));
            }
            if !kept.is_empty() {
                return Err(format!("only the layout differed: {kept}"));
            }
            if !updated.contains("about::page") {
                return Err(format!("the new route is missing: {updated}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
