use std::sync::Arc;

use poem::http::{HeaderMap, HeaderName, HeaderValue, Method, header};
use poem::{Request, Response};

use crate::context::{BoxFuture, Context, Middleware, RouteResult};

const DEFAULT_METHODS: [Method; 6] = [
    Method::GET,
    Method::HEAD,
    Method::POST,
    Method::PUT,
    Method::PATCH,
    Method::DELETE,
];
const DEFAULT_MAX_AGE_SECS: i32 = 86_400;

/// Which other sites may read this app's responses: none, until
/// [`allow_origin`](Self::allow_origin) names one.
#[derive(Clone, Debug, Default)]
pub struct CorsConfig {
    origins: Vec<String>,
    allow_headers: Option<Vec<String>>,
    allow_methods: Option<Vec<Method>>,
    expose_headers: Vec<String>,
    max_age: Option<i32>,
    credentials: bool,
}

impl CorsConfig {
    /// An origin as a browser sends it, such as `https://app.example.com`, or
    /// `*` for every site.
    pub fn allow_origin(mut self, origin: impl Into<String>) -> Self {
        self.origins.push(origin.into());
        self
    }

    /// Without this, `GET`, `HEAD`, `POST`, `PUT`, `PATCH` and `DELETE`.
    pub fn allow_methods<I: IntoIterator<Item = Method>>(mut self, methods: I) -> Self {
        self.allow_methods.get_or_insert_default().extend(methods);
        self
    }

    /// Without this, any header the browser asks for.
    pub fn allow_headers<I, H>(mut self, headers: I) -> Self
    where
        I: IntoIterator<Item = H>,
        H: Into<String>,
    {
        let allowed = self.allow_headers.get_or_insert_default();
        allowed.extend(headers.into_iter().map(Into::into));
        self
    }

    pub fn expose_headers<I, H>(mut self, headers: I) -> Self
    where
        I: IntoIterator<Item = H>,
        H: Into<String>,
    {
        self.expose_headers
            .extend(headers.into_iter().map(Into::into));
        self
    }

    pub fn max_age(mut self, secs: i32) -> Self {
        self.max_age = Some(secs);
        self
    }

    pub fn allow_credentials(mut self, allow: bool) -> Self {
        self.credentials = allow;
        self
    }
}

/// Headers an error carries to whatever response answers it.
#[derive(Clone, Default)]
pub(crate) struct ErrorHeaders(HeaderMap);

impl ErrorHeaders {
    pub(crate) fn add_to(&self, response: &mut Response) {
        for (name, value) in &self.0 {
            if name == header::VARY {
                response.headers_mut().append(name, value.clone());
            } else {
                response.headers_mut().insert(name, value.clone());
            }
        }
    }
}

struct CorsPolicy {
    any_origin: bool,
    origins: Vec<String>,
    methods: HeaderValue,
    /// `None` admits whatever a preflight asks for.
    request_headers: Option<HeaderValue>,
    exposed_headers: HeaderValue,
    max_age: HeaderValue,
    credentials: bool,
}

impl CorsPolicy {
    /// The value of `Access-Control-Allow-Origin` for a request, if it gets one.
    fn admitted_origin(&self, req: &Request) -> Option<HeaderValue> {
        if self.any_origin {
            return Some(HeaderValue::from_static("*"));
        }
        let mut sent = req.headers().get_all(header::ORIGIN).iter();
        let origin = sent.next()?;
        let admitted = sent.next().is_none() && self.origins.iter().any(|listed| origin == listed);
        admitted.then(|| origin.clone())
    }

    fn preflight_response(&self, req: &Request, origin: HeaderValue) -> Response {
        let mut response = Response::default();
        let headers = response.headers_mut();
        headers.insert(header::ACCESS_CONTROL_MAX_AGE, self.max_age.clone());
        insert_list(headers, header::ACCESS_CONTROL_ALLOW_METHODS, &self.methods);
        if let Some(names) = &self.request_headers {
            insert_list(headers, header::ACCESS_CONTROL_ALLOW_HEADERS, names);
        } else {
            for names in req
                .headers()
                .get_all(header::ACCESS_CONTROL_REQUEST_HEADERS)
            {
                headers.append(header::ACCESS_CONTROL_ALLOW_HEADERS, names.clone());
            }
            headers.append(header::VARY, header::ACCESS_CONTROL_REQUEST_HEADERS.into());
        }
        self.mark(headers, Some(origin));
        response
    }

