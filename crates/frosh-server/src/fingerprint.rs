use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{MAIN_SEPARATOR, Path};
use std::sync::Arc;

use frosh_core::html_scan::{Edits, Token, Tokens};
use walkdir::WalkDir;

use crate::assets::{EmbeddedAssets, content_hash};
use crate::base_path::BasePath;
use crate::dev::{LiveDir, PageVersion};

#[derive(Clone, Debug, Default)]
pub struct AssetManifest {
    hashes: Arc<HashMap<String, String>>,
    base_path: BasePath,
    live: Option<Arc<LiveDir>>,
}

impl AssetManifest {
    pub fn from_dir(root: &Path) -> io::Result<Self> {
        Self::of_dir(root, PageVersion::from_env())
    }

    pub(crate) fn of_dir(root: &Path, dev: Option<PageVersion>) -> io::Result<Self> {
        let hashes = Arc::new(hash_dir(root)?);
        let live = dev.map(|version| Arc::new(LiveDir::new(root, version, Arc::clone(&hashes))));
        Ok(Self {
            hashes,
            base_path: BasePath::default(),
            live,
        })
    }

    /// The manifest for one request: `frosh dev` lets files change under a
    /// running app.
    pub(crate) fn current(&self) -> Self {
        let refreshed = self.live.as_ref().and_then(|dir| dir.refresh(&self.hashes));
        match refreshed {
            Some(hashes) => Self {
                hashes: Arc::new(hashes),
                base_path: self.base_path.clone(),
                live: None,
            },
            None => self.clone(),
        }
    }

    pub fn from_embedded(embedded: &EmbeddedAssets) -> Self {
        let mut hashes = HashMap::new();
        for (rel, entry) in embedded.iter() {
            hashes.insert(
                format!("/{}", rel.trim_start_matches('/')),
                entry.hash.clone(),
            );
        }
        Self {
            hashes: Arc::new(hashes),
            base_path: BasePath::default(),
            live: None,
        }
    }

    pub fn insert(&mut self, url_path: impl Into<String>, hash: impl Into<String>) {
        let raw = url_path.into();
        let norm = if raw.starts_with('/') {
            raw
        } else {
            format!("/{raw}")
        };
        Arc::make_mut(&mut self.hashes).insert(norm, hash.into());
    }

    pub fn is_empty(&self) -> bool {
        self.hashes.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &String)> {
        self.hashes.iter()
    }

    /// The manifest of an app whose pages are at URLs that start with `base_path`.
    // [spec:frosh:req:app.base-path+1]
    pub(crate) fn served_below(mut self, base_path: BasePath) -> Self {
        self.base_path = base_path;
        self
    }

    pub(crate) fn base_path(&self) -> &BasePath {
        &self.base_path
    }

    pub(crate) fn has(&self, pathname: &str) -> bool {
        self.hash(pathname).is_some()
    }

    fn hash(&self, pathname: &str) -> Option<&str> {
        let hash = if pathname.starts_with('/') {
            self.hashes.get(pathname)
        } else {
            self.hashes.get(&format!("/{pathname}"))
        };
        hash.map(String::as_str)
    }

    /// The URL of a file, which `path` names as the static directory does. One
    /// that starts with the base path already does not get it twice.
    // [spec:frosh:req:assets.url-helpers]
    // [spec:frosh:req:app.base-path+1]
    pub fn asset(&self, path: &str) -> String {
        let Some(pathname) = lockable_pathname(path) else {
            return path.to_owned();
        };
        if let Some(hash) = self.hash(pathname) {
            let url = with_hash(path, hash);
            return match pathname.starts_with('/') {
                true => format!("{}{url}", self.base_path.as_str()),
                false => url,
            };
        }
        let below_base_path = self.base_path.strip(pathname);
        match below_base_path.and_then(|file| self.hash(file)) {
            Some(hash) => with_hash(path, hash),
            None => self.base_path.add_to(path),
        }
    }

    // [spec:frosh:req:assets.url-helpers]
    // [spec:frosh:req:assets.srcset-candidates]
    pub fn asset_srcset(&self, srcset: &str) -> String {
        map_srcset_urls(srcset, |url| self.asset(url))
    }

    /// Adds the hash to a URL written in a page. Its author chose what the browser
    /// loads, so a URL outside the base path is not one of the app's files.
    // [spec:frosh:req:assets.auto-img-lock]
    // [spec:frosh:req:app.base-path+1]
    fn lock_page_url(&self, url: &str) -> String {
        let file = lockable_pathname(url).and_then(|pathname| match pathname.starts_with('/') {
            true => self.base_path.strip(pathname),
            false => Some(pathname),
        });
        match file.and_then(|file| self.hash(file)) {
            Some(hash) => with_hash(url, hash),
            None => url.to_owned(),
        }
    }
}

