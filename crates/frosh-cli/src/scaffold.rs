use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub(crate) const GITIGNORE_PATH: &str = ".gitignore";

/// Writes a known set of files into a directory that may already be someone's
/// project, touching nothing outside that set.
pub(crate) struct ScaffoldWriter {
    root: PathBuf,
    planned: Vec<&'static str>,
    occupied: BTreeSet<&'static str>,
    written: Vec<&'static str>,
}

enum Occupant {
    Nothing,
    File,
    Link,
    /// Something `--force` cannot replace without losing or following it.
    Obstacle(String),
}

impl ScaffoldWriter {
    pub(crate) fn plan(root: &Path, planned: Vec<&'static str>, force: bool) -> io::Result<Self> {
        if fs::metadata(root).is_ok_and(|meta| !meta.is_dir()) {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                format!("{} is not a directory", root.display()),
            ));
        }
        let mut occupied = BTreeSet::new();
        let mut obstacles = BTreeSet::new();
        for &rel in &planned {
            match occupant(root, rel)? {
                Occupant::File if rel == GITIGNORE_PATH => {}
                Occupant::Nothing => {}
                Occupant::File | Occupant::Link => {
                    occupied.insert(rel);
                }
                Occupant::Obstacle(description) => {
                    obstacles.insert(description);
                }
            }
        }
        if !obstacles.is_empty() || (!force && !occupied.is_empty()) {
            return Err(refusal(root, &occupied, &obstacles));
        }
        Ok(Self {
            root: root.to_path_buf(),
            planned,
            occupied,
            written: Vec::new(),
        })
    }

    pub(crate) fn write(&mut self, rel: &'static str, contents: &[u8]) -> io::Result<()> {
        let dest = self.root.join(rel);
        let parent = dest.parent().unwrap_or(&self.root);
        fs::create_dir_all(parent).map_err(|err| at_path(parent, err))?;
        if self.occupied.contains(rel) {
            replace_file(&dest, contents)
        } else {
            create_file(&dest, contents)
        }
        .map_err(|err| at_path(&dest, err))?;
        self.written.push(rel);
        Ok(())
    }

    /// Adds the lines of `wanted` that an existing `.gitignore` lacks, and
    /// returns them. Dropping a line the user wrote could publish a secret.
    pub(crate) fn merge_gitignore(&mut self, wanted: &str) -> io::Result<Vec<String>> {
        let dest = self.root.join(GITIGNORE_PATH);
        if fs::symlink_metadata(&dest).is_err() {
            self.write(GITIGNORE_PATH, wanted.as_bytes())?;
            return Ok(Vec::new());
        }
        // Asks what the path leads to: opening a named pipe would block.
        let existing = if fs::metadata(&dest).is_ok_and(|meta| meta.is_file()) {
            fs::read(&dest).map_err(|err| at_path(&dest, err))?
        } else {
            Vec::new()
        };
        let (addition, added) = missing_lines(&existing, wanted);
        if self.occupied.contains(GITIGNORE_PATH) {
            self.write(GITIGNORE_PATH, &[existing, addition].concat())?;
        } else if !added.is_empty() {
            OpenOptions::new()
                .append(true)
                .open(&dest)
                .and_then(|mut file| file.write_all(&addition))
                .map_err(|err| at_path(&dest, err))?;
        }
        Ok(added)
    }

    pub(crate) fn created_files(&self) -> Vec<PathBuf> {
        self.written_files(false)
    }

    pub(crate) fn replaced_files(&self) -> Vec<PathBuf> {
        self.written_files(true)
    }

    fn written_files(&self, replaced: bool) -> Vec<PathBuf> {
        self.written
            .iter()
            .filter(|rel| self.occupied.contains(**rel) == replaced)
            .map(|rel| self.root.join(rel))
            .collect()
    }

    pub(crate) fn interrupted(&self, err: io::Error) -> io::Error {
        let mut message = format!("{err}\nThe project is incomplete.");
        let unwritten: Vec<&str> = self
            .planned
            .iter()
            .filter(|rel| !self.written.contains(rel))
            .copied()
            .collect();
        push_list(&mut message, "Written:", &self.written);
        push_list(&mut message, "Not written:", &unwritten);
        io::Error::new(err.kind(), message)
    }
}

