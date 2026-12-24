use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::source_files::entries_below;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompiledCss {
    pub css: String,
    pub watched_paths: Vec<PathBuf>,
}

// [spec:frosh:req:assets.scss-compile]
// [spec:frosh:req:assets.scss-errors]
pub fn compile_scss_file(
    entry: &Path,
    load_paths: &[PathBuf],
    compressed: bool,
) -> io::Result<CompiledCss> {
    let mut options = grass::Options::default();
    if compressed {
        options = options.style(grass::OutputStyle::Compressed);
    }
    let mut search_dirs: Vec<PathBuf> = Vec::new();
    if let Some(parent) = entry.parent()
        && parent.is_dir()
    {
        search_dirs.push(parent.to_path_buf());
    }
    for dir in load_paths {
        if !search_dirs.contains(dir) {
            search_dirs.push(dir.clone());
        }
    }
    for dir in &search_dirs {
        options = options.load_path(dir);
    }

    // grass names the file in every error but this one.
    fs::File::open(entry).map_err(|err| {
        let problem = format!("cannot read the stylesheet {}: {err}", entry.display());
        io::Error::new(err.kind(), problem)
    })?;
    let css = grass::from_path(entry, &options)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err.to_string()))?;

    let mut watched_paths = vec![entry.to_path_buf()];
    for dir in search_dirs {
        for entry in entries_below(&dir, |_| true) {
            let entry = entry?;
            let extension = entry.path().extension().and_then(|e| e.to_str());
            if entry.file_type().is_dir() || matches!(extension, Some("scss" | "sass" | "css")) {
                watched_paths.push(entry.into_path());
            }
        }
        watched_paths.push(dir);
    }
    watched_paths.sort();
    watched_paths.dedup();

    Ok(CompiledCss { css, watched_paths })
}

// [spec:frosh:req:assets.scss-compile]
pub fn compile_scss_to_file(
    entry: &Path,
    output_css: &Path,
    load_paths: &[PathBuf],
    compressed: bool,
) -> io::Result<CompiledCss> {
    let compiled = compile_scss_file(entry, load_paths, compressed)?;
    if let Some(parent) = output_css.parent() {
        fs::create_dir_all(parent)?;
    }
    // `frosh dev` reloads the browser for a static file that was written.
    if fs::read_to_string(output_css).is_ok_and(|previous| previous == compiled.css) {
        return Ok(compiled);
    }
    fs::write(output_css, &compiled.css)?;
    Ok(compiled)
}

pub fn discover_default_scss_entrypoints(assets_dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for candidate in ["styles.scss", "main.scss"] {
        let path = assets_dir.join(candidate);
        if path.is_file() {
            out.push(path);
        }
    }
    out
}

pub fn format_scss_rerun_directives(compiled: &CompiledCss) -> Vec<String> {
    compiled
        .watched_paths
        .iter()
        .map(|p| format!("cargo:rerun-if-changed={}", p.display()))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use super::{
        compile_scss_file, compile_scss_to_file, discover_default_scss_entrypoints,
        format_scss_rerun_directives,
    };

    // [spec:frosh:req:assets.scss-compile/test]
    #[test]
    fn compiles_scss_partials_and_emits_rerun_directives() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("frosh-scss-test-{unique}"));
        let assets = dir.join("assets");
        fs::create_dir_all(assets.join("components")).unwrap();

        fs::write(assets.join("_tokens.scss"), "$brand: #1f6feb;\n").unwrap();
        fs::write(
            assets.join("components/btn.scss"),
            "@use 'tokens';\n.btn { color: tokens.$brand; &:hover { opacity: 0.9; } }\n",
        )
        .unwrap();
        fs::write(
            assets.join("styles.scss"),
            "@use 'components/btn';\nbody { margin: 0; }\n",
        )
        .unwrap();

        let entries = discover_default_scss_entrypoints(&assets);
        assert_eq!(entries, vec![assets.join("styles.scss")]);

        let out_css = dir.join("dist/styles.css");
        let compiled =
            compile_scss_to_file(&entries[0], &out_css, std::slice::from_ref(&assets), true)
                .unwrap();

        assert!(compiled.css.contains(".btn{color:#1f6feb}"));
        assert!(compiled.css.contains(".btn:hover{opacity:.9}"));
        assert!(compiled.css.contains("body{margin:0}"));
        assert_eq!(fs::read_to_string(&out_css).unwrap(), compiled.css);

        let directives = format_scss_rerun_directives(&compiled);
        assert!(directives.iter().any(|d| d.ends_with("_tokens.scss")));
        assert!(
            directives
                .iter()
                .any(|d| d.ends_with("components/btn.scss"))
        );
        assert!(directives.iter().any(|d| d.ends_with("styles.scss")));

        let expanded = compile_scss_file(&entries[0], &[assets], false).unwrap();
        assert!(expanded.css.contains(".btn {"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unchanged_css_is_not_written_again() -> Result<(), String> {
        struct Report {
            untouched: bool,
            edited: String,
        }

        fn produce() -> Report {
            let dir = std::env::temp_dir().join(format!("frosh-scss-same-{}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            let entry = dir.join("styles.scss");
            let output = dir.join("static/styles.css");
            let compile = |source| {
                fs::write(&entry, source).unwrap();
                compile_scss_to_file(&entry, &output, &[], true).unwrap();
            };
            compile("a { color: red; }");
            let written_at = UNIX_EPOCH + Duration::from_secs(1);
            let css = fs::File::options().write(true).open(&output).unwrap();
            css.set_modified(written_at).unwrap();
            compile("a { color: red } // no difference");
            let untouched = css.metadata().unwrap().modified().unwrap() == written_at;
            compile("a { color: blue; }");
            let edited = fs::read_to_string(&output).unwrap();
            let _ = fs::remove_dir_all(&dir);
            Report { untouched, edited }
        }

        fn assert_report(Report { untouched, edited }: Report) -> Result<(), String> {
            if !untouched {
                return Err("the same CSS was written again".to_owned());
            }
            if !edited.contains("blue") {
                return Err(format!("an edit left {edited}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:assets.scss-errors/test]
    #[test]
    fn errors_name_the_stylesheet() -> Result<(), String> {
        struct Report {
            missing: String,
            broken: String,
        }

        fn produce() -> Report {
            let dir =
                std::env::temp_dir().join(format!("frosh-scss-errors-{}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("broken.scss"), "a { color: ").unwrap();
            let compile = |name| {
                let compiled = compile_scss_file(&dir.join(name), &[], false);
                compiled.map_or_else(|err| err.to_string(), |compiled| compiled.css)
            };
            let report = Report {
                missing: compile("admin.scss"),
                broken: compile("broken.scss"),
            };
            let _ = fs::remove_dir_all(&dir);
            report
        }

        fn assert_report(Report { missing, broken }: Report) -> Result<(), String> {
            if !missing.contains("cannot read the stylesheet") || !missing.contains("admin.scss") {
                return Err(format!("which file is missing? {missing}"));
            }
            if !broken.contains("broken.scss") {
                return Err(format!("which file is broken? {broken}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
