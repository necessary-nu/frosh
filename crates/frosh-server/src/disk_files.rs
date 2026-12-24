use std::borrow::Cow;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::{File, Metadata};
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::SystemTime;

use poem::Body;
use tokio::sync::OnceCell;
use tokio::task::spawn_blocking;

use crate::assets::{hash_reader, mime_from_path};
use crate::compression::{ContentEncoding, PRECOMPRESSED, is_compressible_content_type};

const BODY_CHUNK_BYTES: u64 = 64 * 1024;
const MAX_REMEMBERED_HASHES: usize = 4096;

pub(crate) struct StaticDir {
    root: PathBuf,
    canonical_root: OnceLock<PathBuf>,
    pub(crate) hashes: HashCache,
}

/// A file with the precompressed siblings that lie beside it.
pub(crate) struct DiskAsset {
    pub(crate) file: DiskFile,
    pub(crate) siblings: Vec<(ContentEncoding, DiskFile)>,
}

impl StaticDir {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self {
            root,
            canonical_root: OnceLock::new(),
            hashes: HashCache::new(MAX_REMEMBERED_HASHES),
        }
    }

    fn canonical_root(&self) -> Option<&Path> {
        if self.canonical_root.get().is_none() {
            let root = std::fs::canonicalize(&self.root).ok()?;
            let _ = self.canonical_root.set(root);
        }
        self.canonical_root.get().map(PathBuf::as_path)
    }

    /// Opens the file at `rel`, or the `index.html` of the directory there.
    pub(crate) fn open(&self, rel: &Path) -> io::Result<Option<DiskAsset>> {
        let Some(root) = self.canonical_root() else {
            return Ok(None);
        };
        let mut name = Cow::Borrowed(rel);
        let mut file = DiskFile::open(root, &root.join(rel))?;
        if file.is_none() {
            name = Cow::Owned(rel.join("index.html"));
            file = DiskFile::open(root, &root.join(&name))?;
        }
        let Some(file) = file.filter(|_| is_spelled_as_on_disk(root, &name)) else {
            return Ok(None);
        };

        let mut siblings = Vec::new();
        if is_compressible_content_type(mime_from_path(&file.path().to_string_lossy())) {
            for encoding in PRECOMPRESSED {
                let mut path = file.path().as_os_str().to_owned();
                path.push(encoding.file_suffix());
                if let Ok(Some(sibling)) = DiskFile::open(root, Path::new(&path)) {
                    siblings.push((encoding, sibling));
                }
            }
        }
        Ok(Some(DiskAsset { file, siblings }))
    }

    // [spec:frosh:req:assets.matching-siblings]
    /// The most preferred sibling that decodes to the content with `hash`. One
    /// that an edit of its original left behind does not.
    pub(crate) async fn matching_sibling(
        &self,
        mut siblings: Vec<(ContentEncoding, DiskFile)>,
        accepted: &[ContentEncoding],
        hash: &str,
    ) -> io::Result<Option<(ContentEncoding, DiskFile)>> {
        for encoding in accepted {
            let Some(at) = siblings.iter().position(|(e, _)| e == encoding) else {
                continue;
            };
            let (_, sibling) = siblings.swap_remove(at);
            if self.hashes.decoded_hash(&sibling, *encoding).await? == hash {
                return Ok(Some((*encoding, sibling)));
            }
        }
        Ok(None)
    }
}

/// A file system can open `private` as `PRIVATE` too, a path that middleware
/// takes for another one. macOS and Windows have such file systems, and Linux
/// mounts them.
// [spec:frosh:req:assets.one-path]
fn is_spelled_as_on_disk(root: &Path, rel: &Path) -> bool {
    // Linux repeats the spelling it was asked for, and so does Wine for Windows.
    let shows_real_names = cfg!(target_vendor = "apple");
    let is_real = |path: &Path, canonical: &Path| shows_real_names && canonical == path;
    let path = root.join(rel);
    if std::fs::canonicalize(&path).is_ok_and(|canonical| is_real(&path, &canonical)) {
        return true;
    }
    let mut dir = root.to_owned();
    rel.iter().all(|name| {
        let path = dir.join(name);
        let Ok(canonical) = std::fs::canonicalize(&path) else {
            return false;
        };
        // Resolving a symbolic link loses its own name.
        let is_spelled = is_real(&path, &canonical)
            || has_one_spelling(&dir, name)
            || std::fs::read_dir(&dir).is_ok_and(|mut entries| {
                entries.any(|entry| entry.is_ok_and(|entry| entry.file_name() == name))
            });
        dir = canonical;
        is_spelled
    })
}

