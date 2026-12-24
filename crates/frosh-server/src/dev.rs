//! What an app does only while `frosh dev` runs it.

use std::collections::HashMap;
use std::io;
#[cfg(unix)]
use std::os::unix::process::parent_id;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{StreamExt, stream};
use poem::endpoint::BoxEndpoint;
use poem::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use poem::{Body, Endpoint, EndpointExt, Request, Response};

use crate::compression::declared_length;
use crate::fingerprint::hash_dir;
use crate::security::LazyCspNonce;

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
        if !file.is_file() {
            return None;
        }
        #[cfg(unix)]
        end_with_frosh_dev();
        Some(Self(file.into()))
    }

    fn read(&self) -> Option<String> {
        std::fs::read_to_string(&self.0).ok()
    }
}

/// Ends this process when `frosh dev` has. A signal may have ended it with no
/// chance to stop its server, which would keep the port from the next one.
// [spec:frosh:req:cli.dev-shutdown+1]
#[cfg(unix)]
fn end_with_frosh_dev() {
    static WATCH: std::sync::Once = std::sync::Once::new();
    WATCH.call_once(|| {
        let frosh_dev = parent_id();
        std::thread::spawn(move || {
            while parent_id() == frosh_dev {
                std::thread::sleep(POLL_INTERVAL);
            }
            std::process::exit(0);
        });
    });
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

const EVENTS_PATH: &str = "/_frosh/live-reload";
const SCRIPT: &str = include_str!("../../../js/live-reload.js");
const POLL_INTERVAL: Duration = Duration::from_millis(100);
const POLLS_PER_HEARTBEAT: usize = 10;

pub(crate) fn with_live_reload(
    app: BoxEndpoint<'static>,
    dev: Option<PageVersion>,
) -> BoxEndpoint<'static> {
    match dev {
        Some(version) => LiveReload { app, version }.boxed(),
        None => app,
    }
}

struct LiveReload {
    app: BoxEndpoint<'static>,
    version: PageVersion,
}

impl Endpoint for LiveReload {
    type Output = Response;

    // [spec:frosh:req:cli.live-reload]
    async fn call(&self, req: Request) -> poem::Result<Self::Output> {
        if req.uri().path() == EVENTS_PATH {
            return Ok(version_events(self.version.clone()));
        }
        if !loads_page(&req) {
            return self.app.call(req).await;
        }
        // Before the app answers, which may take in only some of the changes
        // made meanwhile.
        let version = self.version.read();
        let host = req.header(header::HOST).unwrap_or_default().to_owned();
        let response = self.app.call(req).await?;
        match version {
            Some(version) if is_whole_page(&response) => Ok(add_script(response, &version, &host)),
            _ => Ok(response),
        }
    }
}

