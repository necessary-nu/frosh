//! The code blocks, links and headings of the documentation.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

pub fn repository() -> &'static Path {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    crate_dir.ancestors().nth(2).unwrap_or(crate_dir)
}

pub struct Page {
    /// Relative to the repository, with forward slashes.
    pub path: String,
    pub blocks: Vec<Block>,
    /// Every line outside a code block, with its number.
    prose: Vec<(usize, String)>,
}

impl Page {
    pub fn says(&self, text: &str) -> bool {
        self.prose.iter().any(|(_, line)| line.contains(text))
    }
}

pub struct Block {
    /// The line of the opening fence.
    pub fence: usize,
    pub language: String,
    /// What follows the language in the info string, which no reader sees.
    pub marks: Vec<String>,
    pub text: String,
}

/// The README and everything in `docs/`.
pub fn pages() -> Result<Vec<Page>, String> {
    let mut files = vec![PathBuf::from("README.md")];
    let mut dirs = vec![PathBuf::from("docs")];
    while let Some(dir) = dirs.pop() {
        let entries = fs::read_dir(repository().join(&dir)).map_err(|err| err.to_string())?;
        for entry in entries {
            let name = entry.map_err(|err| err.to_string())?.file_name();
            let path = dir.join(name);
            if repository().join(&path).is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|ext| ext == "md") {
                files.push(path);
            }
        }
    }
    files.sort();
    files
        .iter()
        .map(|file| {
            let path = file.to_string_lossy().replace('\\', "/");
            let text =
                fs::read_to_string(repository().join(file)).map_err(|err| err.to_string())?;
            parse(path, &text)
        })
        .collect()
}

pub fn parse(path: String, text: &str) -> Result<Page, String> {
    let mut page = Page {
        path,
        blocks: Vec::new(),
        prose: Vec::new(),
    };
    let mut open: Option<Block> = None;
    for (index, line) in text.lines().enumerate() {
        let fence = line.trim_start().strip_prefix("```");
        match (&mut open, fence) {
            (Some(_), Some("")) => page.blocks.extend(open.take()),
            (Some(block), _) => {
                block.text.push_str(line);
                block.text.push('\n');
            }
            (None, Some(info)) => {
                let mut words = info.split([',', ' ']).map(ToOwned::to_owned);
                open = Some(Block {
                    fence: index + 1,
                    language: words.next().unwrap_or_default(),
                    marks: words.collect(),
                    text: String::new(),
                });
            }
            (None, None) => page.prose.push((index + 1, line.to_owned())),
        }
    }
    match open {
        Some(block) => Err(format!(
            "{}:{}: this code block has no end",
            page.path, block.fence
        )),
        None => Ok(page),
    }
}

/// Links between the pages that lead to a missing file or heading.
pub fn broken_links(pages: &[Page]) -> Vec<String> {
    let anchors: BTreeMap<&str, BTreeSet<String>> = pages
        .iter()
        .map(|page| (page.path.as_str(), anchors(page)))
        .collect();
    let mut broken = Vec::new();
    for page in pages {
        for (line, text) in &page.prose {
            for target in link_targets(text) {
                if target.contains("://") {
                    continue;
                }
                let (file, anchor) = target.split_once('#').unwrap_or((target, ""));
                let file = resolve(&page.path, file);
                let found = match anchors.get(file.as_str()) {
                    Some(headings) => anchor.is_empty() || headings.contains(anchor),
                    None => anchor.is_empty() && repository().join(&file).exists(),
                };
                if !found {
                    broken.push(format!("{}:{line}: `{target}` leads nowhere", page.path));
                }
            }
        }
    }
    broken
}

fn link_targets(line: &str) -> impl Iterator<Item = &str> {
    line.split("](")
        .skip(1)
        .filter_map(|rest| rest.split_once(')'))
        .map(|(target, _)| target)
}

fn resolve(from: &str, link: &str) -> String {
    if link.is_empty() {
        return from.to_owned();
    }
    let mut parts: Vec<&str> = from.split('/').collect();
    parts.pop();
    for part in link.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            name => parts.push(name),
        }
    }
    parts.join("/")
}

/// The names GitHub gives to a page's headings.
fn anchors(page: &Page) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for (_, line) in &page.prose {
        let text = line.trim_start_matches('#');
        if text.len() == line.len() || !text.starts_with(' ') {
            continue;
        }
        let mut name = String::new();
        for ch in text.trim().chars() {
            match ch {
                ' ' => name.push('-'),
                '-' | '_' => name.push(ch),
                _ if ch.is_alphanumeric() => name.extend(ch.to_lowercase()),
                _ => {}
            }
        }
        let first = name.clone();
        let mut copies = 0;
        while !names.insert(name.clone()) {
            copies += 1;
            name = format!("{first}-{copies}");
        }
    }
    names
}