/// Whether `dir` certainly finds the file called `name` by no other name, which
/// spares reading all of it.
fn has_one_spelling(dir: &Path, name: &OsStr) -> bool {
    // `é` can be written in two ways that some file systems take for one.
    let Some(name) = name.to_str().filter(|name| name.is_ascii()) else {
        return false;
    };
    let Some(at) = name.find(|c: char| c.is_ascii_alphabetic()) else {
        // Windows makes short names like `2025~1`.
        return !name.contains('~');
    };
    let other = name.char_indices().map(|(index, c)| match index == at {
        true if c.is_ascii_lowercase() => c.to_ascii_uppercase(),
        true => c.to_ascii_lowercase(),
        false => c,
    });
    let other = dir.join(other.collect::<String>());
    let found = std::fs::symlink_metadata(other);
    found.is_err_and(|err| err.kind() == io::ErrorKind::NotFound)
}

/// Tells one content of a file from another without reading it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileVersion {
    len: u64,
    modified: Option<SystemTime>,
    /// Copying tools can carry the modification time over to new content, and
    /// reproducible builds give every file the same one. This time they cannot
    /// set.
    #[cfg(unix)]
    changed: (i64, i64),
}

impl FileVersion {
    fn of(meta: &Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Self {
            len: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            changed: (meta.ctime(), meta.ctime_nsec()),
        }
    }
}

/// One open file, so that its length, its hash and the bytes sent all belong
/// to the same content even when another file takes over its path meanwhile.
pub(crate) struct DiskFile {
    path: PathBuf,
    file: File,
    version: FileVersion,
}

impl DiskFile {
    /// `None` when `path` is no regular file, or a symbolic link leads it out
    /// of `root`, which has to be canonical.
    fn open(root: &Path, path: &Path) -> io::Result<Option<Self>> {
        let Ok(path) = std::fs::canonicalize(path) else {
            return Ok(None);
        };
        // Asked before opening, because opening a named pipe waits for a writer.
        let is_file = std::fs::metadata(&path).is_ok_and(|meta| meta.is_file());
        if !is_file || !path.starts_with(root) {
            return Ok(None);
        }
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err),
        };
        let version = FileVersion::of(&file.metadata()?);
        Ok(Some(Self {
            path,
            file,
            version,
        }))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn len(&self) -> u64 {
        self.version.len
    }

    pub(crate) fn into_body(self, part: Range<u64>) -> Body {
        let unsent = UnsentFile { file: self, part };
        Body::from_bytes_stream(futures_util::stream::try_unfold(unsent, |unsent| async {
            if unsent.part.is_empty() {
                return Ok(None);
            }
            spawn_blocking(move || unsent.next_chunk().map(Some))
                .await
                .map_err(io::Error::other)?
        }))
    }
}

struct UnsentFile {
    file: DiskFile,
    part: Range<u64>,
}

impl UnsentFile {
    /// Fails instead of sending the last chunk when the file was written to
    /// since it was opened. The client then drops the response, rather than
    /// caching it under a hash that is not its own.
    // [spec:frosh:req:assets.disk-reads]
    fn next_chunk(mut self) -> io::Result<(Vec<u8>, Self)> {
        let DiskFile { file, version, .. } = &mut self.file;
        let wanted = BODY_CHUNK_BYTES.min(self.part.end - self.part.start);
        let mut chunk = Vec::with_capacity(wanted as usize);
        file.seek(SeekFrom::Start(self.part.start))?;
        file.take(wanted).read_to_end(&mut chunk)?;
        self.part.start += chunk.len() as u64;

        // The change time is no use here: it also moves when the path gets a
        // new file, and that leaves this open one as it was.
        let is_rewritten = || {
            file.metadata().map(|meta| {
                let now = FileVersion::of(&meta);
                (now.len, now.modified) != (version.len, version.modified)
            })
        };
        if (chunk.len() as u64) < wanted || (self.part.is_empty() && is_rewritten()?) {
            return Err(io::Error::other("the file changed while it was sent"));
        }
        Ok((chunk, self))
    }
}

