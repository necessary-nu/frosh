//! The examples that are not Rust or TOML.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use frosh_cli::cli::parse_args;

use crate::markdown::{Block, Page};

pub fn problems(pages: &[Page]) -> Vec<String> {
    let mut problems = Vec::new();
    for page in pages {
        for block in &page.blocks {
            let result = match block.language.as_str() {
                "rust" | "toml" | "text" => Ok(()),
                "bash" => check_commands(&block.text),
                "json" => serde_json::from_str::<serde_json::Value>(&block.text)
                    .map(|_| ())
                    .map_err(|err| err.to_string()),
                "css" => copy(page, block, "scss").and_then(|file| check_css(&file)),
                "js" | "jsx" | "ts" | "tsx" => check_script(page, block),
                other => Err(format!("no test knows the language {other:?}")),
            };
            if let Err(problem) = result {
                problems.push(format!("{}:{}: {problem}", page.path, block.fence));
            }
        }
    }
    problems
}

/// Every `frosh` command has to be one that the CLI takes.
fn check_commands(text: &str) -> Result<(), String> {
    for line in text.lines() {
        let line = line.trim_start_matches("# ");
        let command = line.split(" #").next().unwrap_or(line);
        if let Some(args) = command.strip_prefix("frosh ") {
            parse_args(args.split_whitespace()).map_err(|err| format!("`{line}`: {err}"))?;
        }
    }
    Ok(())
}

/// Writes an example to a file of its own, since tests run side by side.
fn copy(page: &Page, block: &Block, extension: &str) -> Result<PathBuf, String> {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("doc-scripts");
    fs::create_dir_all(&dir).map_err(|err| err.to_string())?;
    let name = page.path.replace(['/', '.'], "-");
    let file = dir.join(format!("{name}-{}.{extension}", block.fence));
    fs::write(&file, &block.text).map_err(|err| err.to_string())?;
    Ok(file)
}

fn check_css(file: &Path) -> Result<(), String> {
    let compiled = frosh_build::compile_scss_file(file, &[], false);
    compiled.map(|_| ()).map_err(|err| err.to_string())
}

/// Parses a script with whichever of the tools that Frosh works with is here.
fn check_script(page: &Page, block: &Block) -> Result<(), String> {
    let extension = &block.language;
    let name = block.text.lines().next().unwrap_or_default();
    if !(name.starts_with("// js") && name.ends_with(&format!(".{extension}"))) {
        return Err(format!(
            "a script starts with the name of its file, as in `// js_islands/Chart.{extension}`"
        ));
    }
    let file = copy(page, block, extension)?;
    let source = || fs::File::open(&file).map(Stdio::from);
    // Formatting parses, and needs neither the network nor the packages.
    let deno = Command::new("deno")
        .args(["fmt", "--ext", extension, "-"])
        .env("NO_COLOR", "1")
        .stdin(source().map_err(|err| err.to_string())?)
        .output();
    let bun = || {
        let mut command = Command::new("bun");
        command.args(["build", "--no-bundle"]).arg(&file).output()
    };
    let output = match deno.or_else(|_| bun()) {
        Ok(output) => output,
        // Node.js does not read JSX.
        Err(_) if extension.ends_with('x') => return Ok(()),
        Err(_) => Command::new("node")
            .arg("--check")
            .arg(&file)
            .output()
            .map_err(|err| format!("node: {err}"))?,
    };
    if output.status.success() {
        return Ok(());
    }
    Err(String::from_utf8_lossy(&output.stderr).into_owned())
}
