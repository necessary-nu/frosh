//! What an app does only while `frosh dev` runs it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::fingerprint::hash_dir;

/// Names the file in which `frosh dev` keeps the page version. It is set for
/// the server that `frosh dev` runs, and for nothing else.
pub const PAGE_VERSION_FILE_ENV: &str = "FROSH_DEV_PAGE_VERSION_FILE";

/// Changes with every edit that can leave a loaded page out of date.
#[derive(Clone, Debug)]
pub(crate) struct PageVersion(Arc<Path>);

impl PageVersion {
    /// `None` for an app that `frosh dev` does not run.
    pub(crate) fn from_env() -> Option<Self> {
        let file = PathBuf::from(std::env::var_os(PAGE_VERSION_FILE_ENV)?);
        file.is_file().then(|| Self(file.into()))
    }

    fn read(&self) -> Option<String> {
        std::fs::read_to_string(&self.0).ok()
    }
}

type Hashes = HashMap<String, String>;

/// A static directory whose files change while the app runs.
#[derive(Debug)]
pub(crate) struct LiveDir {
    root: PathBuf,
    version: PageVersion,
    /// Tells the files of the directory from what the app added.
    initial: Arc<Hashes>,
    latest: Mutex<Option<(String, Hashes)>>,
}

impl LiveDir {
    pub(crate) fn new(root: &Path, version: PageVersion, initial: Arc<Hashes>) -> Self {
        Self {
            root: root.to_path_buf(),
            version,
            initial,
            latest: Mutex::new(None),
        }
    }

    /// `manifest` with the hashes of the files as they are on disk. `None` if
    /// they cannot be read.
    // [spec:frosh:req:assets.dev-fingerprints]
    pub(crate) fn refresh(&self, manifest: &Hashes) -> Option<Hashes> {
        let version = self.version.read()?;
        let mut latest = self.latest.lock().unwrap_or_else(|e| e.into_inner());
        if latest.as_ref().is_none_or(|(seen, _)| *seen != version) {
            *latest = Some((version, hash_dir(&self.root).ok()?));
        }
        let (_, mut hashes) = latest.clone()?;
        let added = manifest
            .iter()
            .filter(|(url, hash)| self.initial.get(*url) != Some(hash));
        hashes.extend(added.map(|(url, hash)| (url.clone(), hash.clone())));
        Some(hashes)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::PageVersion;
    use crate::{App, AssetManifest, EmbeddedAssets, content_hash};

    fn temp_dir() -> PathBuf {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("frosh-dev-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    // [spec:frosh:req:assets.dev-fingerprints/test]
    #[tokio::test]
    async fn dev_asset_urls_follow_edited_files() -> Result<(), String> {
        struct Report {
            at_start: String,
            after_edits: String,
            outside_dev: [String; 2],
        }

        async fn produce() -> Report {
            let dir = temp_dir();
            let css = dir.join("static/app.css");
            fs::create_dir_all(dir.join("static")).unwrap();
            fs::write(&css, "one").unwrap();
            fs::write(dir.join("static/old.css"), "old").unwrap();
            let version_file = dir.join("page-version");
            fs::write(&version_file, "1").unwrap();

            let client = |mut manifest: AssetManifest| {
                manifest.insert("/added.js", "e1");
                App::<()>::new()
                    .asset_manifest(manifest)
                    .get("/", |ctx| async move {
                        ["/app.css", "/old.css", "/new.css", "/added.js"]
                            .map(|path| ctx.asset(path))
                            .join(" ")
                    })
                    .test_client()
            };
            let static_dir = dir.join("static");
            let version = PageVersion(version_file.clone().into());
            let dev = client(AssetManifest::of_dir(&static_dir, Some(version)).unwrap());
            let from_disk = client(AssetManifest::from_dir(&static_dir).unwrap());
            let files = EmbeddedAssets::default()
                .insert("/app.css", b"one")
                .insert("/old.css", b"old");
            let embedded = client(AssetManifest::from_embedded(&files));
            let page = async |client: &poem::test::TestClient<_>| {
                let page = client.get("/").send().await.0;
                page.into_body().into_string().await.unwrap()
            };

            let at_start = page(&dev).await;
            fs::write(&css, "two").unwrap();
            fs::remove_file(dir.join("static/old.css")).unwrap();
            fs::write(dir.join("static/new.css"), "new").unwrap();
            fs::write(&version_file, "2").unwrap();
            let report = Report {
                at_start,
                after_edits: page(&dev).await,
                outside_dev: [page(&from_disk).await, page(&embedded).await],
            };
            let _ = fs::remove_dir_all(&dir);
            report
        }

        fn assert_report(
            Report {
                at_start,
                after_edits,
                outside_dev,
            }: Report,
        ) -> Result<(), String> {
            let url = |path: &str, text: &str| {
                format!("{path}?__frosh={}", content_hash(text.as_bytes()))
            };
            let added = "/added.js?__frosh=e1";
            let started = format!(
                "{} {} /new.css {added}",
                url("/app.css", "one"),
                url("/old.css", "old")
            );
            let edited = format!(
                "{} /old.css {} {added}",
                url("/app.css", "two"),
                url("/new.css", "new")
            );
            let [from_disk, embedded] = outside_dev;
            for (found, expected) in [
                (at_start, &started),
                (after_edits, &edited),
                (from_disk, &started),
                (embedded, &started),
            ] {
                if found != *expected {
                    return Err(format!("the page links {found}, not {expected}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
