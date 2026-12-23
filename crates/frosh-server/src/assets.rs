use std::collections::HashMap;
use std::io::{self, Read};
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use poem::http::{HeaderValue, Method, StatusCode, header};
use poem::{Body, Response};
use tokio::task::spawn_blocking;

use crate::byte_range::RequestedPart;
use crate::compression::{
    ContentEncoding, PRECOMPRESSED, accepted_encodings, vary_on_accept_encoding,
};
use crate::context::{BoxFuture, Context, Middleware, RouteResult};
use crate::disk_files::{DiskAsset, DiskFile, StaticDir};

const HASH_READ_BUFFER_BYTES: usize = 64 * 1024;
const IMMUTABLE: &str = "public, max-age=31536000, immutable";

struct Fnv1a(u64);

impl Fnv1a {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn update(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }

    fn finish(self) -> String {
        format!("{:016x}", self.0)
    }
}

pub fn content_hash(bytes: &[u8]) -> String {
    let mut hasher = Fnv1a::new();
    hasher.update(bytes);
    hasher.finish()
}

pub(crate) fn hash_reader(mut reader: impl Read) -> io::Result<String> {
    let mut hasher = Fnv1a::new();
    let mut buf = vec![0u8; HASH_READ_BUFFER_BYTES];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => return Ok(hasher.finish()),
            Ok(n) => hasher.update(&buf[..n]),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
}

pub fn mime_from_path(path: &str) -> &'static str {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js" | "mjs") => "application/javascript; charset=utf-8",
        Some("json" | "map") => "application/json; charset=utf-8",
        Some("wasm") => "application/wasm",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("avif") => "image/avif",
        Some("gif") => "image/gif",
        Some("ico") => "image/x-icon",
        Some("mp4" | "m4v") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mov") => "video/quicktime",
        Some("ogv") => "video/ogg",
        Some("mp3") => "audio/mpeg",
        Some("m4a") => "audio/mp4",
        Some("aac") => "audio/aac",
        Some("wav") => "audio/wav",
        Some("ogg" | "oga" | "opus") => "audio/ogg",
        Some("flac") => "audio/flac",
        Some("vtt") => "text/vtt; charset=utf-8",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        Some("eot") => "application/vnd.ms-fontobject",
        Some("pdf") => "application/pdf",
        Some("webmanifest") => "application/manifest+json",
        Some("txt") => "text/plain; charset=utf-8",
        Some("csv") => "text/csv; charset=utf-8",
        Some("md" | "markdown") => "text/markdown; charset=utf-8",
        Some("xml") => "application/xml; charset=utf-8",
        Some("rss") => "application/rss+xml; charset=utf-8",
        Some("atom") => "application/atom+xml; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn normalize_etag(tag: &str) -> &str {
    tag.trim().trim_start_matches("W/")
}

fn etag_matches(if_none_match: &str, etag: &str) -> bool {
    let target = normalize_etag(etag);
    if_none_match.split(',').any(|candidate| {
        let trimmed = candidate.trim();
        trimmed == "*" || normalize_etag(trimmed) == target
    })
}

fn extract_frosh_query_hash(query: Option<&str>) -> Option<&str> {
    let q = query?;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == "__frosh"
            && !v.is_empty()
        {
            return Some(v);
        }
    }
    None
}