/// The path of a URL. `None` if the URL is absolute or has a hash already.
fn lockable_pathname(url: &str) -> Option<&str> {
    let is_absolute = ["http://", "https://", "//", "data:"]
        .iter()
        .any(|start| url.starts_with(start));
    let before_fragment = url.split('#').next()?;
    let (pathname, query) = before_fragment
        .split_once('?')
        .unwrap_or((before_fragment, ""));
    let has_hash = query.split('&').any(|pair| pair.starts_with("__frosh="));
    (!is_absolute && !has_hash).then_some(pathname)
}

fn with_hash(url: &str, hash: &str) -> String {
    let fragment_start = url.find('#').unwrap_or(url.len());
    let (before_fragment, fragment) = url.split_at(fragment_start);
    let separator = match before_fragment.split_once('?') {
        None => "?",
        Some((_, "")) => "",
        Some(_) => "&",
    };
    format!("{before_fragment}{separator}__frosh={hash}{fragment}")
}

// [spec:frosh:req:assets.srcset-candidates]
fn map_srcset_urls(srcset: &str, map_url: impl Fn(&str) -> String) -> String {
    let mut out = String::with_capacity(srcset.len());
    let mut rest = srcset;
    while let Some(start) = rest.find(|c: char| c != ',' && !c.is_ascii_whitespace()) {
        let (separators, candidate) = rest.split_at(start);
        let url_end = candidate.find(|c: char| c.is_ascii_whitespace());
        let (url, after) = candidate.split_at(url_end.unwrap_or(candidate.len()));
        // A comma inside a URL is part of it. One at the end closes the
        // candidate, before any descriptor.
        let bare_url = url.trim_end_matches(',');
        let is_closed = bare_url.len() < url.len();
        let (descriptors, next) = after.split_at(if is_closed {
            0
        } else {
            srcset_descriptors_len(after)
        });
        out.push_str(separators);
        out.push_str(&map_url(bare_url));
        out.push_str(&url[bare_url.len()..]);
        out.push_str(descriptors);
        rest = next;
    }
    out.push_str(rest);
    out
}

pub(crate) fn hash_dir(root: &Path) -> io::Result<HashMap<String, String>> {
    let mut hashes = HashMap::new();
    if root.is_dir() {
        collect_hashes(root, root, &mut hashes)?;
    }
    Ok(hashes)
}

/// The length of what precedes the comma that ends a `srcset` candidate. The
/// HTML standard reserves commas in parentheses for descriptors to come.
fn srcset_descriptors_len(text: &str) -> usize {
    let mut in_parentheses = false;
    let end = text.find(|c| {
        match c {
            '(' => in_parentheses = true,
            ')' => in_parentheses = false,
            _ => {}
        }
        c == ',' && !in_parentheses
    });
    end.unwrap_or(text.len())
}

// [spec:frosh:req:assets.locked-files]
fn collect_hashes(root: &Path, dir: &Path, out: &mut HashMap<String, String>) -> io::Result<()> {
    let real_root = fs::canonicalize(root)?;
    let mut entries = WalkDir::new(dir).follow_links(true).into_iter();
    while let Some(entry) = entries.next() {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) => match err.io_error().map(io::Error::kind) {
                // A link in a circle, or to nothing.
                None | Some(io::ErrorKind::NotFound) => continue,
                Some(_) => return Err(err.into()),
            },
        };
        let path = entry.path();
        if entry.path_is_symlink() && !fs::canonicalize(path)?.starts_with(&real_root) {
            if entry.file_type().is_dir() {
                entries.skip_current_dir();
            }
        } else if entry.file_type().is_file() {
            let rel = path.strip_prefix(root).unwrap_or(path).to_string_lossy();
            let url = format!("/{}", rel.replace(MAIN_SEPARATOR, "/"));
            out.insert(url, content_hash(&fs::read(path)?));
        }
    }
    Ok(())
}

thread_local! {
    static ACTIVE_MANIFEST: RefCell<Option<AssetManifest>> = const { RefCell::new(None) };
}

struct AssetManifestGuard {
    prev: Option<AssetManifest>,
}

impl Drop for AssetManifestGuard {
    fn drop(&mut self) {
        let prev = self.prev.take();
        let _ = ACTIVE_MANIFEST.try_with(|cell| {
            *cell.borrow_mut() = prev;
        });
    }
}

