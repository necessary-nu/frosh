//! Tells which static files an app's build script writes.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

use proc_macro2::{Delimiter, TokenStream, TokenTree};
use syn::LitStr;
use syn::parse::Parser;
use syn::punctuated::Punctuated;

use crate::module_uses::collect_paths;

/// The files besides generated code that `script`, the build script of `project`,
/// can write. `None` unless its text shows that it only calls frosh-build, since
/// it could write any then.
// [spec:frosh:req:cli.smart-dev-watcher+12]
pub fn files_written_by(project: &Path, script: &Path) -> Option<BTreeSet<PathBuf>> {
    let text = fs::read_to_string(script).ok()?;
    let tokens: TokenStream = text.parse().ok()?;
    let mut paths = Vec::new();
    collect_paths(tokens.clone(), &[], &mut paths);
    if !paths.iter().all(|path| is_harmless(path)) {
        return None;
    }
    let mut seen = Seen::default();
    seen.collect(tokens)?;
    let default_entry = project.join("assets/styles.scss");
    if seen.stylesheets.is_empty() && !seen.turns_scss_off && default_entry.is_file() {
        seen.stylesheets.push("static/styles.css".to_owned());
    }
    let written = seen.stylesheets.iter().map(|file| {
        let parts = Path::new(file).components();
        let file: PathBuf = parts.filter(|part| *part != Component::CurDir).collect();
        let mut parts = file.components();
        let is_below = parts.all(|part| matches!(part, Component::Normal(_)));
        is_below.then(|| project.join(&file))
    });
    written.collect()
}

/// Whether what is at `path` cannot write a file, or only as frosh-build does.
fn is_harmless(path: &[String]) -> bool {
    let path: Vec<&str> = path.iter().map(String::as_str).collect();
    match path.as_slice() {
        ["frosh_build", "build"] | ["frosh_build", "Builder", ..] | ["Builder", "new"] => true,
        ["std", "process", "exit"] => true,
        ["std" | "core" | "alloc", module, ..] => {
            ["borrow", "error", "fmt", "string", "vec"].contains(module)
                || path.as_slice() == ["std", "env", "var"]
        }
        ["String" | "Vec" | "Option" | "Result" | "Box", ..] => true,
        _ => false,
    }
}

#[derive(Default)]
struct Seen {
    /// The second argument of each call of `scss`.
    stylesheets: Vec<String>,
    turns_scss_off: bool,
}

impl Seen {
    /// Answers `None` for what does not show here what it does.
    fn collect(&mut self, tokens: TokenStream) -> Option<()> {
        let mut tokens = tokens.into_iter();
        while let Some(token) = tokens.next() {
            match token {
                TokenTree::Group(group) => self.collect(group.stream())?,
                TokenTree::Ident(name) if name == "no_scss" => self.turns_scss_off = true,
                TokenTree::Ident(name) if name == "scss" => {
                    let Some(TokenTree::Group(arguments)) = tokens.next() else {
                        return None;
                    };
                    let is_call = arguments.delimiter() == Delimiter::Parenthesis;
                    let texts = Punctuated::<LitStr, syn::Token![,]>::parse_terminated;
                    let texts = texts.parse2(arguments.stream()).ok()?;
                    let output = texts.iter().nth(1).filter(|_| is_call)?;
                    self.stylesheets.push(output.value());
                }
                TokenTree::Ident(name) => {
                    let elsewhere = ["extern", "include", "manifest_dir", "mod", "unsafe"];
                    if elsewhere.iter().any(|word| name == word) {
                        return None;
                    }
                }
                _ => {}
            }
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::files_written_by;

    // [spec:frosh:req:cli.smart-dev-watcher+12/test]
    #[test]
    fn scripts_show_what_they_can_write() -> Result<(), String> {
        const NOTHING: Option<&[&str]> = Some(&[]);
        const SCRIPTS: [(&str, Option<&[&str]>); 18] = [
            (
                "fn main() { frosh_build::build(); }",
                Some(&["static/styles.css"]),
            ),
            (
                "fn main() -> Result<(), Box<dyn std::error::Error>> {
                    println!(\"cargo::rerun-if-changed=x\");
                    frosh_build::Builder::new().require_frosh_cli(false).run()?; Ok(())
                }",
                Some(&["static/styles.css"]),
            ),
            (
                "use frosh_build::Builder;
                 fn main() {
                    let builder = Builder::new().scss(\"assets/a.scss\", \"./static/a.css\");
                    let built = builder.scss(\"assets/b.scss\", \"static/b.css\",).run();
                    if built.is_err() { std::process::exit(1); }
                 }",
                Some(&["static/a.css", "static/b.css"]),
            ),
            (
                "fn main() { frosh_build::Builder::new().no_scss().run().unwrap(); }",
                NOTHING,
            ),
            // Any of these could write another file.
            (
                "fn main() { std::fs::write(\"static/x\", \"\"); frosh_build::build(); }",
                None,
            ),
            (
                "use std::{env, fs}; fn main() { frosh_build::build(); }",
                None,
            ),
            (
                "use std::*; fn main() { fs::write(\"static/x\", \"\"); }",
                None,
            ),
            (
                "use std::process::Command; fn main() { frosh_build::build(); }",
                None,
            ),
            (
                "fn main() { std::process::Command::new(\"tailwind\").status(); }",
                None,
            ),
            ("mod css; fn main() { frosh_build::build(); }", None),
            (
                "include!(\"css.rs\"); fn main() { frosh_build::build(); }",
                None,
            ),
            (
                "extern crate css; fn main() { frosh_build::build(); }",
                None,
            ),
            ("fn main() { tailwind::run(); frosh_build::build(); }", None),
            (
                "use tailwind::*; fn main() { run(); frosh_build::build(); }",
                None,
            ),
            (
                "fn main() { let to = format!(\"static/{}.css\", 1);
                    frosh_build::Builder::new().scss(\"assets/a.scss\", to).run().unwrap(); }",
                None,
            ),
            (
                "fn main() { frosh_build::Builder::new().manifest_dir(\"web\").run().unwrap(); }",
                None,
            ),
            (
                "fn main() { frosh_build::Builder::new().scss(\"a\", \"../static/a.css\"); }",
                None,
            ),
            ("fn main() { frosh_build::build(", None),
        ];

        struct Report {
            found: Vec<Option<Vec<String>>>,
        }

        fn produce() -> Report {
            let root = std::env::temp_dir().join(format!("frosh-script-{}", std::process::id()));
            fs::create_dir_all(root.join("assets")).unwrap();
            fs::write(root.join("assets/styles.scss"), "").unwrap();
            let found = SCRIPTS.map(|(text, _)| {
                let script = root.join("build.rs");
                fs::write(&script, text).unwrap();
                let files = files_written_by(&root, &script)?;
                let files = files.iter().map(|file| file.strip_prefix(&root).unwrap());
                Some(files.map(|file| file.display().to_string()).collect())
            });
            fs::remove_dir_all(&root).unwrap();
            Report {
                found: found.to_vec(),
            }
        }

        fn assert_report(Report { found }: Report) -> Result<(), String> {
            for ((script, expected), found) in SCRIPTS.iter().zip(found) {
                let expected =
                    expected.map(|files| files.iter().map(ToString::to_string).collect());
                if found != expected {
                    return Err(format!("{found:?}, not {expected:?}, for {script}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }
}