fn decode_percent(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?;
            let val = u8::from_str_radix(hex, 16).ok()?;
            out.push(val);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The path under the static root that a URL path names. `None` when it names
/// none, because it is undecodable or could leave the root; it may still be
/// the path of a route.
fn relative_file_path(raw_url_path: &str) -> Option<PathBuf> {
    let decoded = decode_percent(raw_url_path)?;
    if decoded.contains(['\0', '\\']) {
        return None;
    }
    let mut rel = PathBuf::new();
    for comp in Path::new(decoded.trim_start_matches('/')).components() {
        match comp {
            Component::Normal(part) => rel.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    (!rel.as_os_str().is_empty()).then_some(rel)
}

#[derive(Clone, Debug)]
pub struct EmbeddedAsset {
    pub path: String,
    pub bytes: &'static [u8],
    pub content_type: &'static str,
    pub hash: String,
}

#[derive(Clone, Debug, Default)]
pub struct EmbeddedAssets {
    entries: HashMap<String, EmbeddedAsset>,
}

impl EmbeddedAssets {
    // [spec:frosh:req:assets.single-binary-embed]
    pub fn insert(mut self, path: impl Into<String>, bytes: &'static [u8]) -> Self {
        let raw = path.into();
        let norm = raw.trim_start_matches('/').to_owned();
        let content_type = mime_from_path(&norm);
        let hash = content_hash(bytes);
        self.entries.insert(
            norm.clone(),
            EmbeddedAsset {
                path: norm,
                bytes,
                content_type,
                hash,
            },
        );
        self
    }

    pub fn get(&self, rel_path: &str) -> Option<&EmbeddedAsset> {
        self.entries.get(rel_path.trim_start_matches('/'))
    }

    pub fn hash_for(&self, url_path: &str) -> Option<&str> {
        self.get(url_path).map(|e| e.hash.as_str())
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &EmbeddedAsset)> {
        self.entries.iter()
    }
}

struct PreparedSibling {
    encoding: ContentEncoding,
    bytes: &'static [u8],
    etag: HeaderValue,
}

struct PreparedEmbeddedAsset {
    bytes: &'static [u8],
    content_type: HeaderValue,
    hash: String,
    etag: HeaderValue,
    siblings: Vec<PreparedSibling>,
}

struct PreparedEmbeddedAssets {
    entries: HashMap<String, PreparedEmbeddedAsset>,
}

impl PreparedEmbeddedAssets {
    fn from_embedded(assets: EmbeddedAssets) -> Self {
        let mut entries = HashMap::with_capacity(assets.entries.len());
        for (key, asset) in &assets.entries {
            let mut siblings = Vec::new();
            for enc in PRECOMPRESSED {
                let sibling_key = format!("{key}{}", enc.file_suffix());
                if let Some(sibling) = assets.entries.get(&sibling_key)
                    && enc.decoded_hash(sibling.bytes) == asset.hash
                {
                    let etag_str = encoded_etag(&asset.hash, Some(enc));
                    siblings.push(PreparedSibling {
                        encoding: enc,
                        bytes: sibling.bytes,
                        etag: HeaderValue::from_str(&etag_str)
                            .expect("encoded etag is valid ASCII"),
                    });
                }
            }
            let etag_str = encoded_etag(&asset.hash, None);
            entries.insert(
                key.clone(),
                PreparedEmbeddedAsset {
                    bytes: asset.bytes,
                    content_type: HeaderValue::from_static(asset.content_type),
                    hash: asset.hash.clone(),
                    etag: HeaderValue::from_str(&etag_str).expect("etag is valid ASCII"),
                    siblings,
                },
            );
        }
        Self { entries }
    }

    fn get(&self, rel_path: &str) -> Option<&PreparedEmbeddedAsset> {
        self.entries.get(rel_path.trim_start_matches('/'))
    }
}

enum StaticSource {
    Disk(Arc<StaticDir>),
    Embedded(Arc<PreparedEmbeddedAssets>),
}

pub struct StaticFilesMiddleware {
    source: StaticSource,
}

enum Content {
    Embedded(&'static [u8]),
    Disk(DiskFile),
}

impl Content {
    fn len(&self) -> u64 {
        match self {
            Content::Embedded(bytes) => bytes.len() as u64,
            Content::Disk(file) => file.len(),
        }
    }

    fn into_body(self, part: Range<u64>) -> Body {
        match self {
            Content::Embedded(bytes) => Body::from(&bytes[part.start as usize..part.end as usize]),
            Content::Disk(file) => file.into_body(part),
        }
    }
}

/// A file in the encoding chosen for a request.
struct Representation<'a> {
    content: Content,
    content_type: HeaderValue,
    encoding: Option<ContentEncoding>,
    etag: HeaderValue,
    /// Of the file itself, whatever the encoding.
    hash: &'a str,
    varies: bool,
}

// [spec:frosh:req:assets.range-requests]
fn respond(meta: &StaticRequestMeta, file: Representation<'_>, part: RequestedPart) -> Response {
    let len = file.content.len();
    let mut response = Response::builder()
        .header(header::CONTENT_TYPE, file.content_type)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::ETAG, &file.etag)
        .finish();
    let headers = response.headers_mut();
    if meta.pins(file.hash) {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(IMMUTABLE));
    }
    if file.varies {
        vary_on_accept_encoding(headers);
    }
    match file.encoding {
        Some(encoding) => {
            let encoding = HeaderValue::from_static(encoding.as_str());
            headers.insert(header::CONTENT_ENCODING, encoding);
        }
        None => {
            headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        }
    }
    let is_unchanged = |known: &str| {
        let etag = file.etag.to_str();
        etag.is_ok_and(|etag| etag_matches(known, etag))
    };
    if meta.if_none_match.as_deref().is_some_and(is_unchanged) {
        return not_modified_response(headers);
    }

    let part = match part {
        RequestedPart::Whole => 0..len,
        RequestedPart::Bytes(part) => {
            let range = format!("bytes {}-{}/{len}", part.start, part.end - 1);
            let range = HeaderValue::from_str(&range).expect("numbers are valid in a header");
            response.headers_mut().insert(header::CONTENT_RANGE, range);
            response.set_status(StatusCode::PARTIAL_CONTENT);
            part
        }
        RequestedPart::OutOfBounds => {
            return Response::builder()
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{len}"))
                .finish();
        }
    };
    let part_len = HeaderValue::from(part.end - part.start);
    response
        .headers_mut()
        .insert(header::CONTENT_LENGTH, part_len);
    if meta.method == Method::GET {
        response.set_body(file.content.into_body(part));
    }
    response
}

struct StaticRequestMeta {
    method: Method,
    rel: PathBuf,
    if_none_match: Option<String>,
    if_range: Option<String>,
    range: Option<String>,
    query_hash: Option<String>,
    accepted: Vec<ContentEncoding>,
    directory_index: bool,
}

impl StaticRequestMeta {
    /// Whether the requested URL names this content by its hash, in its query
    /// or, as in `app.<hash>.js`, in its file name. A browser never asks again
    /// for an immutable response, so a hash that merely looks right, or stands
    /// in the name of the file a link points to, must not count.
    // [spec:frosh:req:assets.url-helpers]
    // [spec:frosh:req:assets.hashed-names]
    fn pins(&self, content_hash: &str) -> bool {
        self.query_hash.as_deref() == Some(content_hash)
            || self
                .rel
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.split('.').any(|part| part == content_hash))
    }

    /// The part that is asked for of the file with this ETag. It counts in
    /// bytes of the file itself, so a compressed sibling cannot answer it.
    fn requested_part(&self, etag: &str, len: u64) -> RequestedPart {
        let is_still_valid = self.if_range.as_deref().is_none_or(|known| known == etag);
        match self.range.as_deref() {
            Some(range) if is_still_valid && self.method == Method::GET => {
                RequestedPart::parse(range, len)
            }
            _ => RequestedPart::Whole,
        }
    }
}