pub fn with_asset_manifest<R>(manifest: &AssetManifest, f: impl FnOnce() -> R) -> R {
    let prev = ACTIVE_MANIFEST.with(|cell| cell.borrow_mut().replace(manifest.clone()));
    let _guard = AssetManifestGuard { prev };
    f()
}

// [spec:frosh:req:assets.url-helpers]
pub fn asset(path: &str) -> String {
    ACTIVE_MANIFEST.with(|cell| match cell.borrow().as_ref() {
        Some(manifest) => manifest.asset(path),
        None => path.to_owned(),
    })
}

// [spec:frosh:req:assets.url-helpers]
pub fn asset_srcset(srcset: &str) -> String {
    ACTIVE_MANIFEST.with(|cell| match cell.borrow().as_ref() {
        Some(manifest) => manifest.asset_srcset(srcset),
        None => srcset.to_owned(),
    })
}

/// Spells the numeric references that escaping writes by name instead, because
/// the `#` in them would be read as the start of a URL's fragment. `None` if a
/// numeric reference is left.
fn name_references(value: &str) -> Option<Cow<'_, str>> {
    if !value.contains("&#") {
        return Some(Cow::Borrowed(value));
    }
    let mut named = value.to_owned();
    for (number, name) in [
        ("&#38;", "&amp;"),
        ("&#34;", "&quot;"),
        ("&#39;", "&apos;"),
        ("&#60;", "&lt;"),
        ("&#62;", "&gt;"),
    ] {
        named = named.replace(number, name);
    }
    (!named.contains("&#")).then_some(Cow::Owned(named))
}

// [spec:frosh:req:assets.auto-img-lock]
pub fn rewrite_img_locks(html: &str, manifest: &AssetManifest) -> String {
    write_img_locks(html, manifest).unwrap_or_else(|| html.to_owned())
}

pub fn rewrite_img_locks_owned(html: String, manifest: &AssetManifest) -> String {
    if manifest.is_empty() || !(html.contains("<i") || html.contains("<I")) {
        return html;
    }
    write_img_locks(&html, manifest).unwrap_or(html)
}

