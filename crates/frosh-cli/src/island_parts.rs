//! Cuts the code of each island out of the client, for pages to load on use.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use frosh_build::discover_islands;
use frosh_server::content_hash;
use serde_json::Value;
use wasm_split_cli::Splitter;

use crate::build::BuildConfig;
use crate::js_bundle::tool_is_available;
use crate::metadata::Package;

const LOADER: &str = include_str!("../../../js/island_parts.js");
/// Where the module of an app with islands in parts imports them from. Nothing
/// is left of that once they are cut out, but the glue still loads the file.
const IMPORTED: &str = "snippets/frosh_islands.js";
/// Below the directory of the glue.
pub(crate) const PARTS_DIR: &str = "islands";

/// An island with less code than this, in bytes before `wasm-opt` and compression,
/// stays in the main module, which it makes larger by less than a request costs.
const SMALLEST_PART: usize = 4 * 1024;

/// The files with the code of each island that is not in the main module.
pub(crate) type IslandFiles = BTreeMap<String, Vec<PathBuf>>;

/// Whether pages of a release load only the code of their own islands. Without
/// `wasm-opt`, the parts would keep the room of the code that was cut out.
// [spec:frosh:req:islands.load-on-use]
pub(crate) fn splits_islands(config: &BuildConfig, package: &Package) -> io::Result<bool> {
    let wanted = match package.frosh_setting("split-islands") {
        None => true,
        Some(Value::Bool(wanted)) => *wanted,
        Some(other) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "`split-islands` under `[package.metadata.frosh]` is {other}, and has to be \
                     true or false"
                ),
            ));
        }
    };
    Ok(config.release
        && wanted
        && discover_islands(&config.project_dir)?.len() > 1
        && tool_is_available("wasm-opt"))
}

/// `compiled` is the module as Cargo made it, and `module` what `wasm-bindgen`
/// made of it, which keeps what no island has for itself.
// [spec:frosh:req:islands.load-on-use]
pub(crate) fn cut_out_islands(compiled: &Path, module: &Path) -> io::Result<IslandFiles> {
    let pkg_dir = module.parent().unwrap_or(module);
    let imported = pkg_dir.join(IMPORTED);
    fs::create_dir_all(imported.parent().unwrap_or(pkg_dir))?;
    fs::write(imported, "export {};\n")?;

    let (before, after) = (fs::read(compiled)?, fs::read(module)?);
    let parts = Splitter::new(&before, &after)
        .and_then(|splitter| splitter.keep_modules_below(SMALLEST_PART).emit())
        .map_err(|err| {
            io::Error::other(format!(
                "cannot cut the islands out of the client: {err:#}. To leave all of them in one\n\
                 file, set `split-islands = false` under `[package.metadata.frosh]` in Cargo.toml"
            ))
        })?;
    let dir = pkg_dir.join(PARTS_DIR);
    fs::create_dir_all(&dir)?;
    let write = |name: String, bytes: &[u8]| {
        let file = dir.join(name);
        fs::write(&file, bytes).map(|()| file)
    };
    // No island can have a name with a hyphen.
    let shared = parts.chunks.iter().enumerate();
    let shared = shared.map(|(index, chunk)| write(format!("shared-{index}.wasm"), &chunk.bytes));
    let shared = shared.collect::<io::Result<Vec<_>>>()?;
    let mut files = IslandFiles::new();
    for part in parts.modules {
        let island = part.component_name.unwrap_or_default();
        let mut own = vec![write(format!("{island}.wasm"), &part.bytes)?];
        own.extend(part.relies_on_chunks.iter().map(|&at| shared[at].clone()));
        files.insert(island, own);
    }
    fs::write(module, parts.main.bytes)?;
    Ok(files)
}