fn serve_embedded(assets: &PreparedEmbeddedAssets, meta: &StaticRequestMeta) -> Option<Response> {
    let key = meta.rel.to_string_lossy();
    let normalized = if key.contains('\\') {
        std::borrow::Cow::Owned(key.replace('\\', "/"))
    } else {
        key
    };
    let entry = if let Some(found) = assets.get(&normalized) {
        found
    } else if meta.directory_index {
        let index_key = format!("{normalized}/index.html");
        assets.get(&index_key)?
    } else {
        return None;
    };

    let etag = entry.etag.to_str().unwrap_or_default();
    let part = meta.requested_part(etag, entry.bytes.len() as u64);
    let sibling = match part {
        RequestedPart::Whole => meta
            .accepted
            .iter()
            .find_map(|enc| entry.siblings.iter().find(|s| s.encoding == *enc)),
        _ => None,
    };
    let (encoding, bytes, etag) = match sibling {
        Some(sibling) => (Some(sibling.encoding), sibling.bytes, &sibling.etag),
        None => (None, entry.bytes, &entry.etag),
    };
    let file = Representation {
        content: Content::Embedded(bytes),
        content_type: entry.content_type.clone(),
        encoding,
        etag: etag.clone(),
        hash: &entry.hash,
        varies: !entry.siblings.is_empty(),
    };
    Some(respond(meta, file, part))
}

// [spec:frosh:req:assets.disk-reads]
async fn serve_disk(
    disk: Arc<StaticDir>,
    meta: &StaticRequestMeta,
) -> io::Result<Option<Response>> {
    let (opener, rel) = (Arc::clone(&disk), meta.rel.clone());
    let directory_index = meta.directory_index;
    let opened = spawn_blocking(move || opener.open(&rel, directory_index))
        .await
        .map_err(io::Error::other)??;
    let Some(DiskAsset { file, siblings }) = opened else {
        return Ok(None);
    };

    let content_type = mime_from_path(&file.path().to_string_lossy());
    let hash = disk.hashes.content_hash(&file).await?;
    let part = meta.requested_part(&encoded_etag(&hash, None), file.len());
    let varies = !siblings.is_empty();
    let sibling = match part {
        RequestedPart::Whole => {
            disk.matching_sibling(siblings, &meta.accepted, &hash)
                .await?
        }
        _ => None,
    };
    let (encoding, file) = match sibling {
        Some((encoding, sibling)) => (Some(encoding), sibling),
        None => (None, file),
    };
    let etag = encoded_etag(&hash, encoding);
    let file = Representation {
        content: Content::Disk(file),
        content_type: HeaderValue::from_static(content_type),
        encoding,
        etag: HeaderValue::from_str(&etag).expect("etag is valid ASCII"),
        hash: &hash,
        varies,
    };
    Ok(Some(respond(meta, file, part)))
}

// [spec:frosh:req:assets.static-serving+1]
// [spec:frosh:req:assets.single-binary-embed]
// [spec:frosh:req:assets.directory-index]
// [spec:frosh:req:assets.precompressed]
impl<S: Clone + Send + Sync + 'static> Middleware<S> for StaticFilesMiddleware {
    fn call(&self, ctx: Context<S>) -> BoxFuture<'static, RouteResult> {
        let source = match &self.source {
            StaticSource::Disk(disk) => StaticSource::Disk(Arc::clone(disk)),
            StaticSource::Embedded(map) => StaticSource::Embedded(Arc::clone(map)),
        };

        Box::pin(async move {
            let method = ctx.req().method().clone();
            if !matches!(method, Method::GET | Method::HEAD) {
                return ctx.next().await;
            }

            let Some(rel) = relative_file_path(ctx.url().path()) else {
                return ctx.next().await;
            };

            let req_meta = StaticRequestMeta {
                method,
                rel,
                if_none_match: ctx.req().header(header::IF_NONE_MATCH).map(str::to_owned),
                if_range: ctx.req().header(header::IF_RANGE).map(str::to_owned),
                range: ctx.req().header(header::RANGE).map(str::to_owned),
                query_hash: extract_frosh_query_hash(ctx.url().query()).map(ToOwned::to_owned),
                accepted: accepted_encodings(ctx.req().headers()),
                // As in Fresh, `/dir` (never `/dir/`) serves `dir/index.html`.
                directory_index: !ctx.url().path().ends_with('/'),
            };

            let served = match source {
                StaticSource::Embedded(assets) => serve_embedded(&assets, &req_meta).map(Ok),
                StaticSource::Disk(disk) => serve_disk(disk, &req_meta)
                    .await
                    .map_err(poem::error::InternalServerError)
                    .transpose(),
            };
            match served {
                Some(res) => res,
                None => ctx.next().await,
            }
        })
    }
}

fn not_modified_response(headers: &poem::http::HeaderMap) -> Response {
    let mut builder = Response::builder().status(StatusCode::NOT_MODIFIED);
    if let Some(etag) = headers.get(header::ETAG) {
        builder = builder.header(header::ETAG, etag);
    }
    if let Some(cc) = headers.get(header::CACHE_CONTROL) {
        builder = builder.header(header::CACHE_CONTROL, cc);
    }
    if let Some(vary) = headers.get(header::VARY) {
        builder = builder.header(header::VARY, vary);
    }
    builder.finish()
}

// Each encoding is its own representation, so it needs its own strong ETag.
fn encoded_etag(hash: &str, encoding: Option<ContentEncoding>) -> String {
    match encoding {
        Some(enc) => format!("\"{hash}-{}\"", enc.as_str()),
        None => format!("\"{hash}\""),
    }
}

// [spec:frosh:req:assets.static-serving+1]
// [spec:frosh:req:assets.range-requests]
pub fn static_files(dir: impl Into<PathBuf>) -> StaticFilesMiddleware {
    StaticFilesMiddleware {
        source: StaticSource::Disk(Arc::new(StaticDir::new(dir.into()))),
    }
}