fn version_events(version: PageVersion) -> Response {
    let events = stream::unfold((version, None), |(version, sent)| async move {
        for _ in 0..POLLS_PER_HEARTBEAT {
            if let Some(now) = version.read()
                && sent.as_ref() != Some(&now)
            {
                return Some((Ok(format!("data: {now}\n\n")), (version, Some(now))));
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
        // Only a write shows that a browser has gone, and until then its
        // connection stays open. This one is a comment to the browser.
        Some((Ok::<_, io::Error>(":\n\n".to_owned()), (version, sent)))
    });
    Response::builder()
        .content_type("text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache, no-transform")
        .body(Body::from_bytes_stream(events))
}

/// Whether the browser means to show the answer as a page, and not to swap it
/// into one or hand it to a script.
fn loads_page(req: &Request) -> bool {
    req.method() == Method::GET
        && req.header("frosh-partial").is_none()
        // Browsers leave it out for plain HTTP to anything but this machine.
        && req
            .header("sec-fetch-dest")
            .is_none_or(|dest| matches!(dest, "document" | "iframe" | "frame"))
}

fn is_whole_page(response: &Response) -> bool {
    let bodiless_or_cut = [
        StatusCode::NO_CONTENT,
        StatusCode::PARTIAL_CONTENT,
        StatusCode::NOT_MODIFIED,
    ];
    !bodiless_or_cut.contains(&response.status())
        && !response.headers().contains_key(header::CONTENT_ENCODING)
        && response
            .content_type()
            .is_some_and(|content_type| content_type.starts_with("text/html"))
}

fn add_script(mut page: Response, version: &str, host: &str) -> Response {
    let headers = page.headers_mut();
    let nonce = admit_live_reload(headers, host)
        .map(|nonce| format!(" nonce=\"{nonce}\""))
        .unwrap_or_default();
    // Inline, because the server may restart before the page can ask for more.
    let script = format!("<script data-version=\"{version}\"{nonce}>{SCRIPT}</script>");
    if let Some(length) = declared_length(headers) {
        headers.insert(
            header::CONTENT_LENGTH,
            (length + script.len() as u64).into(),
        );
    }
    let body = page.take_body();
    page.set_body(insert_script(body, script));
    page
}

/// Puts the script at the end of the head, or of the page if no chunk has the
/// head's end. A streamed page has it in the first chunk and may take long to
/// come to its own.
fn insert_script(body: Body, script: String) -> Body {
    let state = (body.into_bytes_stream().fuse(), Some(script));
    let page = stream::unfold(state, |(mut chunks, mut script)| async move {
        let mut chunk = match chunks.next().await {
            Some(Ok(chunk)) => Vec::from(chunk),
            Some(Err(err)) => return Some((Err(err), (chunks, script))),
            None => return Some((Ok(script.take()?.into_bytes()), (chunks, None))),
        };
        let head_end = chunk
            .windows(7)
            .position(|tag| tag.eq_ignore_ascii_case(b"</head>"));
        if let Some(at) = head_end
            && let Some(script) = script.take()
        {
            chunk.splice(at..at, script.into_bytes());
        }
        Some((Ok(chunk), (chunks, script)))
    });
    Body::from_bytes_stream(page)
}

const POLICY_HEADERS: [HeaderName; 2] = [
    header::CONTENT_SECURITY_POLICY,
    header::CONTENT_SECURITY_POLICY_REPORT_ONLY,
];

/// Lets live reload past the page's policies, and nothing else: a page that
/// production would block has to be blocked under `frosh dev`. Returns the
/// nonce for the script, if the page has a policy.
fn admit_live_reload(headers: &mut HeaderMap, host: &str) -> Option<String> {
    let policies: Vec<Policy> = POLICY_HEADERS
        .iter()
        .flat_map(|name| headers.get_all(name))
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(',').map(Policy::parse))
        .collect();
    if policies.is_empty() {
        return None;
    }
    let nonce = policies.iter().find_map(Policy::script_nonce);
    let nonce = nonce.unwrap_or_else(|| LazyCspNonce::default().get().to_owned());

    let admitted = |policy: &str| {
        let mut policy = Policy::parse(policy);
        policy.admit_inline_script(&format!("'nonce-{nonce}'"));
        policy.admit_connection(&format!("{host}{EVENTS_PATH}"));
        policy.write()
    };
    for name in POLICY_HEADERS {
        let values: Vec<HeaderValue> = headers.get_all(&name).iter().cloned().collect();
        headers.remove(&name);
        for value in values {
            let policies = value.to_str().ok().and_then(|policies| {
                let policies: Vec<String> = policies.split(',').map(admitted).collect();
                HeaderValue::from_str(&policies.join(", ")).ok()
            });
            headers.append(&name, policies.unwrap_or(value));
        }
    }
    Some(nonce)
}

/// A content security policy: the words of each directive, its name first.
struct Policy(Vec<Vec<String>>);

impl Policy {
    fn parse(policy: &str) -> Self {
        let directives = policy.split(';').map(|directive| {
            let words = directive.split_ascii_whitespace();
            words.map(ToOwned::to_owned).collect::<Vec<_>>()
        });
        Self(directives.filter(|words| !words.is_empty()).collect())
    }

    fn write(&self) -> String {
        let directives: Vec<String> = self.0.iter().map(|words| words.join(" ")).collect();
        directives.join("; ")
    }

    /// The first directive present decides, and the others count for nothing.
    fn governing(&self, directives: &[&str]) -> Option<usize> {
        directives.iter().find_map(|name| {
            self.0
                .iter()
                .position(|words| words[0].eq_ignore_ascii_case(name))
        })
    }

    fn governing_script(&self) -> Option<usize> {
        self.governing(&["script-src-elem", "script-src", "default-src"])
    }

    fn script_nonce(&self) -> Option<String> {
        let sources = &self.0[self.governing_script()?];
        let nonce = sources
            .iter()
            .find_map(|source| source.strip_prefix("'nonce-")?.strip_suffix('\''))?;
        let is_base64 = |b: u8| b.is_ascii_alphanumeric() || b"+/-_=".contains(&b);
        nonce.bytes().all(is_base64).then(|| nonce.to_owned())
    }

    fn admit_inline_script(&mut self, nonce: &str) {
        let Some(at) = self.governing_script() else {
            return;
        };
        let has = |prefix: &str| self.0[at].iter().any(|source| source.starts_with(prefix));
        // Any of these makes a browser ignore 'unsafe-inline', the nonce too.
        let is_strict = ["'nonce-", "'sha", "'strict-dynamic'"].into_iter().any(has);
        if !has(nonce) && (is_strict || !has("'unsafe-inline'")) {
            self.admit(at, "script-src", nonce);
        }
    }

    fn admit_connection(&mut self, url: &str) {
        if let Some(at) = self.governing(&["connect-src", "default-src"])
            && !self.0[at]
                .iter()
                .any(|source| source == "'self'" || source == "*")
        {
            self.admit(at, "connect-src", url);
        }
    }

    /// Adds `source` to the directive at `at`, or to a `name` that takes its
    /// place when that is the one all others fall back to.
    fn admit(&mut self, at: usize, name: &str, source: &str) {
        let mut words = self.0[at].clone();
        words.retain(|word| !word.eq_ignore_ascii_case("'none'"));
        words.push(source.to_owned());
        if words[0].eq_ignore_ascii_case("default-src") {
            words[0] = name.to_owned();
            self.0.push(words);
        } else {
            self.0[at] = words;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use dioxus::prelude::*;
    use futures_util::StreamExt;
    use poem::endpoint::BoxEndpoint;
    use poem::http::{StatusCode, header};
    use poem::{Endpoint, Request, Response};

    use super::{EVENTS_PATH, PageVersion, SCRIPT, with_live_reload};
    use crate::compression::CompressionEndpoint;
    use crate::{App, AssetManifest, EmbeddedAssets, content_hash};

    fn live_reload(app: App<()>, version_file: &Path) -> BoxEndpoint<'static> {
        let version = PageVersion(version_file.into());
        with_live_reload(app.compression(false).into_endpoint(), Some(version))
    }

    // [spec:frosh:req:cli.live-reload/test]
    #[tokio::test]
    async fn live_reload_joins_page_loads_only() -> Result<(), String> {
        struct Answer {
            request: (&'static str, &'static str, &'static str),
            body: String,
            declared_length: Option<usize>,
        }

        struct Report {
            answers: Vec<Answer>,
            compressed: String,
            stream_starts_with: String,
        }

        const PAGE: &str = "<html><head></head><body>Page</body></html>";

        async fn text(endpoint: &BoxEndpoint<'static>, request: Request) -> (Response, String) {
            let mut response = endpoint.call(request).await.unwrap();
            let body = response.take_body().into_string().await.unwrap();
            (response, body)
        }

        async fn produce() -> Report {
            let dir = temp_dir();
            fs::write(dir.join("static.html"), PAGE).unwrap();
            let version_file = dir.join("page-version");
            fs::write(&version_file, "7").unwrap();
            let html =
                |body: &'static str| Response::builder().content_type("text/html").body(body);
            let app = App::<()>::new()
                .app_wrapper(|inner| format!("<html><head></head><body>{inner}</body></html>"))
                .with(crate::static_files(&dir))
                .get("/page", move |_| async move { html(PAGE) })
                .get("/fragment", move |_| async move { html("<p>Fragment</p>") })
                .get("/data", |_| async { "</head>" })
                .get("/stream", |ctx| async move {
                    ctx.render_stream(|suspense| {
                        suspense.boundary(rsx! { "loading" }, std::future::pending())
                    })
                })
                .post("/page", move |_| async move { html(PAGE) });
            let endpoint = live_reload(app, &version_file);

            let mut answers = Vec::new();
            for request in [
                ("GET", "/page", ""),
                ("GET", "/page", "document"),
                ("GET", "/static.html", "iframe"),
                ("GET", "/fragment", ""),
                ("GET", "/page", "empty"),
                ("GET", "/page", "frosh-partial"),
                ("POST", "/page", "document"),
                ("GET", "/data", "document"),
            ] {
                let (method, path, kind) = request;
                let mut builder = Request::builder()
                    .method(method.parse().unwrap())
                    .uri_str(path);
                builder = match kind {
                    "" => builder,
                    "frosh-partial" => builder.header("frosh-partial", "true"),
                    dest => builder.header("sec-fetch-dest", dest),
                };
                let (response, body) = text(&endpoint, builder.finish()).await;
                let declared_length = response.header(header::CONTENT_LENGTH);
                answers.push(Answer {
                    request,
                    body,
                    declared_length: declared_length.map(|length| length.parse().unwrap()),
                });
            }

            let streamed = Request::builder().uri_str("/stream").finish();
            let mut stream = endpoint.call(streamed).await.unwrap();
            let mut chunks = stream.take_body().into_bytes_stream();
            let first = chunks.next().await.unwrap().unwrap();

            let compressing = CompressionEndpoint { inner: endpoint };
            let request = Request::builder().uri_str("/page");
            let request = request.header(header::ACCEPT_ENCODING, "gzip").finish();
            let mut response = compressing.call(request).await.unwrap();
            let gzip = response.take_body().into_bytes().await.unwrap();
            let mut compressed = String::new();
            let mut decoder = flate2::read::GzDecoder::new(&gzip[..]);
            std::io::Read::read_to_string(&mut decoder, &mut compressed).unwrap();

            let _ = fs::remove_dir_all(&dir);
            Report {
                answers,
                compressed,
                stream_starts_with: String::from_utf8(first.into()).unwrap(),
            }
        }

        fn assert_report(
            Report {
                answers,
                compressed,
                stream_starts_with,
            }: Report,
        ) -> Result<(), String> {
            if !SCRIPT.contains(EVENTS_PATH) {
                return Err("the script does not open the event stream".to_owned());
            }
            let script = format!("<script data-version=\"7\">{SCRIPT}</script>");
            let page = PAGE.replace("</head>", &format!("{script}</head>"));
            let fragment = format!("<p>Fragment</p>{script}");
            let expected = [&page, &page, &page, &fragment, PAGE, PAGE, PAGE, "</head>"];
            for (answer, expected) in answers.iter().zip(expected) {
                if answer.body != expected {
                    return Err(format!("{:?} was answered {}", answer.request, answer.body));
                }
                if answer
                    .declared_length
                    .is_some_and(|length| length != expected.len())
                {
                    return Err(format!("{:?} has the wrong length", answer.request));
                }
            }
            if compressed != page {
                return Err(format!("compressed, the page is {compressed}"));
            }
            if !stream_starts_with.contains(&format!("{script}</head>")) {
                return Err(format!("a streamed page starts {stream_starts_with}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:cli.live-reload/test]
    #[tokio::test]
    async fn live_reload_passes_strict_policies() -> Result<(), String> {
        struct Report {
            found: Vec<(String, String)>,
        }

        const CASES: [(&str, &str); 8] = [
            (
                "default-src 'self'; script-src 'nonce-{nonce}'",
                "default-src 'self'; script-src 'nonce-N'",
            ),
            (
                "default-src 'none'; script-src 'nonce-{nonce}'",
                "default-src 'none'; script-src 'nonce-N'; connect-src app.test/_frosh/live-reload",
            ),
            (
                "script-src https://cdn.test; connect-src 'none'",
                "script-src https://cdn.test 'nonce-N'; connect-src app.test/_frosh/live-reload",
            ),
            (
                "Default-Src 'self'",
                "Default-Src 'self'; script-src 'self' 'nonce-N'",
            ),
            (
                "script-src 'unsafe-inline'; Connect-Src https://api.test;",
                "script-src 'unsafe-inline'; Connect-Src https://api.test app.test/_frosh/live-reload",
            ),
            (
                "script-src 'unsafe-inline' 'sha256-x'",
                "script-src 'unsafe-inline' 'sha256-x' 'nonce-N'",
            ),
            (
                "script-src 'nonce-{nonce}', script-src 'self'",
                "script-src 'nonce-N', script-src 'self' 'nonce-N'",
            ),
            ("img-src 'none'", "img-src 'none'"),
        ];

        async fn produce() -> Report {
            let dir = temp_dir();
            let version_file = dir.join("page-version");
            fs::write(&version_file, "7").unwrap();
            let mut found = Vec::new();
            for (policy, ..) in CASES {
                let app = App::<()>::new()
                    .with(crate::csp(crate::CspConfig::new(policy)))
                    .get("/", |_| async {
                        Response::builder().content_type("text/html").body("Page")
                    });
                let request = Request::builder().header(header::HOST, "app.test").finish();
                let mut page = live_reload(app, &version_file).call(request).await.unwrap();
                let policy = page
                    .header(header::CONTENT_SECURITY_POLICY)
                    .unwrap()
                    .to_owned();
                let body = page.take_body().into_string().await.unwrap();
                let nonce = body.split("nonce=\"").nth(1);
                let nonce = nonce.and_then(|rest| rest.split('"').next());
                found.push((policy.replace(nonce.unwrap_or("no nonce"), "N"), body));
            }
            let _ = fs::remove_dir_all(&dir);
            Report { found }
        }

        fn assert_report(Report { found }: Report) -> Result<(), String> {
            for ((policy, page), (original, admitted)) in found.iter().zip(CASES) {
                if policy != admitted {
                    return Err(format!("{original} became {policy}"));
                }
                if !page.starts_with("Page<script data-version=\"7\" nonce=\"") {
                    return Err(format!("under {original} the page is {page}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:cli.live-reload/test]
    #[tokio::test]
    async fn live_reload_events_follow_the_page_version() -> Result<(), String> {
        struct Report {
            events: [String; 3],
            outside_dev: StatusCode,
        }

        async fn produce() -> Report {
            let dir = temp_dir();
            let version_file = dir.join("page-version");
            fs::write(&version_file, "7").unwrap();
            let endpoint = live_reload(App::new(), &version_file);
            let get = |path: &str| Request::builder().uri_str(path).finish();
            let mut stream = endpoint.call(get(EVENTS_PATH)).await.unwrap();
            let mut chunks = stream.take_body().into_bytes_stream();
            let mut next_event = async || {
                let event = chunks.next().await.unwrap().unwrap();
                String::from_utf8(event.into()).unwrap()
            };
            let first = next_event().await;
            fs::write(&version_file, "8").unwrap();
            let second = next_event().await;
            let heartbeat = next_event().await;
            let production = App::<()>::new().test_client();
            let _ = fs::remove_dir_all(&dir);
            Report {
                events: [first, second, heartbeat],
                outside_dev: production.get(EVENTS_PATH).send().await.0.status(),
            }
        }

        fn assert_report(
            Report {
                events,
                outside_dev,
            }: Report,
        ) -> Result<(), String> {
            if events != ["data: 7\n\n", "data: 8\n\n", ":\n\n"] {
                return Err(format!("the events are {events:?}"));
            }
            if outside_dev != StatusCode::NOT_FOUND {
                return Err(format!("outside dev the event stream is {outside_dev}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:cli.dev-shutdown+1/test]
    #[cfg(unix)]
    #[test]
    fn servers_end_with_their_frosh_dev() -> Result<(), String> {
        use std::io::{BufRead, BufReader};
        use std::process::{Command, Stdio};
        use std::sync::mpsc;
        use std::thread;
        use std::time::Duration;

        const TEST: &str = "dev::tests::servers_end_with_their_frosh_dev";
        const ROLE: &str = "FROSH_TEST_ROLE";

        struct Report {
            has_frosh_dev: bool,
            started: Option<String>,
            ended: Option<String>,
        }

        /// This test again, as another process that `produce` gives a role.
        fn in_role(role: &str) -> Command {
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args(["--exact", TEST, "--nocapture"])
                .env(ROLE, role);
            command
        }

        fn produce() -> Report {
            match std::env::var(ROLE).as_deref() {
                Ok("server") => {
                    assert!(PageVersion::from_env().is_some());
                    println!("the server is up");
                    thread::sleep(Duration::from_secs(60));
                }
                Ok("frosh dev") => {
                    in_role("server").status().unwrap();
                }
                _ => {}
            }
            let dir = temp_dir();
            let version_file = dir.join("page-version");
            fs::write(&version_file, "7").unwrap();
            let mut frosh_dev = in_role("frosh dev")
                .env(super::PAGE_VERSION_FILE_ENV, version_file)
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            // The server has it too, so it ends when both processes have.
            let mut output = BufReader::new(frosh_dev.stdout.take().unwrap()).lines();
            let (tx, rx) = mpsc::channel();
            thread::spawn(move || {
                let started = output.find(|line| line.as_ref().unwrap().contains("is up"));
                tx.send(started.unwrap().unwrap()).unwrap();
                output.for_each(drop);
                tx.send("ended".to_owned()).unwrap();
            });
            let next = || rx.recv_timeout(Duration::from_secs(20)).ok();
            let started = next();
            frosh_dev.kill().unwrap();
            frosh_dev.wait().unwrap();
            let ended = next();
            let _ = fs::remove_dir_all(&dir);
            Report {
                has_frosh_dev: PageVersion::from_env().is_some(),
                started,
                ended,
            }
        }

        fn assert_report(
            Report {
                has_frosh_dev,
                started,
                ended,
            }: Report,
        ) -> Result<(), String> {
            if has_frosh_dev {
                return Err("an app without frosh dev would end with its parent".to_owned());
            }
            started.ok_or("the server never started")?;
            ended.ok_or("the server outlived frosh dev")?;
            Ok(())
        }

        assert_report(produce())
    }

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
                    .base_path("/site")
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
                let page = client.get("/site").send().await.0;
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
                format!("/site{path}?__frosh={}", content_hash(text.as_bytes()))
            };
            let added = "/site/added.js?__frosh=e1";
            let started = format!(
                "{} {} /site/new.css {added}",
                url("/app.css", "one"),
                url("/old.css", "old")
            );
            let edited = format!(
                "{} /site/old.css {} {added}",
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