fn occupant(root: &Path, rel: &str) -> io::Result<Occupant> {
    let mut path = root.to_path_buf();
    let mut parts = Path::new(rel).components().peekable();
    while let Some(part) = parts.next() {
        path.push(part);
        let kind = match fs::symlink_metadata(&path) {
            Ok(meta) => meta.file_type(),
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Occupant::Nothing),
            Err(err) => return Err(at_path(&path, err)),
        };
        let shown = path.strip_prefix(root).unwrap_or(&path).display();
        if parts.peek().is_some() {
            if !kind.is_dir() {
                return Ok(Occupant::Obstacle(format!(
                    "{shown} (a directory is needed here)"
                )));
            }
        } else if kind.is_dir() {
            return Ok(Occupant::Obstacle(format!(
                "{shown} (a file is needed here)"
            )));
        } else if kind.is_symlink() {
            return Ok(Occupant::Link);
        } else {
            return Ok(Occupant::File);
        }
    }
    Ok(Occupant::Nothing)
}

fn refusal(
    root: &Path,
    occupied: &BTreeSet<&'static str>,
    obstacles: &BTreeSet<String>,
) -> io::Error {
    let mut message = format!(
        "refusing to overwrite what is already in {}, so nothing was written",
        root.display()
    );
    let files: Vec<&str> = occupied.iter().copied().collect();
    let in_the_way: Vec<&str> = obstacles.iter().map(String::as_str).collect();
    push_list(&mut message, "Pass --force to replace:", &files);
    push_list(
        &mut message,
        "Move these first, because --force only replaces files:",
        &in_the_way,
    );
    io::Error::new(io::ErrorKind::AlreadyExists, message)
}

fn push_list(message: &mut String, heading: &str, items: &[&str]) {
    if items.is_empty() {
        return;
    }
    message.push('\n');
    message.push_str(heading);
    for item in items {
        message.push_str("\n  ");
        message.push_str(item);
    }
}

fn at_path(path: &Path, err: io::Error) -> io::Error {
    io::Error::new(err.kind(), format!("{}: {err}", path.display()))
}

fn create_file(dest: &Path, contents: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(dest)?;
    file.write_all(contents).inspect_err(|_| {
        let _ = fs::remove_file(dest);
    })
}

/// The rename swaps the directory entry, so a link is replaced rather than
/// followed, and the old file survives a write that fails.
fn replace_file(dest: &Path, contents: &[u8]) -> io::Result<()> {
    let mut name = OsString::from(".");
    name.push(dest.file_name().unwrap_or_default());
    name.push(format!(".{}.new", std::process::id()));
    let staged = dest.with_file_name(name);
    create_file(&staged, contents)?;
    fs::rename(&staged, dest).inspect_err(|_| {
        let _ = fs::remove_file(&staged);
    })
}

fn missing_lines(existing: &[u8], wanted: &str) -> (Vec<u8>, Vec<String>) {
    let text = String::from_utf8_lossy(existing);
    let present: BTreeSet<&str> = text.lines().map(str::trim_end).collect();
    let added: Vec<String> = wanted
        .lines()
        .filter(|line| !present.contains(line))
        .map(ToOwned::to_owned)
        .collect();
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut addition = String::new();
    if !added.is_empty() && !text.is_empty() && !text.ends_with('\n') {
        addition.push_str(newline);
    }
    for line in &added {
        addition.push_str(line);
        addition.push_str(newline);
    }
    (addition.into_bytes(), added)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::ScaffoldWriter;

    #[test]
    fn a_file_created_after_the_check_survives() -> Result<(), String> {
        struct Report {
            error: Option<String>,
            contents: String,
        }

        fn produce() -> Report {
            let dir = std::env::temp_dir().join(format!("frosh_late_file_{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            let mut writer =
                ScaffoldWriter::plan(&dir, vec!["build.rs", "Cargo.toml"], true).unwrap();
            writer.write("build.rs", b"fn main() {}\n").unwrap();
            fs::write(dir.join("Cargo.toml"), "# mine\n").unwrap();
            let error = writer
                .write("Cargo.toml", b"[package]\n")
                .err()
                .map(|err| writer.interrupted(err).to_string());
            let contents = fs::read_to_string(dir.join("Cargo.toml")).unwrap();
            let _ = fs::remove_dir_all(&dir);
            Report { error, contents }
        }

        fn assert_report(Report { error, contents }: Report) -> Result<(), String> {
            if contents != "# mine\n" {
                return Err(format!("the late file was overwritten with {contents:?}"));
            }
            let error = error.ok_or("writing over the late file succeeded")?;
            if !error.contains("Written:\n  build.rs\nNot written:\n  Cargo.toml") {
                return Err(format!("the error does not say what was written: {error}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
