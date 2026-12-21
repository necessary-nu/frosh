use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::Arc;

use crate::assets::{EmbeddedAssets, content_hash};

#[derive(Clone, Debug, Default)]
pub struct AssetManifest {
    hashes: Arc<HashMap<String, String>>,
}

impl AssetManifest {
    pub fn from_dir(root: &Path) -> io::Result<Self> {
        let mut hashes = HashMap::new();
        if root.is_dir() {
            collect_hashes(root, root, &mut hashes)?;
        }
        Ok(Self {
            hashes: Arc::new(hashes),
        })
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

    // [spec:frosh:req:assets.url-helpers]
    pub fn asset(&self, path: &str) -> String {
        if path.starts_with("http://")
            || path.starts_with("https://")
            || path.starts_with("//")
            || path.starts_with("data:")
        {
            return path.to_owned();
        }
        let (before_frag, frag) = match path.split_once('#') {
            Some((a, b)) => (a, Some(b)),
            None => (path, None),
        };
        let (pathname, query) = match before_frag.split_once('?') {
            Some((a, b)) => (a, Some(b)),
            None => (before_frag, None),
        };
        if query.is_some_and(|q| q.split('&').any(|kv| kv.starts_with("__frosh="))) {
            return path.to_owned();
        }
        let key: Cow<'_, str> = if pathname.starts_with('/') {
            Cow::Borrowed(pathname)
        } else {
            Cow::Owned(format!("/{pathname}"))
        };
        let Some(hash) = self.hashes.get(key.as_ref()) else {
            return path.to_owned();
        };

        let mut out = pathname.to_owned();
        match query {
            Some(q) if !q.is_empty() => {
                out.push('?');
                out.push_str(q);
                out.push_str("&__frosh=");
                out.push_str(hash);
            }
            _ => {
                out.push_str("?__frosh=");
                out.push_str(hash);
            }
        }
        if let Some(f) = frag {
            out.push('#');
            out.push_str(f);
        }
        out
    }

    // [spec:frosh:req:assets.url-helpers]
    pub fn asset_srcset(&self, srcset: &str) -> String {
        srcset
            .split(',')
            .map(|candidate| {
                let trimmed = candidate.trim();
                if trimmed.is_empty() {
                    return String::new();
                }
                let mut parts = trimmed.split_whitespace();
                let url = parts.next().unwrap_or("");
                let rest: Vec<&str> = parts.collect();
                let rewritten = self.asset(url);
                if rest.is_empty() {
                    rewritten
                } else {
                    format!("{rewritten} {}", rest.join(" "))
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn collect_hashes(root: &Path, dir: &Path, out: &mut HashMap<String, String>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_hashes(root, &path, out)?;
        } else if path.is_file() {
            let bytes = fs::read(&path)?;
            let rel = path.strip_prefix(root).unwrap_or(&path);
            let url = format!("/{}", rel.to_string_lossy().replace('\\', "/"));
            out.insert(url, content_hash(&bytes));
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

fn write_rewritten_img_tag(out: &mut String, tag: &str, manifest: &AssetManifest) {
    let bytes = tag.as_bytes();
    let mut pos = 0;
    while pos < tag.len() {
        let next_src = tag[pos..].find("src=\"").map(|i| pos + i);
        let next_srcset = tag[pos..].find("srcset=\"").map(|i| pos + i);
        let (attr_start, prefix_len, is_srcset) = match (next_src, next_srcset) {
            (Some(a), Some(b)) if a <= b => (a, 5, false),
            (Some(_), Some(b)) => (b, 8, true),
            (Some(a), None) => (a, 5, false),
            (None, Some(b)) => (b, 8, true),
            (None, None) => break,
        };
        let boundary_ok = attr_start == 0 || bytes[attr_start - 1].is_ascii_whitespace();
        let val_start = attr_start + prefix_len;
        if !boundary_ok {
            out.push_str(&tag[pos..val_start]);
            pos = val_start;
            continue;
        }
        let Some(rel_end) = tag[val_start..].find('"') else {
            break;
        };
        let val_end = val_start + rel_end;
        out.push_str(&tag[pos..val_start]);
        let val = &tag[val_start..val_end];
        if is_srcset {
            out.push_str(&manifest.asset_srcset(val));
        } else {
            out.push_str(&manifest.asset(val));
        }
        out.push('"');
        pos = val_end + 1;
    }
    out.push_str(&tag[pos..]);
}

// [spec:frosh:req:assets.auto-img-lock]
pub fn rewrite_img_locks(html: &str, manifest: &AssetManifest) -> String {
    if manifest.is_empty() || !html.contains("<img") {
        return html.to_owned();
    }
    rewrite_img_locks_inner(html, manifest)
}

pub fn rewrite_img_locks_owned(html: String, manifest: &AssetManifest) -> String {
    if manifest.is_empty() || !html.contains("<img") {
        return html;
    }
    rewrite_img_locks_inner(&html, manifest)
}

fn rewrite_img_locks_inner(html: &str, manifest: &AssetManifest) -> String {
    let mut out = String::with_capacity(html.len() + 64);
    let mut pos = 0;
    while let Some(rel_start) = html[pos..].find("<img") {
        let start = pos + rel_start;
        let after = start + 4;
        let valid_tag = html
            .as_bytes()
            .get(after)
            .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>' || *b == b'/');
        if !valid_tag {
            out.push_str(&html[pos..after]);
            pos = after;
            continue;
        }
        let Some(rel_end) = html[start..].find('>') else {
            break;
        };
        let end = start + rel_end + 1;
        out.push_str(&html[pos..start]);
        let tag = &html[start..end];
        if tag.contains("data-frosh-disable-lock") {
            out.push_str(tag);
        } else {
            write_rewritten_img_tag(&mut out, tag, manifest);
        }
        pos = end;
    }
    out.push_str(&html[pos..]);
    out
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    use dioxus::prelude::*;
    use poem::http::header;

    use crate::{App, AssetManifest, asset, asset_srcset, content_hash, static_files};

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
}