// [spec:frosh:req:assets.single-binary-embed]
// [spec:frosh:req:assets.range-requests]
pub fn static_files_embedded(assets: EmbeddedAssets) -> StaticFilesMiddleware {
    StaticFilesMiddleware {
        source: StaticSource::Embedded(Arc::new(PreparedEmbeddedAssets::from_embedded(assets))),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use futures_util::StreamExt;
    use poem::Response;
    use poem::endpoint::BoxEndpoint;
    use poem::http::{StatusCode, header};
    use poem::test::TestClient;
    use tokio::runtime::Handle;

    use crate::{
        App, ContentEncoding, EmbeddedAssets, content_hash, static_files, static_files_embedded,
    };

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("frosh-static-{name}-{unique}"));
        fs::create_dir_all(&dir).unwrap();
        fs::canonicalize(dir).unwrap()
    }

    struct Answer {
        request: String,
        status: u16,
        body: String,
    }

    impl std::fmt::Display for Answer {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{}: {} {:?}", self.request, self.status, self.body)
        }
    }

    impl Answer {
        async fn read(request: impl Into<String>, response: Response) -> Self {
            Self {
                request: request.into(),
                status: response.status().as_u16(),
                body: response.into_body().into_string().await.unwrap(),
            }
        }
    }

    async fn ask(source: &str, client: &TestClient<BoxEndpoint<'static>>, path: &str) -> Answer {
        let response = client.get(path).send().await.0;
        Answer::read(format!("{source} {path}"), response).await
    }

    // [spec:frosh:req:assets.static-serving+1/test]
    #[tokio::test]
    async fn static_files_serves_etag_and_304() -> Result<(), String> {
        struct Report {
            content_type: String,
            fresh: Answer,
            unchanged: Answer,
            etags: [String; 2],
            route: Answer,
        }

        async fn produce() -> Report {
            let dir = temp_dir("etag");
            fs::write(dir.join("app.css"), "body { color: red; }").unwrap();
            let client = App::<()>::new()
                .with(static_files(&dir))
                .get("/fallback", |_ctx| async { "route-ok" })
                .test_client();

            let res = client.get("/app.css").send().await.0;
            let content_type = res.content_type().unwrap_or_default().to_owned();
            let etag = res.header(header::ETAG).unwrap_or_default().to_owned();
            let fresh = Answer::read("GET /app.css", res).await;
            let request = client.get("/app.css");
            let res = request.header(header::IF_NONE_MATCH, &etag).send().await.0;
            let repeated_etag = res.header(header::ETAG).unwrap_or_default().to_owned();
            let unchanged = Answer::read("a repeated GET /app.css", res).await;
            let route = ask("disk", &client, "/fallback").await;
            let _ = fs::remove_dir_all(&dir);
            Report {
                content_type,
                fresh,
                unchanged,
                etags: [etag, repeated_etag],
                route,
            }
        }

        fn assert_report(
            Report {
                content_type,
                fresh,
                unchanged,
                etags: [etag, repeated_etag],
                route,
            }: Report,
        ) -> Result<(), String> {
            if content_type != "text/css; charset=utf-8" {
                return Err(format!("wrong content type for CSS: {content_type}"));
            }
            if fresh.status != 200 || fresh.body != "body { color: red; }" {
                return Err(format!("expected the file, got {fresh}"));
            }
            if unchanged.status != 304 || !unchanged.body.is_empty() {
                return Err(format!("expected an empty 304, got {unchanged}"));
            }
            if route.body != "route-ok" {
                return Err(format!("expected the route, got {route}"));
            }
            if etag.is_empty() || etag != repeated_etag {
                return Err(format!("the ETag changed: {etag}, then {repeated_etag}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:assets.static-serving+1/test]
    #[tokio::test]
    async fn unservable_paths_reach_the_routes() -> Result<(), String> {
        struct Report {
            answers: Vec<Answer>,
        }

        async fn produce() -> Report {
            let dir = temp_dir("fallthrough");
            let app = || App::<()>::new().get("/t/:tag", |_ctx| async { "route" });
            let disk = app().with(static_files(&dir)).test_client();
            let embedded = app()
                .with(static_files_embedded(EmbeddedAssets::default()))
                .test_client();
            let mut answers = Vec::new();
            for (source, client) in [("disk", &disk), ("embedded", &embedded)] {
                for path in [
                    "/t/a%5Cb", "/t/a\\b", "/t/100%", "/t/%zz", "/t/%ff", "/t/a%00", "/t/..",
                ] {
                    answers.push(ask(source, client, path).await);
                }
            }
            let _ = fs::remove_dir_all(&dir);
            Report { answers }
        }

        fn assert_report(Report { answers }: Report) -> Result<(), String> {
            for answer in answers {
                if answer.status != 200 || answer.body != "route" {
                    return Err(format!("missed its route: {answer}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:assets.static-serving+1/test]
    #[cfg(unix)]
    #[tokio::test]
    async fn traversal_never_leaves_the_static_root() -> Result<(), String> {
        struct Report {
            answers: Vec<Answer>,
            inside_link: Answer,
            linked_sibling: Answer,
        }

        async fn produce() -> Report {
            let outer = temp_dir("traversal");
            let root = outer.join("static");
            fs::create_dir_all(root.join("sub")).unwrap();
            fs::write(outer.join("secret.txt"), "secret").unwrap();
            fs::write(outer.join("index.html"), "secret").unwrap();
            fs::write(root.join("open.txt"), "open").unwrap();
            for (target, link) in [
                (outer.join("secret.txt"), "file-link.txt"),
                (outer.join("secret.txt"), "open.txt.br"),
                (outer.clone(), "dir-link"),
                (outer.join("index.html"), "sub/index.html"),
                (root.join("open.txt"), "inside-link.txt"),
            ] {
                std::os::unix::fs::symlink(target, root.join(link)).unwrap();
            }

            let absolute = outer.join("secret.txt").to_string_lossy().into_owned();
            let paths = [
                "/../secret.txt",
                "/sub/../../secret.txt",
                "/%2e%2e/secret.txt",
                "/%2E%2E%2Fsecret.txt",
                "/sub%2f..%2f..%2fsecret.txt",
                "/%252e%252e/secret.txt",
                "/%252e%252e%252fsecret.txt",
                "/..\\secret.txt",
                "/..%5Csecret.txt",
                "/..%255Csecret.txt",
                "/../secret.txt%00.css",
                "/open.txt%00/../../secret.txt",
                "/%c0%ae%c0%ae/secret.txt",
                "/%u002e%u002e/secret.txt",
                "/file-link.txt",
                "/dir-link/secret.txt",
                "/dir-link",
                "/sub",
                &absolute,
                &format!("/{absolute}"),
                &format!("/{}", absolute.replace('/', "%2F")),
                &format!("/sub/{}", absolute.replace('/', "%2f")),
            ]
            .map(str::to_owned);

            let disk = App::<()>::new().with(static_files(&root)).test_client();
            let embedded = App::<()>::new()
                .with(static_files_embedded(
                    EmbeddedAssets::default()
                        .insert("/open.txt", b"open")
                        .insert("/../secret.txt", b"secret"),
                ))
                .test_client();
            let mut answers = Vec::new();
            for (source, client) in [("disk", &disk), ("embedded", &embedded)] {
                for path in &paths {
                    answers.push(ask(source, client, path).await);
                }
            }
            let inside_link = ask("disk", &disk, "/inside-link.txt").await;
            let request = disk.get("/open.txt").header(header::ACCEPT_ENCODING, "br");
            let linked_sibling = Answer::read("disk /open.txt as br", request.send().await.0).await;
            let _ = fs::remove_dir_all(&outer);
            Report {
                answers,
                inside_link,
                linked_sibling,
            }
        }

        fn assert_report(
            Report {
                answers,
                inside_link,
                linked_sibling,
            }: Report,
        ) -> Result<(), String> {
            if inside_link.body != "open" {
                return Err(format!("a link inside the root broke: {inside_link}"));
            }
            if linked_sibling.body != "open" {
                return Err(format!("a sibling led out of the root: {linked_sibling}"));
            }
            for answer in answers {
                if answer.status != 404 || answer.body.contains("secret") {
                    return Err(format!("was not passed on: {answer}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:assets.single-binary-embed/test]
    #[tokio::test]
    async fn embedded_assets_serve_etag_304_and_immutable_cache() {
        static WASM_BYTES: &[u8] = b"\0asm\x01\0\0\0";
        static JS_BYTES: &[u8] = b"export const ok = true;";
        let js_hash = content_hash(JS_BYTES);

        let embedded = EmbeddedAssets::default()
            .insert("frosh/runtime.js", JS_BYTES)
            .insert("frosh/islands.wasm", WASM_BYTES);

        let client = App::<()>::new()
            .with(static_files_embedded(embedded))
            .test_client();

        let res = client
            .get(format!("/frosh/runtime.js?__frosh={js_hash}"))
            .send()
            .await;
        res.assert_status_is_ok();
        res.assert_header(
            header::CONTENT_TYPE,
            "application/javascript; charset=utf-8",
        );
        res.assert_header(header::CACHE_CONTROL, "public, max-age=31536000, immutable");
        let etag = res
            .0
            .headers()
            .get(header::ETAG)
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        res.assert_text("export const ok = true;").await;

        let wasm = client.get("/frosh/islands.wasm").send().await;
        wasm.assert_status_is_ok();
        wasm.assert_header(header::CONTENT_TYPE, "application/wasm");

        let not_mod = client
            .get("/frosh/runtime.js")
            .header(header::IF_NONE_MATCH, &etag)
            .send()
            .await;
        not_mod.assert_status(StatusCode::NOT_MODIFIED);
    }

    // [spec:frosh:req:assets.directory-index/test]
    #[tokio::test]
    async fn directory_paths_serve_their_index_html() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("frosh-static-index-{unique}"));
        fs::create_dir_all(dir.join("talk/img")).unwrap();
        fs::write(dir.join("index.html"), "<p>root</p>").unwrap();
        fs::write(dir.join("talk/index.html"), "<p>talk</p>").unwrap();

        let client = App::<()>::new()
            .with(static_files(&dir))
            .get("/", |_ctx| async { "route-root" })
            .test_client();

        let res = client.get("/talk").send().await;
        res.assert_status_is_ok();
        res.assert_header(header::CONTENT_TYPE, "text/html; charset=utf-8");
        res.assert_text("<p>talk</p>").await;

        client
            .get("/talk/")
            .send()
            .await
            .assert_status(StatusCode::NOT_FOUND);
        client
            .get("/talk/img")
            .send()
            .await
            .assert_status(StatusCode::NOT_FOUND);
        client.get("/").send().await.assert_text("route-root").await;

        let embedded = EmbeddedAssets::default()
            .insert("/index.html", b"<p>root</p>")
            .insert("/talk/index.html", b"<p>talk</p>");
        let client = App::<()>::new()
            .with(static_files_embedded(embedded))
            .get("/", |_ctx| async { "route-root" })
            .test_client();

        let res = client.get("/talk").send().await;
        res.assert_status_is_ok();
        res.assert_header(header::CONTENT_TYPE, "text/html; charset=utf-8");
        res.assert_text("<p>talk</p>").await;
        client
            .get("/talk/")
            .send()
            .await
            .assert_status(StatusCode::NOT_FOUND);
        client.get("/").send().await.assert_text("route-root").await;

        let _ = fs::remove_dir_all(&dir);
    }

    fn encode(encoding: ContentEncoding, content: &[u8]) -> &'static [u8] {
        let mut encoded = Vec::new();
        match encoding {
            ContentEncoding::Brotli => brotli::CompressorWriter::new(&mut encoded, 4096, 9, 18)
                .write_all(content)
                .unwrap(),
            ContentEncoding::Gzip => {
                flate2::write::GzEncoder::new(&mut encoded, flate2::Compression::best())
                    .write_all(content)
                    .unwrap();
            }
        }
        encoded.leak()
    }

    // [spec:frosh:req:assets.precompressed/test]
    // [spec:frosh:req:assets.matching-siblings/test]
    #[tokio::test]
    async fn only_matching_siblings_replace_their_file() -> Result<(), String> {
        const CONTENT: &[u8] = b"export const answer = 42;";
        const OLD: &[u8] = b"export const answer = 41;";

        #[derive(Debug, PartialEq)]
        struct Served {
            encoding: Option<String>,
            etag: String,
            vary: Option<String>,
            body: Vec<u8>,
        }

        struct Report {
            preferred: Vec<Served>,
            gzip_only: Vec<Served>,
            identity: Vec<Served>,
            unusable_siblings: Vec<Served>,
            after_an_edit: Served,
            repeated_status: Vec<u16>,
        }

        async fn get(
            client: &TestClient<BoxEndpoint<'static>>,
            path: &str,
            accept: &str,
        ) -> Served {
            let request = client.get(path).header(header::ACCEPT_ENCODING, accept);
            let res = request.send().await.0;
            let read = |name| res.header(name).map(str::to_owned);
            Served {
                encoding: read(header::CONTENT_ENCODING),
                etag: read(header::ETAG).unwrap_or_default(),
                vary: read(header::VARY),
                body: res.into_body().into_vec().await.unwrap(),
            }
        }

        async fn produce() -> Report {
            let dir = temp_dir("precompressed");
            let mut embedded = EmbeddedAssets::default();
            for (name, bytes) in [
                ("app.js", CONTENT),
                ("app.js.br", encode(ContentEncoding::Brotli, CONTENT)),
                ("app.js.gz", encode(ContentEncoding::Gzip, CONTENT)),
                ("edited.js", CONTENT),
                ("edited.js.br", encode(ContentEncoding::Brotli, OLD)),
                ("edited.js.gz", b"not gzip at all"),
            ] {
                fs::write(dir.join(name), bytes).unwrap();
                embedded = embedded.insert(name, bytes);
            }
            let app = || App::<()>::new().compression(false);
            let disk = app().with(static_files(&dir)).test_client();
            let embedded = app().with(static_files_embedded(embedded)).test_client();

            let mut report = Report {
                preferred: Vec::new(),
                gzip_only: Vec::new(),
                identity: Vec::new(),
                unusable_siblings: Vec::new(),
                after_an_edit: get(&disk, "/app.js", "br").await,
                repeated_status: Vec::new(),
            };
            for client in [&disk, &embedded] {
                let preferred = get(client, "/app.js", "gzip, br").await;
                let repeated = client
                    .get("/app.js")
                    .header(header::ACCEPT_ENCODING, "gzip, br")
                    .header(header::IF_NONE_MATCH, &preferred.etag);
                let status = repeated.send().await.0.status();
                report.repeated_status.push(status.as_u16());
                report.preferred.push(preferred);
                report.gzip_only.push(get(client, "/app.js", "gzip").await);
                report.identity.push(get(client, "/app.js", "").await);
                let unusable = get(client, "/edited.js", "gzip, br").await;
                report.unusable_siblings.push(unusable);
            }
            fs::write(dir.join("app.js"), OLD).unwrap();
            report.after_an_edit = get(&disk, "/app.js", "br").await;
            let _ = fs::remove_dir_all(&dir);
            report
        }

        fn assert_report(
            Report {
                preferred,
                gzip_only,
                identity,
                unusable_siblings,
                after_an_edit,
                repeated_status,
            }: Report,
        ) -> Result<(), String> {
            let expected = |encoding: Option<ContentEncoding>, content: &[u8]| Served {
                encoding: encoding.map(|e| e.as_str().to_owned()),
                etag: super::encoded_etag(&content_hash(content), encoding),
                vary: Some("Accept-Encoding".to_owned()),
                body: encoding.map_or(content, |e| encode(e, content)).to_vec(),
            };
            let brotli = expected(Some(ContentEncoding::Brotli), CONTENT);
            let gzip = expected(Some(ContentEncoding::Gzip), CONTENT);
            let plain = expected(None, CONTENT);
            for (served, expected) in [
                (preferred, &brotli),
                (gzip_only, &gzip),
                (identity, &plain),
                (vec![after_an_edit], &expected(None, OLD)),
            ] {
                if served.iter().any(|s| s != expected) {
                    return Err(format!("expected {expected:?}, got {served:?}"));
                }
            }
            for served in unusable_siblings {
                if served.encoding.is_some() || served.body != CONTENT || served.etag != plain.etag
                {
                    return Err(format!("served a sibling of other content: {served:?}"));
                }
            }
            if repeated_status != [304, 304] {
                return Err(format!("expected 304 twice, got {repeated_status:?}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:assets.disk-reads/test]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_replaced_file_keeps_its_own_hash() -> Result<(), String> {
        struct Report {
            mismatched: Vec<String>,
        }

        async fn produce() -> Report {
            let dir = temp_dir("replaced");
            let versions = ["a".repeat(20_000), "b".repeat(20_001)];
            fs::write(dir.join("app.js"), &versions[0]).unwrap();
            let app = App::<()>::new().compression(false);
            let client = app.with(static_files(&dir)).test_client();

            let done = AtomicBool::new(false);
            let mismatched = std::thread::scope(|scope| {
                scope.spawn(|| {
                    for version in versions.iter().cycle() {
                        if done.load(Ordering::Relaxed) {
                            break;
                        }
                        fs::write(dir.join("next"), version).unwrap();
                        fs::rename(dir.join("next"), dir.join("app.js")).unwrap();
                    }
                });
                let mismatched = tokio::task::block_in_place(|| {
                    Handle::current().block_on(async {
                        let mut mismatched = Vec::new();
                        for _ in 0..300 {
                            let res = client.get("/app.js").send().await.0;
                            let etag = res.header(header::ETAG).unwrap_or_default().to_owned();
                            let body = res.into_body().into_vec().await.unwrap();
                            if etag != format!("\"{}\"", content_hash(&body)) {
                                mismatched.push(etag);
                            }
                        }
                        mismatched
                    })
                });
                done.store(true, Ordering::Relaxed);
                mismatched
            });
            let _ = fs::remove_dir_all(&dir);
            Report { mismatched }
        }

        fn assert_report(Report { mismatched }: Report) -> Result<(), String> {
            if !mismatched.is_empty() {
                return Err(format!("sent under another file's hash: {mismatched:?}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:assets.disk-reads/test]
    #[tokio::test]
    async fn rewritten_files_never_pass_for_the_old() -> Result<(), String> {
        struct Report {
            rest_of_the_body: Result<usize, String>,
            shortened_body: Result<usize, String>,
            same_length_and_time: u16,
        }

        async fn body_after(path: &Path, rewritten: String) -> Result<usize, String> {
            fs::write(path, "a".repeat(200_000)).unwrap();
            let app = App::<()>::new().compression(false);
            let client = app.with(static_files(path.parent().unwrap())).test_client();
            let body = client.get("/app.js").send().await.0.into_body();
            let mut chunks = body.into_bytes_stream();
            let mut received = chunks.next().await.unwrap().unwrap().len();
            fs::write(path, rewritten).unwrap();
            while let Some(chunk) = chunks.next().await {
                received += chunk.map_err(|err| err.to_string())?.len();
            }
            Ok(received)
        }

        async fn produce() -> Report {
            let dir = temp_dir("rewritten");
            let rest_of_the_body = body_after(&dir.join("app.js"), "b".repeat(200_000)).await;
            let shortened_body = body_after(&dir.join("app.js"), "b".repeat(70_000)).await;

            let css = dir.join("app.css");
            fs::write(&css, "a { color: #111 }").unwrap();
            let modified = fs::metadata(&css).unwrap().modified().unwrap();
            let client = App::<()>::new().with(static_files(&dir)).test_client();
            let first = client.get("/app.css").send().await.0;
            let etag = first.header(header::ETAG).unwrap().to_owned();
            fs::write(&css, "a { color: #222 }").unwrap();
            let file = fs::File::options().write(true).open(&css).unwrap();
            file.set_modified(modified).unwrap();
            let request = client.get("/app.css").header(header::IF_NONE_MATCH, etag);
            let same_length_and_time = request.send().await.0.status().as_u16();
            let _ = fs::remove_dir_all(&dir);
            Report {
                rest_of_the_body,
                shortened_body,
                same_length_and_time,
            }
        }

        fn assert_report(
            Report {
                rest_of_the_body,
                shortened_body,
                same_length_and_time,
            }: Report,
        ) -> Result<(), String> {
            if let Ok(bytes) = rest_of_the_body {
                return Err(format!("sent {bytes} bytes of two contents as one"));
            }
            if let Ok(bytes) = shortened_body {
                return Err(format!("ended a shortened file after {bytes} bytes"));
            }
            if cfg!(unix) && same_length_and_time != 200 {
                return Err(format!("the edit went unseen: {same_length_and_time}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    #[tokio::test]
    async fn disk_hash_cache_reuses_and_invalidates_hashes() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("frosh-static-cache-{unique}"));
        fs::create_dir_all(&dir).unwrap();

        let v1 = "frosh-static-chunk-".repeat(2500);
        let file_path = dir.join("bundle.js");
        fs::write(&file_path, &v1).unwrap();
        let expected_v1 = format!("\"{}\"", content_hash(v1.as_bytes()));

        let client = App::<()>::new()
            .compression(false)
            .with(static_files(&dir))
            .test_client();

        let r1 = client.get("/bundle.js").send().await;
        r1.assert_status_is_ok();
        r1.assert_header(header::ETAG, &expected_v1);
        r1.assert_text(&v1).await;

        let r2 = client
            .head("/bundle.js")
            .header(header::IF_NONE_MATCH, &expected_v1)
            .send()
            .await;
        r2.assert_status(StatusCode::NOT_MODIFIED);

        let v2 = format!("{v1}//updated");
        fs::write(&file_path, &v2).unwrap();
        let expected_v2 = format!("\"{}\"", content_hash(v2.as_bytes()));
        assert_ne!(expected_v1, expected_v2);

        let r3 = client.get("/bundle.js").send().await;
        r3.assert_status_is_ok();
        r3.assert_header(header::ETAG, &expected_v2);
        r3.assert_text(&v2).await;

        let _ = fs::remove_dir_all(&dir);
    }

    // [spec:frosh:req:assets.hashed-names/test]
    #[tokio::test]
    async fn only_names_with_their_hash_are_immutable() -> Result<(), String> {
        const CONTENT: &[u8] = b"export const answer = 42;";

        struct Report {
            pinned: Vec<(String, String)>,
            unpinned: Vec<(String, String)>,
        }

        async fn cache_control(
            client: &TestClient<BoxEndpoint<'static>>,
            path: &str,
            header: (&str, &str),
        ) -> (String, String) {
            let res = client.get(path).header(header.0, header.1).send().await;
            let value = res.0.headers().get(header::CACHE_CONTROL);
            let value = value.map_or("none", |v| v.to_str().unwrap()).to_owned();
            (format!("{} {path} {header:?}", res.0.status()), value)
        }

        async fn produce() -> Report {
            let hash = content_hash(CONTENT);
            let other = content_hash(b"something else");
            let hashed = format!("app.{hash}.js");
            let mislabelled = format!("app.{other}.js");
            let dir = temp_dir("hashed-names");
            fs::write(dir.join(&hashed), CONTENT).unwrap();
            let encoded = encode(ContentEncoding::Brotli, CONTENT);
            fs::write(dir.join(format!("{hashed}.br")), encoded).unwrap();
            fs::write(dir.join(&mislabelled), CONTENT).unwrap();
            fs::write(dir.join("app.js"), CONTENT).unwrap();
            fs::write(dir.join(format!("LICENSE.{hash}")), CONTENT).unwrap();
            #[cfg(unix)]
            std::os::unix::fs::symlink(dir.join(&hashed), dir.join("latest.js")).unwrap();

            let disk = App::<()>::new().with(static_files(&dir)).test_client();
            let embedded = App::<()>::new()
                .with(static_files_embedded(
                    EmbeddedAssets::default()
                        .insert(hashed.as_str(), CONTENT)
                        .insert(format!("{hashed}.br"), encoded)
                        .insert(mislabelled.as_str(), CONTENT)
                        .insert("app.js", CONTENT)
                        .insert(format!("LICENSE.{hash}"), CONTENT),
                ))
                .test_client();

            let none = ("x-none", "");
            let mut pinned = Vec::new();
            let mut unpinned = Vec::new();
            for client in [&disk, &embedded] {
                for (path, header) in [
                    (format!("/{hashed}"), none),
                    (format!("/{hashed}"), ("accept-encoding", "br")),
                    (format!("/{hashed}"), ("if-none-match", "*")),
                    (format!("/LICENSE.{hash}"), none),
                    (format!("/app.js?__frosh={hash}"), none),
                ] {
                    pinned.push(cache_control(client, &path, header).await);
                }
                for path in [
                    format!("/{mislabelled}"),
                    format!("/{mislabelled}?__frosh={other}"),
                    format!("/app.js?v={hash}"),
                    format!("/app.js?__frosh={other}"),
                    "/app.js".to_owned(),
                    "/latest.js".to_owned(),
                ] {
                    unpinned.push(cache_control(client, &path, none).await);
                }
            }
            fs::write(dir.join(&hashed), "rewritten in place").unwrap();
            unpinned.push(cache_control(&disk, &format!("/{hashed}"), none).await);
            let _ = fs::remove_dir_all(&dir);
            Report { pinned, unpinned }
        }

        fn assert_report(Report { pinned, unpinned }: Report) -> Result<(), String> {
            for (request, cache_control) in pinned {
                if cache_control != "public, max-age=31536000, immutable" {
                    return Err(format!("{request} must be immutable: {cache_control}"));
                }
            }
            for (request, cache_control) in unpinned {
                if cache_control != "none" {
                    return Err(format!("{request} must revalidate: {cache_control}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    #[tokio::test]
    async fn media_fonts_and_documents_keep_their_type() -> Result<(), String> {
        struct Report {
            served: Vec<(&'static str, &'static str, String)>,
        }

        async fn produce() -> Report {
            let expected = [
                ("clip.mp4", "video/mp4"),
                ("clip.webm", "video/webm"),
                ("clip.mov", "video/quicktime"),
                ("clip.ogv", "video/ogg"),
                ("song.mp3", "audio/mpeg"),
                ("song.m4a", "audio/mp4"),
                ("song.wav", "audio/wav"),
                ("song.ogg", "audio/ogg"),
                ("song.flac", "audio/flac"),
                ("captions.vtt", "text/vtt; charset=utf-8"),
                ("font.ttf", "font/ttf"),
                ("font.otf", "font/otf"),
                ("font.eot", "application/vnd.ms-fontobject"),
                ("paper.PDF", "application/pdf"),
                ("table.csv", "text/csv; charset=utf-8"),
                ("site.webmanifest", "application/manifest+json"),
                ("feed.rss", "application/rss+xml; charset=utf-8"),
                ("feed.atom", "application/atom+xml; charset=utf-8"),
                ("data.unknown", "application/octet-stream"),
            ];
            let dir = temp_dir("mime");
            let mut embedded = EmbeddedAssets::default();
            for (name, _) in expected {
                fs::write(dir.join(name), "content").unwrap();
                embedded = embedded.insert(name, b"content");
            }
            let disk = App::<()>::new().with(static_files(&dir)).test_client();
            let embedded = App::<()>::new()
                .with(static_files_embedded(embedded))
                .test_client();
            let mut served = Vec::new();
            for client in [&disk, &embedded] {
                for (name, content_type) in expected {
                    let res = client.get(format!("/{name}")).send().await.0;
                    let actual = res.content_type().unwrap_or_default().to_owned();
                    served.push((name, content_type, actual));
                }
            }
            let _ = fs::remove_dir_all(&dir);
            Report { served }
        }

        fn assert_report(Report { served }: Report) -> Result<(), String> {
            for (name, expected, actual) in served {
                if actual != expected {
                    return Err(format!("{name} must be {expected}, got {actual}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    #[tokio::test]
    async fn static_assets_emit_nosniff_header() -> Result<(), String> {
        struct Report {
            headers: Vec<Option<String>>,
        }

        async fn produce() -> Report {
            let dir = temp_dir("nosniff");
            fs::write(dir.join("icon.svg"), "<svg/>").unwrap();
            let embedded = EmbeddedAssets::default().insert("/icon.svg", b"<svg/>");
            let mut headers = Vec::new();
            for middleware in [static_files(&dir), static_files_embedded(embedded)] {
                let client = App::<()>::new().with(middleware).test_client();
                let response = client.get("/icon.svg").send().await.0;
                let header = response.header(header::X_CONTENT_TYPE_OPTIONS);
                headers.push(header.map(str::to_owned));
            }
            let _ = fs::remove_dir_all(&dir);
            Report { headers }
        }

        fn assert_report(Report { headers }: Report) -> Result<(), String> {
            if headers.iter().any(|h| h.as_deref() != Some("nosniff")) {
                return Err(format!("expected nosniff twice, got {headers:?}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