    fn mark(&self, headers: &mut HeaderMap, origin: Option<HeaderValue>) {
        // Also when the request has no `Origin`: a cache may hand this response
        // to one that has.
        if !self.any_origin && !self.origins.is_empty() {
            headers.append(header::VARY, HeaderValue::from_static("Origin"));
        }
        let Some(origin) = origin else { return };
        if headers.contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN) {
            return;
        }
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        if self.credentials {
            let allow = HeaderValue::from_static("true");
            headers.insert(header::ACCESS_CONTROL_ALLOW_CREDENTIALS, allow);
        }
        let exposed = header::ACCESS_CONTROL_EXPOSE_HEADERS;
        insert_list(headers, exposed, &self.exposed_headers);
    }
}

fn insert_list(headers: &mut HeaderMap, name: HeaderName, list: &HeaderValue) {
    if !list.is_empty() {
        headers.insert(name, list.clone());
    }
}

fn is_preflight(req: &Request) -> bool {
    req.method() == Method::OPTIONS
        && req.headers().contains_key(header::ORIGIN)
        && req
            .headers()
            .contains_key(header::ACCESS_CONTROL_REQUEST_METHOD)
}

pub struct CorsMiddleware {
    policy: Arc<CorsPolicy>,
}

// [spec:frosh:req:security.cors+1]
impl<S: Clone + Send + Sync + 'static> Middleware<S> for CorsMiddleware {
    fn call(&self, ctx: Context<S>) -> BoxFuture<'static, RouteResult> {
        let policy = Arc::clone(&self.policy);
        Box::pin(async move {
            let admitted = policy.admitted_origin(ctx.req());
            if is_preflight(ctx.req())
                && let Some(origin) = &admitted
            {
                return Ok(policy.preflight_response(ctx.req(), origin.clone()));
            }
            match ctx.next().await {
                Ok(mut response) => {
                    policy.mark(response.headers_mut(), admitted);
                    Ok(response)
                }
                Err(mut err) => {
                    let mut headers = err.data::<ErrorHeaders>().cloned().unwrap_or_default();
                    policy.mark(&mut headers.0, admitted);
                    err.set_data(headers);
                    Err(err)
                }
            }
        })
    }
}

/// Answers an error that `not_found` and `on_error` left alone. A page on an
/// admitted origin can read its status only with the headers `cors` set aside.
pub(crate) fn answer_cors_error(err: poem::Error) -> RouteResult {
    let Some(set_aside) = err.data::<ErrorHeaders>().cloned() else {
        return Err(err);
    };
    let mut response = err.into_response();
    set_aside.add_to(&mut response);
    Ok(response)
}

/// Whether a browser can send this as `Origin`. An entry it cannot send, such as
/// one with a path, a default port or a `*.` pattern, would never match.
fn is_sendable_origin(origin: &str) -> bool {
    let Some((scheme, authority)) = origin.split_once("://") else {
        return origin == "null";
    };
    let sendable = |c: char| c.is_ascii_graphic() && !c.is_ascii_uppercase();
    let default_port = match scheme {
        "https" => authority.ends_with(":443"),
        "http" => authority.ends_with(":80"),
        _ => false,
    };
    !scheme.is_empty()
        && !authority.is_empty()
        && !default_port
        && origin.chars().all(sendable)
        && !authority.contains(['/', '?', '#', '@', '*', ','])
}

/// A list of header names or methods, both of which are tokens.
#[track_caller]
fn token_list(tokens: &[&str]) -> HeaderValue {
    for token in tokens {
        let valid = HeaderName::from_bytes(token.as_bytes()).is_ok();
        assert!(valid, "cors: `{token}` is not a header name");
    }
    HeaderValue::from_str(&tokens.join(", ")).expect("tokens are ASCII")
}