/// A file as it is, or what it decodes to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct HashKey {
    path: PathBuf,
    decoded: Option<ContentEncoding>,
}

struct HashEntry {
    version: FileVersion,
    hash: Arc<OnceCell<String>>,
    last_used: u64,
}

#[derive(Default)]
struct HashEntries {
    by_key: HashMap<HashKey, HashEntry>,
    uses: u64,
}

pub(crate) struct HashCache {
    capacity: usize,
    entries: Mutex<HashEntries>,
}

impl HashCache {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            entries: Mutex::default(),
        }
    }

    pub(crate) async fn content_hash(&self, file: &DiskFile) -> io::Result<String> {
        self.hash(file, None, hash_reader).await
    }

    async fn decoded_hash(&self, file: &DiskFile, encoding: ContentEncoding) -> io::Result<String> {
        self.hash(file, Some(encoding), move |file| {
            Ok(encoding.decoded_hash(file))
        })
        .await
    }

    // [spec:frosh:req:assets.disk-reads]
    async fn hash(
        &self,
        file: &DiskFile,
        decoded: Option<ContentEncoding>,
        compute: impl FnOnce(File) -> io::Result<String> + Send + 'static,
    ) -> io::Result<String> {
        let key = HashKey {
            path: file.path.clone(),
            decoded,
        };
        let cell = self.cell(key, file.version);
        if let Some(hash) = cell.get() {
            return Ok(hash.clone());
        }
        let file = file.file.try_clone()?;
        // On its own task, so that a client that hangs up does not make the
        // next one start reading from the beginning.
        tokio::spawn(async move {
            let compute = || async {
                spawn_blocking(|| compute(file))
                    .await
                    .map_err(io::Error::other)?
            };
            cell.get_or_try_init(compute).await.cloned()
        })
        .await
        .map_err(io::Error::other)?
    }

    /// The place for the hash of this version of a file, shared by every
    /// request that needs it. A full cache gives up its least recently used
    /// entry.
    fn cell(&self, key: HashKey, version: FileVersion) -> Arc<OnceCell<String>> {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let HashEntries { by_key, uses } = &mut *entries;
        *uses += 1;
        if let Some(entry) = by_key.get_mut(&key)
            && entry.version == version
        {
            entry.last_used = *uses;
            return Arc::clone(&entry.hash);
        }
        if by_key.len() >= self.capacity && !by_key.contains_key(&key) {
            let oldest = by_key.iter().min_by_key(|(_, entry)| entry.last_used);
            if let Some(oldest) = oldest.map(|(key, _)| key.clone()) {
                by_key.remove(&oldest);
            }
        }
        let hash = Arc::<OnceCell<String>>::default();
        by_key.insert(
            key,
            HashEntry {
                version,
                hash: Arc::clone(&hash),
                last_used: *uses,
            },
        );
        hash
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use super::{DiskFile, HashCache, has_one_spelling, is_spelled_as_on_disk};
    use crate::content_hash;

    /// Counts how often the hash of a file is computed.
    struct CountedHashes {
        root: std::path::PathBuf,
        cache: HashCache,
        computed: Arc<AtomicUsize>,
    }

    impl CountedHashes {
        fn new(capacity: usize) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let name = format!("frosh-hash-cache-{}-{id}", std::process::id());
            let root = std::env::temp_dir().join(name);
            fs::create_dir_all(&root).unwrap();
            Self {
                root: fs::canonicalize(root).unwrap(),
                cache: HashCache::new(capacity),
                computed: Arc::default(),
            }
        }

        async fn hash(&self, name: &str) -> String {
            let path = self.root.join(name);
            if !path.exists() {
                fs::write(&path, name).unwrap();
            }
            let file = DiskFile::open(&self.root, &path).unwrap().unwrap();
            let computed = Arc::clone(&self.computed);
            let compute = move |file| {
                computed.fetch_add(1, Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(20));
                super::hash_reader(file)
            };
            self.cache.hash(&file, None, compute).await.unwrap()
        }

        fn computed(&self) -> usize {
            self.computed.load(Ordering::Relaxed)
        }
    }

    impl Drop for CountedHashes {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    // [spec:frosh:req:assets.one-path/test]
    #[test]
    fn names_with_other_spellings_are_looked_up() -> Result<(), String> {
        struct Report {
            ignores_case: bool,
            have_one: Vec<(&'static str, bool)>,
            spelled: Vec<(&'static str, bool)>,
        }

        fn produce() -> Report {
            let dir = CountedHashes::new(1);
            let names = ["Private", "s\u{f8}k", "2025", "2025~1"];
            for name in names {
                fs::write(dir.root.join(name), "").unwrap();
            }
            let is_spelled = |name: &'static str| {
                let is_spelled = is_spelled_as_on_disk(&dir.root, name.as_ref());
                (name, is_spelled)
            };
            Report {
                ignores_case: dir.root.join("PRIVATE").exists(),
                have_one: names
                    .map(|name| (name, has_one_spelling(&dir.root, name.as_ref())))
                    .to_vec(),
                spelled: names
                    .into_iter()
                    .chain(["PRIVATE"])
                    .map(is_spelled)
                    .collect(),
            }
        }

        fn assert_report(
            Report {
                ignores_case,
                have_one,
                spelled,
            }: Report,
        ) -> Result<(), String> {
            for (name, has_one) in have_one {
                let expected = name == "2025" || (name == "Private" && !ignores_case);
                if has_one != expected {
                    return Err(format!("{name:?} has one spelling: {has_one}"));
                }
            }
            for (name, is_spelled) in spelled {
                if is_spelled != (name != "PRIVATE") {
                    return Err(format!("{name:?} is spelled as on disk: {is_spelled}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:assets.disk-reads/test]
    #[tokio::test]
    async fn concurrent_requests_read_a_file_once() -> Result<(), String> {
        struct Report {
            hashes: Vec<String>,
            computed: usize,
        }

        async fn produce() -> Report {
            let counted = Arc::new(CountedHashes::new(8));
            // A client that hangs up while the file is read.
            let hung_up = tokio::time::timeout(Duration::from_millis(5), counted.hash("video"));
            let _ = hung_up.await;

            let mut requests = tokio::task::JoinSet::new();
            for _ in 0..32 {
                let counted = Arc::clone(&counted);
                requests.spawn(async move { counted.hash("video").await });
            }
            Report {
                hashes: requests.join_all().await,
                computed: counted.computed(),
            }
        }

        fn assert_report(Report { hashes, computed }: Report) -> Result<(), String> {
            if computed != 1 {
                return Err(format!("one file was read {computed} times"));
            }
            let expected = content_hash(b"video");
            if hashes.iter().any(|hash| *hash != expected) {
                return Err(format!("a request got another hash: {hashes:?}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:assets.disk-reads/test]
    #[tokio::test]
    async fn a_full_cache_drops_the_least_used() -> Result<(), String> {
        struct Report {
            while_it_fits: usize,
            for_a_kept_file: usize,
            for_a_dropped_file: usize,
        }

        async fn produce() -> Report {
            let counted = CountedHashes::new(3);
            for name in ["logo", "old", "app", "logo", "app"] {
                counted.hash(name).await;
            }
            let while_it_fits = counted.computed();
            for name in ["new", "logo", "app"] {
                counted.hash(name).await;
            }
            let for_a_kept_file = counted.computed() - while_it_fits - 1;
            counted.hash("old").await;
            Report {
                while_it_fits,
                for_a_kept_file,
                for_a_dropped_file: counted.computed() - for_a_kept_file - while_it_fits - 1,
            }
        }

        fn assert_report(
            Report {
                while_it_fits,
                for_a_kept_file,
                for_a_dropped_file,
            }: Report,
        ) -> Result<(), String> {
            if while_it_fits != 3 {
                return Err(format!("three files took {while_it_fits} reads"));
            }
            if for_a_kept_file != 0 {
                return Err("a full cache dropped files still in use".to_owned());
            }
            if for_a_dropped_file != 1 {
                return Err("the cache grew past its capacity".to_owned());
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
