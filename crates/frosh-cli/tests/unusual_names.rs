//! Builds projects whose files have names that are hard to write in code.
#![cfg(unix)]

use std::fs;
use std::io;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use frosh_cli::{BuildConfig, CommandRunner, CommandSpec, run_build};

struct NoCompiler;

impl CommandRunner for NoCompiler {
    fn run(&self, spec: &CommandSpec) -> io::Result<()> {
        if let Some(out_dir) = spec
            .args
            .iter()
            .skip_while(|arg| *arg != "--out-dir")
            .nth(1)
        {
            fs::create_dir_all(out_dir)?;
            fs::write(
                Path::new(out_dir).join("client_bg.wasm"),
                b"\0asm\x01\0\0\0",
            )?;
        }
        Ok(())
    }
}

struct Project(PathBuf);

impl Project {
    fn new() -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("frosh \"names\" {}_{seq}", std::process::id()));
        let project = Self(root);
        project.write(
            "Cargo.toml",
            "[package]\nname = \"app\"\nedition = \"2024\"\n\n[workspace]\n\n\
             [lib]\ncrate-type = [\"cdylib\", \"rlib\"]\n",
        );
        project.write("src/lib.rs", "");
        project
    }

    fn write(&self, name: &str, text: &str) {
        let file = self.0.join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }

    fn build(&self, embed: bool) -> Result<Vec<String>, String> {
        let mut config = BuildConfig::for_project(&self.0);
        config.embed = embed;
        let output = run_build(&config, &NoCompiler).map_err(|err| err.to_string())?;
        Ok(output.manifest.entries.into_keys().collect())
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// [spec:frosh:req:cli.single-binary-output+1/test]
#[test]
fn embedded_assets_compile_under_any_name() -> Result<(), String> {
    const NAMES: [&str; 3] = ["a \"b\" {}.txt", "icon\r", "tab\tline\n.txt"];

    struct Report {
        embedded: Result<String, String>,
    }

    fn produce() -> Report {
        let project = Project::new();
        for name in NAMES {
            project.write(&format!("static/{name}"), name);
        }
        project.write(
            "src/lib.rs",
            "extern crate self as frosh;\n\
             #[derive(Default)]\n\
             pub struct EmbeddedAssets(Vec<(&'static str, &'static [u8])>);\n\
             impl EmbeddedAssets {\n\
                 pub fn insert(mut self, name: &'static str, bytes: &'static [u8]) -> Self {\n\
                     self.0.push((name, bytes));\n\
                     self\n\
                 }\n\
             }\n\
             include!(\"../dist/embedded_assets.rs\");\n\
             #[test]\n\
             fn names_and_contents() {\n\
                 for (name, bytes) in embedded_assets().0 {\n\
                     if !name.starts_with(\"/_frosh/\") {\n\
                         assert_eq!(name.trim_start_matches('/').as_bytes(), bytes);\n\
                         println!(\"embedded {name:?}\");\n\
                     }\n\
                 }\n\
             }\n",
        );
        let embedded = project.build(true).and_then(|_| {
            let output = Command::new(env!("CARGO"))
                .args(["test", "--offline", "--quiet", "--", "--nocapture"])
                // With its own Cargo home it does not wait for other builds.
                .env("CARGO_HOME", project.0.join("home"))
                .env("CARGO_TARGET_DIR", project.0.join("target"))
                .current_dir(&project.0)
                .output()
                .map_err(|err| err.to_string())?;
            let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
            let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
            if output.status.success() {
                Ok(stdout)
            } else {
                Err(stderr)
            }
        });
        Report { embedded }
    }

    fn assert_report(Report { embedded }: Report) -> Result<(), String> {
        let embedded = embedded?;
        for name in NAMES {
            let line = format!("embedded {:?}", format!("/{name}"));
            if !embedded.contains(&line) {
                return Err(format!("expected {line} in {embedded}"));
            }
        }
        Ok(())
    }

    assert_report(produce())
}

// [spec:frosh:req:assets.published-files/test]
#[test]
fn only_servable_static_files_are_published() -> Result<(), String> {
    struct Report {
        published: Result<Vec<String>, String>,
        refusals: Vec<(&'static str, Result<Vec<String>, String>)>,
    }

    fn produce() -> Report {
        let project = Project::new();
        project.write("static/fonts/a.woff2", "font");
        symlink("fonts", project.0.join("static/type")).unwrap();
        // Emacs locks a file with a link to nothing.
        symlink("me@host.1:2", project.0.join("static/.#a.txt")).unwrap();
        let published = project.build(false);

        let refused = |link: &'static str, target: &str| {
            let project = Project::new();
            project.write("static/fonts/a.woff2", "font");
            project.write("secrets/key.pem", "secret");
            symlink(target, project.0.join(link)).unwrap();
            (link, project.build(false))
        };
        let mut refusals = vec![
            refused("static/key.pem", "../secrets/key.pem"),
            refused("static/keys", "../secrets"),
            refused("static/fonts/again", "."),
            refused("static/fonts/up", "../.."),
        ];
        let backslash = Project::new();
        backslash.write("static/a\\b.txt", "text");
        refusals.push(("static/a\\b.txt", backslash.build(false)));
        Report {
            published,
            refusals,
        }
    }

    fn assert_report(
        Report {
            published,
            refusals,
        }: Report,
    ) -> Result<(), String> {
        let published = published?;
        let fonts = published.iter().filter(|url| !url.starts_with("/_frosh/"));
        if !fonts.eq(["/fonts/a.woff2", "/type/a.woff2"]) {
            return Err(format!("expected the font under both names: {published:?}"));
        }
        for (name, outcome) in refusals {
            match outcome {
                Ok(urls) => return Err(format!("{name} was published: {urls:?}")),
                Err(refusal) if !refusal.contains(name) => {
                    return Err(format!("expected {name} to be named: {refusal}"));
                }
                Err(_) => {}
            }
        }
        Ok(())
    }

    assert_report(produce())
}