/// # Panics
///
/// If the configuration allows credentials without naming the sites that may
/// send them, or holds an origin or a header name that can never match.
// [spec:frosh:req:security.cors+1]
#[track_caller]
pub fn cors(config: CorsConfig) -> CorsMiddleware {
    let any_origin = config.origins.iter().any(|origin| origin == "*");
    for origin in &config.origins {
        assert!(
            origin == "*" || is_sendable_origin(origin),
            "cors: no browser sends `{origin}` as its origin; write it like https://app.example.com",
        );
    }
    let names_sites = !config.origins.is_empty()
        && !any_origin
        && !config.origins.iter().any(|origin| origin == "null");
    assert!(
        names_sites || !config.credentials,
        "cors: allow_credentials(true) needs allow_origin(..) for each trusted site; \
         `*` and `null` stand for any site",
    );
    let methods = config.allow_methods.unwrap_or(DEFAULT_METHODS.to_vec());
    let methods: Vec<&str> = methods.iter().map(Method::as_str).collect();
    let request_headers = config.allow_headers.as_ref().map(|names| {
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        token_list(&names)
    });
    let exposed_headers: Vec<&str> = config.expose_headers.iter().map(String::as_str).collect();
    CorsMiddleware {
        policy: Arc::new(CorsPolicy {
            methods: token_list(&methods),
            request_headers,
            exposed_headers: token_list(&exposed_headers),
            max_age: config.max_age.unwrap_or(DEFAULT_MAX_AGE_SECS).into(),
            credentials: config.credentials,
            any_origin,
            origins: config.origins,
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use poem::Endpoint;
    use poem::http::request::Builder;
    use poem::http::{HeaderName, Method, Request, StatusCode, header};

    use crate::security::received_request;
    use crate::{App, CorsConfig, HttpError, cors, static_files};

    const SITE: &str = "https://app.example.com";

    struct Answer {
        status: u16,
        body: String,
        headers: Vec<(HeaderName, String)>,
    }

    impl Answer {
        fn get(&self, name: HeaderName) -> String {
            let values = self.headers.iter().filter(|(key, _)| *key == name);
            let values: Vec<&str> = values.map(|(_, value)| value.as_str()).collect();
            values.join(", ")
        }

        /// Status, body, `Access-Control-Allow-Origin` and `Vary`.
        fn summary(&self) -> String {
            let origin = self.get(header::ACCESS_CONTROL_ALLOW_ORIGIN);
            let vary = self.get(header::VARY);
            format!("{} {} | {origin} | {vary}", self.status, self.body)
        }
    }

    async fn ask(app: App<()>, head: Builder) -> Answer {
        let request = received_request(head, None, ());
        let app = app.compression(false).into_endpoint();
        let mut response = app.get_response(request).await;
        let body = response.take_body().into_vec().await.unwrap();
        let body = String::from_utf8_lossy(&body).into_owned();
        let headers = response.headers().iter();
        Answer {
            status: response.status().as_u16(),
            body,
            headers: headers
                .map(|(name, value)| (name.clone(), value.to_str().unwrap().to_owned()))
                .collect(),
        }
    }

    /// Label, expected and actual value of each case of a test.
    struct Report {
        cases: Vec<(&'static str, &'static str, String)>,
    }

    fn assert_report(Report { cases }: Report) -> Result<(), String> {
        for (label, expected, got) in cases {
            if got != expected {
                return Err(format!("{label}: expected `{expected}`, got `{got}`"));
            }
        }
        Ok(())
    }

    // [spec:frosh:req:security.cors+1/test]
    #[tokio::test]
    async fn cors_marks_listed_origins_and_refuses_none() -> Result<(), String> {
        async fn produce() -> Report {
            let app = |config| {
                App::<()>::new()
                    .with(cors(config))
                    .post("/contact", |_ctx| async { "saved" })
            };
            let listed = || {
                CorsConfig::default()
                    .allow_origin(SITE)
                    .expose_headers(["x-total"])
                    .allow_credentials(true)
            };
            let post = || Request::post("/contact").header("host", "api.example.com");
            let from = |origin| post().header("origin", origin);

            let mut cases = Vec::new();
            let plain = "200 saved |  | Origin";
            for (label, head) in [
                ("the app's own page", from("https://api.example.com")),
                ("an unlisted site", from("https://evil.example")),
                ("no origin", post()),
                ("null", from("null")),
                (
                    "bytes that are not UTF-8",
                    post().header("origin", &b"\xffhttps://app"[..]),
                ),
                (
                    "a longer host",
                    from("https://app.example.com.evil.example"),
                ),
                ("another port", from("https://app.example.com:8443")),
                ("another scheme", from("http://app.example.com")),
                (
                    "two origins",
                    from(SITE).header("origin", "https://evil.example"),
                ),
            ] {
                cases.push((label, plain, ask(app(listed()), head).await.summary()));
            }
            let site = ask(app(listed()), from(SITE)).await;
            cases.push((
                "the listed site",
                "200 saved | https://app.example.com | Origin",
                site.summary(),
            ));
            for (label, expected, config) in [
                (
                    "any site",
                    "200 saved | * | ",
                    CorsConfig::default().allow_origin("*"),
                ),
                (
                    "no configured site",
                    "200 saved |  | ",
                    CorsConfig::default(),
                ),
            ] {
                let answer = ask(app(config), from("https://other.example")).await;
                cases.push((label, expected, answer.summary()));
            }
            let credentials = site.get(header::ACCESS_CONTROL_ALLOW_CREDENTIALS);
            cases.push(("credentials", "true", credentials));
            let exposed = site.get(header::ACCESS_CONTROL_EXPOSE_HEADERS);
            cases.push(("exposed headers", "x-total", exposed));
            Report { cases }
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:security.cors+1/test]
    #[tokio::test]
    async fn cors_answers_preflights_of_admitted_origins() -> Result<(), String> {
        async fn produce() -> Report {
            let app = |config| {
                App::<()>::new()
                    .with(cors(config))
                    .get("/data", |_ctx| async { "data" })
            };
            let options = |origin| {
                Request::builder()
                    .method(Method::OPTIONS)
                    .uri("/data")
                    .header("origin", origin)
            };
            let preflight = |origin| {
                options(origin)
                    .header("access-control-request-method", "PUT")
                    .header("access-control-request-headers", "x-custom,x-other")
            };
            let config = || {
                CorsConfig::default()
                    .allow_origin(SITE)
                    .allow_methods([Method::GET, Method::PUT])
                    .allow_headers(["X-Custom", "content-type"])
                    .max_age(600)
            };
            let listed = ask(app(config()), preflight(SITE)).await;
            let unlisted = ask(app(config()), preflight("https://evil.example")).await;
            let plain_options = ask(app(config()), options(SITE)).await;
            let anyone = CorsConfig::default().allow_origin("*");
            let anyone = ask(app(anyone), preflight("https://a.example")).await;
            let unconfigured = ask(app(CorsConfig::default()), preflight(SITE)).await;

            let methods = header::ACCESS_CONTROL_ALLOW_METHODS;
            let names = header::ACCESS_CONTROL_ALLOW_HEADERS;
            let cases = vec![
                (
                    "listed",
                    "200  | https://app.example.com | Origin",
                    listed.summary(),
                ),
                ("methods", "GET, PUT", listed.get(methods.clone())),
                (
                    "headers",
                    "X-Custom, content-type",
                    listed.get(names.clone()),
                ),
                ("max age", "600", listed.get(header::ACCESS_CONTROL_MAX_AGE)),
                ("unlisted", "405  |  | Origin", unlisted.summary()),
                ("unlisted methods", "", unlisted.get(methods.clone())),
                (
                    "OPTIONS that is no preflight",
                    "405  | https://app.example.com | Origin",
                    plain_options.summary(),
                ),
                (
                    "anyone",
                    "200  | * | access-control-request-headers",
                    anyone.summary(),
                ),
                (
                    "default methods",
                    "GET, HEAD, POST, PUT, PATCH, DELETE",
                    anyone.get(methods),
                ),
                ("requested headers", "x-custom,x-other", anyone.get(names)),
                ("unconfigured", "405  |  | ", unconfigured.summary()),
            ];
            Report { cases }
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:security.cors+1/test]
    #[tokio::test]
    async fn cors_keeps_error_pages_and_vary() -> Result<(), String> {
        async fn produce() -> Report {
            let app = || {
                let failing = |_ctx| async {
                    Err::<&str, poem::Error>(HttpError::internal("password is hunter2").into())
                };
                App::<()>::new()
                    .with(cors(CorsConfig::default().allow_origin(SITE)))
                    .get("/boom", failing)
            };
            let with_pages = || {
                app()
                    .not_found(|_ctx| async { (StatusCode::NOT_FOUND, "custom 404") })
                    .on_error(|_ctx, err| async move { (err.status(), "custom 500") })
            };
            let get = |path| Request::get(path).header("origin", SITE);
            let status_and_body = |answer: Answer| format!("{} {}", answer.status, answer.body);

            let dir = std::env::temp_dir().join(format!("frosh-cors-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("app.js"), "plain").unwrap();
            let mut encoded = Vec::new();
            brotli::CompressorWriter::new(&mut encoded, 4096, 9, 18)
                .write_all(b"plain")
                .unwrap();
            std::fs::write(dir.join("app.js.br"), encoded).unwrap();
            let assets = App::<()>::new()
                .with(cors(CorsConfig::default().allow_origin(SITE)))
                .with(static_files(&dir));
            let asset = ask(assets, get("/app.js").header("accept-encoding", "br")).await;
            std::fs::remove_dir_all(&dir).unwrap();

            let own_choice = app().get("/open", |_ctx| async {
                poem::Response::builder()
                    .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
                    .body("open")
            });
            Report {
                cases: vec![
                    (
                        "not_found page",
                        "404 custom 404",
                        status_and_body(ask(with_pages(), get("/nope")).await),
                    ),
                    (
                        "on_error page",
                        "500 custom 500",
                        status_and_body(ask(with_pages(), get("/boom")).await),
                    ),
                    (
                        "error without a page",
                        "404 not found | https://app.example.com | Origin",
                        ask(app(), get("/nope")).await.summary(),
                    ),
                    (
                        "precompressed file",
                        "br",
                        asset.get(header::CONTENT_ENCODING),
                    ),
                    (
                        "its Vary",
                        "Accept-Encoding, Origin",
                        asset.get(header::VARY),
                    ),
                    (
                        "a handler's own header",
                        "200 open | * | Origin",
                        ask(own_choice, get("/open")).await.summary(),
                    ),
                ],
            }
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:security.cors+1/test]
    #[test]
    fn cors_refuses_unusable_configurations() -> Result<(), String> {
        fn produce() -> Report {
            let config = CorsConfig::default;
            let credentials = || config().allow_credentials(true);
            let cases = [
                ("credentials, no site", "refused", credentials()),
                (
                    "credentials, any site",
                    "refused",
                    credentials().allow_origin("*"),
                ),
                (
                    "credentials, any site beside a named one",
                    "refused",
                    credentials().allow_origin(SITE).allow_origin("*"),
                ),
                (
                    "credentials, null",
                    "refused",
                    credentials().allow_origin("null"),
                ),
                (
                    "credentials, a named site",
                    "built",
                    credentials().allow_origin(SITE),
                ),
                (
                    "two header names in one",
                    "refused",
                    config().allow_headers(["x-a, x-b"]),
                ),
                (
                    "a header name with a space",
                    "refused",
                    config().expose_headers(["x a"]),
                ),
                (
                    "a path",
                    "refused",
                    config().allow_origin("https://app.example.com/"),
                ),
                (
                    "no scheme",
                    "refused",
                    config().allow_origin("app.example.com"),
                ),
                (
                    "a pattern",
                    "refused",
                    config().allow_origin("https://*.example.com"),
                ),
                (
                    "upper case",
                    "refused",
                    config().allow_origin("https://App.example.com"),
                ),
                (
                    "a line break",
                    "refused",
                    config().allow_origin("https://a.example\n"),
                ),
                (
                    "a default port",
                    "refused",
                    config().allow_origin("https://app.example.com:443"),
                ),
                (
                    "a port",
                    "built",
                    config().allow_origin("http://localhost:5173"),
                ),
                (
                    "an app scheme",
                    "built",
                    config().allow_origin("tauri://localhost"),
                ),
            ];
            let outcome = |config| match std::panic::catch_unwind(|| cors(config)) {
                Ok(_) => "built".to_owned(),
                Err(_) => "refused".to_owned(),
            };
            Report {
                cases: cases
                    .into_iter()
                    .map(|(label, expected, config)| (label, expected, outcome(config)))
                    .collect(),
            }
        }

        assert_report(produce())
    }
}
