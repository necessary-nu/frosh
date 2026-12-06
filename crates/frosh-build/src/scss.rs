use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompiledCss {
    pub css: String,
    pub watched_paths: Vec<PathBuf>,
}

fn collect_scss_paths(dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    out.push(dir.to_path_buf());
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .map(|e| e.path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            collect_scss_paths(&path, out)?;
        } else if matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("scss" | "sass" | "css")
        ) {
            out.push(path);
        }
    }
    Ok(())
}

// [spec:frosh:req:assets.scss-compile]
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

    let css = grass::from_path(entry, &options)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err.to_string()))?;

    let mut watched_paths = vec![entry.to_path_buf()];
    for dir in &search_dirs {
        collect_scss_paths(dir, &mut watched_paths)?;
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
    use std::time::{SystemTime, UNIX_EPOCH};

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
}