/// Gives each file its hash as part of its name, and tells `glue` where they are.
// [spec:frosh:req:islands.load-on-use]
pub(crate) fn add_loader(glue: &Path, islands: &IslandFiles) -> io::Result<()> {
    let mut named: BTreeMap<&PathBuf, String> = BTreeMap::new();
    for file in islands.values().flatten() {
        if !named.contains_key(file) {
            let stem = file.file_stem().unwrap_or_default().to_string_lossy();
            let name = format!("{stem}.{}.wasm", content_hash(&fs::read(file)?));
            fs::rename(file, file.with_file_name(&name))?;
            named.insert(file, format!("{PARTS_DIR}/{name}"));
        }
    }
    let files: BTreeMap<&String, Vec<&String>> = islands
        .iter()
        .map(|(island, files)| (island, files.iter().map(|file| &named[file]).collect()))
        .collect();
    let files = serde_json::to_string(&files).map_err(io::Error::other)?;
    let glue_text = fs::read_to_string(glue)?;
    fs::write(
        glue,
        format!(
            "{glue_text}\n{LOADER}\n\
             installIslandParts(globalThis, () => initSync(), import.meta.url, {files});\n"
        ),
    )
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::{IslandFiles, PARTS_DIR, add_loader};
    use crate::build::{BuildConfig, plan_build_commands};
    use crate::js_bundle::tool_is_available;

    // [spec:frosh:req:islands.load-on-use/test]
    #[test]
    fn only_releases_with_several_islands_are_split() -> Result<(), String> {
        struct Report {
            /// For each case, or why there is no plan.
            splits: Vec<Result<bool, String>>,
        }

        /// The number of islands, whether it is a release, and the setting.
        const CASES: [(usize, bool, &str); 6] = [
            (2, true, ""),
            (2, true, "split-islands = true"),
            (2, true, "split-islands = false"),
            (2, false, ""),
            (1, true, ""),
            (2, true, "split-islands = \"no\""),
        ];

        fn produce() -> Report {
            let splits = CASES.map(|(islands, release, setting)| {
                let dir = format!("frosh-split-{}", std::process::id());
                let dir = std::env::temp_dir().join(dir);
                fs::create_dir_all(dir.join("src/islands")).unwrap();
                let manifest = format!(
                    "[package]\nname = \"split\"\n[lib]\ncrate-type = [\"cdylib\"]\n\
                     [package.metadata.frosh]\n{setting}\n"
                );
                fs::write(dir.join("Cargo.toml"), manifest).unwrap();
                fs::write(dir.join("src/lib.rs"), "").unwrap();
                for name in ["Cart", "Tabs"].iter().take(islands) {
                    let island = format!("#[island]\npub fn {name}() -> Element {{ rsx! {{}} }}\n");
                    fs::write(dir.join(format!("src/islands/{name}.rs")), island).unwrap();
                }
                let config = BuildConfig {
                    release,
                    ..BuildConfig::for_project(&dir)
                };
                let plan = plan_build_commands(&config, None);
                let _ = fs::remove_dir_all(dir);
                plan.map(|plan| plan.splits_islands)
                    .map_err(|err| err.to_string())
            });
            Report {
                splits: splits.into(),
            }
        }

        fn assert_report(Report { splits }: Report) -> Result<(), String> {
            let is_split = tool_is_available("wasm-opt");
            let [plain, on, off, debug, single, wrong] = &splits[..] else {
                return Err(format!("one answer for each case: {splits:?}"));
            };
            if [plain, on] != [&Ok(is_split); 2] || [off, debug, single] != [&Ok(false); 3] {
                return Err(format!("the wrong builds are split: {splits:?}"));
            }
            match wrong {
                Err(err) if err.contains("`split-islands`") && err.contains("\"no\"") => Ok(()),
                _ => Err(format!("a wrong setting gave {wrong:?}")),
            }
        }

        assert_report(produce())
    }

    // [spec:frosh:req:islands.load-on-use/test]
    #[test]
    fn the_loader_finds_files_by_their_content() -> Result<(), String> {
        struct Report {
            files: Vec<String>,
            glue: String,
        }

        fn produce() -> Report {
            let dir = format!("frosh-island-parts-{}", std::process::id());
            let dir = std::env::temp_dir().join(dir);
            let parts = dir.join(PARTS_DIR);
            fs::create_dir_all(&parts).unwrap();
            let file = |name: &str| -> PathBuf {
                let file = parts.join(name);
                fs::write(&file, name).unwrap();
                file
            };
            let shared = file("shared-0.wasm");
            let islands: IslandFiles = [
                ("Cart".to_owned(), vec![file("Cart.wasm"), shared.clone()]),
                ("Tabs".to_owned(), vec![file("Tabs.wasm"), shared]),
            ]
            .into();
            let glue = dir.join("client.js");
            fs::write(&glue, "export const initSync = 1;").unwrap();
            add_loader(&glue, &islands).unwrap();
            let names = fs::read_dir(&parts).unwrap();
            let mut files: Vec<_> = names
                .map(|file| file.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            files.sort();
            let report = Report {
                files,
                glue: fs::read_to_string(glue).unwrap(),
            };
            let _ = fs::remove_dir_all(dir);
            report
        }

        fn assert_report(Report { files, glue }: Report) -> Result<(), String> {
            let [cart, tabs, shared] = &files[..] else {
                return Err(format!("expected three files: {files:?}"));
            };
            let hash = cart.trim_start_matches("Cart.").trim_end_matches(".wasm");
            if hash.len() < 8 || hash == tabs.trim_start_matches("Tabs.") {
                return Err(format!("the names do not follow the content: {files:?}"));
            }
            let named = format!(
                "{{\"Cart\":[\"islands/{cart}\",\"islands/{shared}\"],\
                 \"Tabs\":[\"islands/{tabs}\",\"islands/{shared}\"]}});"
            );
            if !glue.starts_with("export const initSync = 1;") || !glue.contains(&named) {
                return Err(format!("the glue lacks {named}: {glue}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