// [spec:frosh:req:ssr.html-scanning]
fn write_img_locks(html: &str, manifest: &AssetManifest) -> Option<String> {
    let mut edits = Edits::new(html);
    for token in Tokens::new(html) {
        let Token::Open(tag) = token else {
            continue;
        };
        if !tag.is("img") || tag.attr("data-frosh-disable-lock").is_some() {
            continue;
        }
        for attr in tag.attrs() {
            let is_srcset = attr.name.eq_ignore_ascii_case("srcset");
            if !is_srcset && !attr.name.eq_ignore_ascii_case("src") {
                continue;
            }
            let Some(value) = name_references(attr.value) else {
                continue;
            };
            let locked = if is_srcset {
                map_srcset_urls(&value, |url| manifest.lock_page_url(url))
            } else {
                manifest.lock_page_url(&value)
            };
            if locked == value || !locked.contains("__frosh=") {
                continue;
            }
            let end = attr.value_start + attr.value.len();
            let out = edits.replace(attr.value_start..end);
            let quote = if attr.is_quoted { "" } else { "\"" };
            for part in [quote, &locked, quote] {
                out.push_str(part);
            }
        }
    }
    edits.finish()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    use dioxus::prelude::*;
    use poem::http::header;

    use crate::{App, AssetManifest, asset, asset_srcset, content_hash, static_files};

    // [spec:frosh:req:assets.srcset-candidates/test]
    #[test]
    fn srcset_urls_may_contain_commas() -> Result<(), String> {
        const LOCKED: [(&str, &str); 11] = [
            ("/a.png 1x, /b.png 2x", "/a.png# 1x, /b.png# 2x"),
            ("/a.png 1x,/b.png 2x", "/a.png# 1x,/b.png# 2x"),
            ("/a.png, /b.png 2x", "/a.png#, /b.png# 2x"),
            ("/a.png", "/a.png#"),
            (
                " ,\n/a.png\t100w ,, /b.png,",
                " ,\n/a.png#\t100w ,, /b.png#,",
            ),
            (
                "/w=1,h=2/c.png 1x, /a.png 2x",
                "/w=1,h=2/c.png# 1x, /a.png# 2x",
            ),
            (
                "https://img.example/w=1,h=2/a.png 1x, /a.png 2x",
                "https://img.example/w=1,h=2/a.png 1x, /a.png# 2x",
            ),
            (
                "data:image/png;base64,iVBOR,/a.png 1x, /a.png 2x",
                "data:image/png;base64,iVBOR,/a.png 1x, /a.png# 2x",
            ),
            ("/a.png,/b.png", "/a.png,/b.png"),
            (
                "/a.png size(1,/b.png 2), /b.png",
                "/a.png# size(1,/b.png 2), /b.png#",
            ),
            (" , ", " , "),
        ];

        struct Report {
            helper: Vec<String>,
            img: Vec<String>,
        }

        fn produce() -> Report {
            let mut manifest = AssetManifest::default();
            for path in ["/a.png", "/b.png", "/w=1,h=2/c.png"] {
                manifest.insert(path, "0");
            }
            let shorten = |locked: String| locked.replace("?__frosh=0", "#");
            let lock_img = |srcset: &str| {
                let html = format!("<img srcset=\"{srcset}\">");
                let html = shorten(crate::rewrite_img_locks(&html, &manifest));
                let srcset = html.trim_start_matches("<img srcset=\"");
                srcset.trim_end_matches("\">").to_owned()
            };
            Report {
                helper: LOCKED
                    .map(|(s, _)| shorten(manifest.asset_srcset(s)))
                    .to_vec(),
                img: LOCKED.map(|(srcset, _)| lock_img(srcset)).to_vec(),
            }
        }

        fn assert_report(Report { helper, img }: Report) -> Result<(), String> {
            for (index, (srcset, expected)) in LOCKED.iter().enumerate() {
                for locked in [&helper[index], &img[index]] {
                    if locked != expected {
                        return Err(format!("{srcset:?} became {locked:?}, not {expected:?}"));
                    }
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:assets.url-helpers/test]
    // [spec:frosh:req:assets.auto-img-lock/test]
    #[tokio::test]
    async fn asset_helpers_immutable_cache_and_img_auto_lock() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("frosh-fp-test-{unique}"));
        fs::create_dir_all(dir.join("img")).unwrap();
        let logo = b"PNG-LOGO-DATA";
        let logo2x = b"PNG-LOGO-2X";
        fs::write(dir.join("img/logo.png"), logo).unwrap();
        fs::write(dir.join("img/logo@2x.png"), logo2x).unwrap();

        let h1 = content_hash(logo);
        let h2 = content_hash(logo2x);
        let manifest = AssetManifest::from_dir(&dir).unwrap();

        #[component]
        fn PageBody() -> Element {
            let manual = asset("/img/logo.png");
            let manual_set = asset_srcset("/img/logo.png 1x, /img/logo@2x.png 2x");
            rsx! {
                div {
                    "data-manual": "{manual}",
                    "data-srcset": "{manual_set}",
                    img { src: "/img/logo.png", srcset: "/img/logo.png 1x, /img/logo@2x.png 2x" }
                    img { src: "/img/logo.png", "data-frosh-disable-lock": "true" }
                }
            }
        }

        let client = App::<()>::new()
            .asset_manifest(manifest)
            .with(static_files(&dir))
            .get("/page", |ctx| async move {
                let via_ctx = ctx.asset("/img/logo.png");
                ctx.render(rsx! {
                    section {
                        "data-ctx": "{via_ctx}",
                        PageBody {}
                    }
                })
            })
            .test_client();

        let page = client.get("/page").send().await;
        page.assert_status_is_ok();
        let html = page.0.into_body().into_string().await.unwrap();

        let locked_logo = format!("/img/logo.png?__frosh={h1}");
        let locked_set = format!("/img/logo.png?__frosh={h1} 1x, /img/logo@2x.png?__frosh={h2} 2x");
        assert!(html.contains(&format!("data-ctx=\"{locked_logo}\"")));
        assert!(html.contains(&format!("data-manual=\"{locked_logo}\"")));
        assert!(html.contains(&format!("data-srcset=\"{locked_set}\"")));
        assert!(html.contains(&format!("src=\"{locked_logo}\"")));
        assert!(html.contains(&format!("srcset=\"{locked_set}\"")));
        assert!(html.contains("src=\"/img/logo.png\" data-frosh-disable-lock"));

        let cached = client.get(locked_logo).send().await;
        cached.assert_status_is_ok();
        cached.assert_header(header::CACHE_CONTROL, "public, max-age=31536000, immutable");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn asset_manifest_guard_restores_tls_on_panic() -> Result<(), String> {
        struct Report {
            outer_restored: String,
            cleared_after_outer_panic: String,
        }

        fn produce() -> Report {
            let mut outer = AssetManifest::default();
            outer.insert("/app.js", "outer1");
            let mut inner = AssetManifest::default();
            inner.insert("/app.js", "inner2");

            let outer_restored = crate::with_asset_manifest(&outer, || {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    crate::with_asset_manifest(&inner, || panic!("inner manifest panic"));
                }));
                asset("/app.js")
            });

            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                crate::with_asset_manifest(&outer, || panic!("outer manifest panic"));
            }));
            let cleared_after_outer_panic = asset("/app.js");

            Report {
                outer_restored,
                cleared_after_outer_panic,
            }
        }

        fn assert_report(
            Report {
                outer_restored,
                cleared_after_outer_panic,
            }: Report,
        ) -> Result<(), String> {
            if outer_restored != "/app.js?__frosh=outer1" {
                return Err(format!(
                    "expected outer manifest restored, got {outer_restored}"
                ));
            }
            if cleared_after_outer_panic != "/app.js" {
                return Err(format!(
                    "expected cleared manifest after panic, got {cleared_after_outer_panic}"
                ));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:ssr.html-scanning/test]
    #[test]
    fn img_locks_only_change_image_elements() -> Result<(), String> {
        struct Report {
            images: Vec<(String, &'static str)>,
        }

        fn produce() -> Report {
            const UNCHANGED: [&str; 8] = [
                "<img src=/a.png data-frosh-disable-lock>",
                "<img src=\"/a.png?q=&#233;#f\">",
                "<img srcset=\"https://cdn.example/w_1,h_2/b.png 1x\">",
                "<script>s = '<img src=\"/a.png\">'</script>",
                "<style>/* <img src=\"/a.png\"> */</style>",
                "<!-- <img src=\"/a.png\"> -->",
                "<p title='<img src=\"/a.png\">'>",
                "<img alt=' src=\"/a.png\"'>",
            ];
            const LOCKED: [(&str, &str); 5] = [
                (
                    "<img alt=\"1 > 0\" src=\"/a.png\">",
                    "<img alt=\"1 > 0\" src=\"/a.png?__frosh=h\">",
                ),
                (
                    "<IMG SRC='/a.png' srcset='/a.png 2x'>",
                    "<IMG SRC='/a.png?__frosh=h' srcset='/a.png?__frosh=h 2x'>",
                ),
                (
                    "<img src=/a.png srcset=/a.png,>",
                    "<img src=\"/a.png?__frosh=h\" srcset=\"/a.png?__frosh=h,\">",
                ),
                (
                    "<img src=\"/a.png?w=1&#38;h=2#f\">",
                    "<img src=\"/a.png?w=1&amp;h=2&__frosh=h#f\">",
                ),
                (
                    "<img alt=\"no data-frosh-disable-lock\" src=\"/a.png\">",
                    "<img alt=\"no data-frosh-disable-lock\" src=\"/a.png?__frosh=h\">",
                ),
            ];
            let mut manifest = AssetManifest::default();
            manifest.insert("/a.png", "h");
            let images = LOCKED
                .into_iter()
                .chain(UNCHANGED.map(|html| (html, html)))
                .map(|(html, expected)| (super::rewrite_img_locks(html, &manifest), expected))
                .collect();
            Report { images }
        }

        fn assert_report(Report { images }: Report) -> Result<(), String> {
            for (found, expected) in images {
                if found != expected {
                    return Err(format!("expected {expected}\n     got {found}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:assets.locked-files/test]
    #[cfg(unix)]
    #[test]
    fn only_servable_files_are_locked() -> Result<(), String> {
        struct Report {
            locked: Vec<String>,
        }

        fn produce() -> Report {
            use std::os::unix::fs::symlink;

            let dir = std::env::temp_dir().join(format!("frosh-locks-{}", std::process::id()));
            std::fs::create_dir_all(dir.join("static/icons")).unwrap();
            std::fs::write(dir.join("static/icons/logo.svg"), "<svg/>").unwrap();
            std::fs::write(dir.join("secret.txt"), "secret").unwrap();
            for (target, link) in [
                (".", "icons/circle"),
                ("icons", "images"),
                ("../secret.txt", "secret.txt"),
                ("..", "outside"),
                ("me@host.1:2", ".#logo.svg"),
            ] {
                symlink(target, dir.join("static").join(link)).unwrap();
            }
            let manifest = AssetManifest::from_dir(&dir.join("static")).unwrap();
            let _ = std::fs::remove_dir_all(&dir);
            let mut locked: Vec<String> = manifest.iter().map(|(url, _)| url.clone()).collect();
            locked.sort();
            Report { locked }
        }

        fn assert_report(Report { locked }: Report) -> Result<(), String> {
            if locked != ["/icons/logo.svg", "/images/logo.svg"] {
                return Err(format!("expected one file under two names: {locked:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
