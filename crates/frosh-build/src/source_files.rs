use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{MAIN_SEPARATOR, Path, PathBuf};

use walkdir::{DirEntry, WalkDir};

use crate::route_exports::refuse;

/// What lies below `root`, sorted, without the entries that `keep` rejects.
/// Links are followed; one that leads to a directory above it is an error.
// [spec:frosh:req:cli.source-links]
pub(crate) fn entries_below(
    root: &Path,
    keep: impl FnMut(&DirEntry) -> bool,
) -> impl Iterator<Item = io::Result<DirEntry>> {
    WalkDir::new(root)
        .min_depth(1)
        .follow_links(true)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(keep)
        .filter_map(|entry| match entry {
            // `root` need not exist, and Emacs locks files with links to nothing.
            Err(err) if err.io_error().map(io::Error::kind) == Some(io::ErrorKind::NotFound) => {
                None
            }
            entry => Some(entry.map_err(io::Error::from)),
        })
}

pub(crate) fn files_with_extension(root: &Path, extension: &str) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in entries_below(root, |_| true) {
        let entry = entry?;
        if entry.file_type().is_file() && entry.path().extension() == Some(OsStr::new(extension)) {
            files.push(entry.into_path());
        }
    }
    Ok(files)
}

/// `file` as a URL names it, relative to `root`.
pub(crate) fn url_path(root: &Path, file: &Path) -> io::Result<String> {
    let rel = file.strip_prefix(root).unwrap_or(file);
    let Some(rel) = rel.to_str() else {
        return Err(refuse(file, "has a name that is not Unicode"));
    };
    let url = rel.replace(MAIN_SEPARATOR, "/");
    if url.contains('\\') {
        return Err(refuse(
            file,
            "has a backslash in its name, which no URL can hold",
        ));
    }
    Ok(url)
}

/// The files that `static_files()` serves from `root`, by their URL paths.
// [spec:frosh:req:assets.published-files]
pub fn published_files(root: &Path) -> io::Result<Vec<(String, PathBuf)>> {
    let mut published = Vec::new();
    for entry in entries_below(root, |_| true) {
        let entry = entry?;
        if entry.path_is_symlink() {
            let target = fs::canonicalize(entry.path())?;
            if !target.starts_with(fs::canonicalize(root)?) {
                let problem = format!(
                    "is a link to {}, and a static file is only served from inside its directory: \
                     put a copy there",
                    target.display()
                );
                return Err(refuse(entry.path(), &problem));
            }
        }
        if entry.file_type().is_file() {
            published.push((url_path(root, entry.path())?, entry.into_path()));
        }
    }
    Ok(published)
}
