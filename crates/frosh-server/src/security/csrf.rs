use std::sync::Arc;

use poem::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use poem::{Request, Response};

use crate::context::{BoxFuture, Context, Middleware, RouteResult};
use crate::security::form_field::form_field;
use crate::security::{constant_time_eq, random_hex};

const TOKEN_BYTES: usize = 16;

#[derive(Clone, Debug)]
pub struct CsrfToken(pub String);

#[derive(Clone, Debug)]
pub struct CsrfConfig {
    pub allowed_origins: Vec<String>,
    pub cookie_name: String,
    pub header_name: String,
    /// The form field read for the token when the header is absent. `CsrfInput`
    /// uses the default name unless it is given another.
    pub field_name: String,
    pub require_token: bool,
}

impl Default for CsrfConfig {
    fn default() -> Self {
        Self {
            allowed_origins: Vec::new(),
            cookie_name: "_frosh_csrf".to_owned(),
            header_name: "x-csrf-token".to_owned(),
            field_name: "_frosh_csrf".to_owned(),
            require_token: false,
        }
    }
}

impl CsrfConfig {
    pub fn allow_origin(mut self, origin: impl Into<String>) -> Self {
        self.allowed_origins.push(origin.into());
        self
    }

    pub fn require_token(mut self, require: bool) -> Self {
        self.require_token = require;
        self
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct CsrfOriginVerified;

pub(crate) struct UnreadableHeader;

/// A header as text. One that is repeated or not ASCII is an error: it must not
/// pass for a header that is absent, as it is from clients other than browsers.
pub(crate) fn single_value<'a>(
    headers: &'a HeaderMap,
    name: &str,
) -> Result<Option<&'a str>, UnreadableHeader> {
    let mut lines = headers.get_all(name).iter();
    let Some(value) = lines.next() else {
        return Ok(None);
    };
    match (value.to_str(), lines.next()) {
        (Ok(value), None) => Ok(Some(value)),
        _ => Err(UnreadableHeader),
    }
}

/// Whether an `Origin` or `Referer` names the site its request was sent to. HTTP/2
/// puts that site in the URI and sends no `Host`.
pub(crate) fn is_own_origin(req: &Request, origin: &str, request_scheme: &str) -> bool {
    // The original URI keeps its authority when middleware rewrites the path.
    let target = req.original_uri().authority().or(req.uri().authority());
    let host = match target {
        Some(authority) => Some(authority.as_str()),
        None => single_value(req.headers(), "host").ok().flatten(),
    };
    host.is_some_and(|host| origin_matches_host(origin, host, request_scheme))
}

fn origin_matches_host(origin: &str, host: &str, request_scheme: &str) -> bool {
    let (origin_scheme, without_scheme, default_port) =
        if let Some(rest) = origin.strip_prefix("https://") {
            ("https", rest, ":443")
        } else if let Some(rest) = origin.strip_prefix("http://") {
            ("http", rest, ":80")
        } else {
            return false;
        };
    if request_scheme.eq_ignore_ascii_case("https") && origin_scheme != "https" {
        return false;
    }
    let authority = without_scheme.split('/').next().unwrap_or("");
    // Browsers leave the default port out; some proxies add it to `Host`.
    let host = host.strip_suffix(default_port).unwrap_or(host);
    !authority.is_empty() && authority.eq_ignore_ascii_case(host)
}

fn is_state_changing(method: &Method) -> bool {
    !matches!(
        *method,
        Method::GET | Method::HEAD | Method::OPTIONS | Method::TRACE
    )
}

fn is_websocket_upgrade(req: &Request) -> bool {
    req.method() == Method::GET
        && req
            .headers()
            .get(header::UPGRADE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
}

fn is_issued(value: &str) -> bool {
    let is_digit = |b| matches!(b, b'0'..=b'9' | b'a'..=b'f');
    value.len() == TOKEN_BYTES * 2 && value.bytes().all(is_digit)
}

/// The token cookie. Every `Cookie` line is read, because an HTTP/2 client may
/// send one per cookie. A value of another form was not issued here and is
/// passed over.
fn issued_token(headers: &HeaderMap, cookie_name: &str) -> Option<String> {
    headers.get_all(header::COOKIE).iter().find_map(|line| {
        let line = String::from_utf8_lossy(line.as_bytes());
        let mut values = line
            .split(';')
            .filter_map(|pair| pair.split_once('='))
            .filter(|(name, _)| name.trim() == cookie_name)
            .map(|(_, value)| value.trim());
        values.find(|value| is_issued(value)).map(ToOwned::to_owned)
    })
}

/// Whether a request names a trusted `Origin`, or why it may come from another
/// site. Without any of the headers judged, only a request that brings no cookie
/// is safe to take for a client other than a browser.
fn judge_source(
    req: &Request,
    scheme: &str,
    config: &CsrfConfig,
    ws_upgrade: bool,
) -> Result<bool, &'static str> {
    let headers = req.headers();
    let (Ok(origin), Ok(referer), Ok(fetch_site)) = (
        single_value(headers, "origin"),
        single_value(headers, "referer"),
        single_value(headers, "sec-fetch-site"),
    ) else {
        return Err("CSRF check failed");
    };
    let is_trusted = |url: &str| {
        config.allowed_origins.iter().any(|allowed| {
            url.strip_prefix(allowed.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        }) || is_own_origin(req, url, scheme)
    };
    let trusted_origin = origin.is_some_and(is_trusted);
    let from_own_page = matches!(fetch_site, Some("same-origin" | "none"));
    if fetch_site.is_some() && !from_own_page && !trusted_origin {
        return Err("CSRF check failed");
    }
    match (origin, referer) {
        (Some(_), _) if !trusted_origin => Err("CSRF origin mismatch"),
        (None, Some(referer)) if !is_trusted(referer) => Err("CSRF referer mismatch"),
        (None, None) if !ws_upgrade && !from_own_page && headers.contains_key(header::COOKIE) => {
            Err("CSRF missing origin")
        }
        _ => Ok(trusted_origin),
    }
}

async fn submitted_token(req: &mut Request, config: &CsrfConfig) -> Option<String> {
    match req.headers().get(&config.header_name) {
        Some(value) => value.to_str().ok().map(ToOwned::to_owned),
        None => form_field(req, &config.field_name).await,
    }
}

/// Whether shared caches are told to keep a response. They would keep its
/// `Set-Cookie` too, and give one visitor's token to all.
fn is_for_shared_caches(headers: &HeaderMap) -> bool {
    let lines = headers.get_all(header::CACHE_CONTROL).iter();
    lines
        .filter_map(|line| line.to_str().ok())
        .flat_map(|line| line.split(','))
        .map(|directive| directive.split('=').next().unwrap_or_default().trim())
        .any(|name| name.eq_ignore_ascii_case("public") || name.eq_ignore_ascii_case("s-maxage"))
}

pub struct CsrfMiddleware {
    config: Arc<CsrfConfig>,
}

// [spec:frosh:req:security.csrf+3]
impl<S: Clone + Send + Sync + 'static> Middleware<S> for CsrfMiddleware {
    fn call(&self, mut ctx: Context<S>) -> BoxFuture<'static, RouteResult> {
        let config = Arc::clone(&self.config);
        Box::pin(async move {
            let (token, created) = match issued_token(ctx.req().headers(), &config.cookie_name) {
                Some(token) => (token, false),
                // An outer app's `csrf` sets its cookie last, so its token is the
                // one a first visitor keeps.
                None => match ctx.req().extensions().get::<CsrfToken>() {
                    Some(outer) => (outer.0.clone(), true),
                    None => (random_hex(TOKEN_BYTES), true),
                },
            };

            let ws_upgrade = is_websocket_upgrade(ctx.req());
            if is_state_changing(ctx.req().method()) || ws_upgrade {
                let scheme = ctx.info().scheme.as_str();
                let trusted_origin = match judge_source(ctx.req(), scheme, &config, ws_upgrade) {
                    Ok(trusted) => trusted,
                    Err(reason) => {
                        return Ok(Response::builder()
                            .status(StatusCode::FORBIDDEN)
                            .body(reason));
                    }
                };

                if ws_upgrade && trusted_origin {
                    ctx.req_mut().extensions_mut().insert(CsrfOriginVerified);
                }

                if !ws_upgrade && config.require_token {
                    let valid = !created
                        && submitted_token(ctx.req_mut(), &config)
                            .await
                            .is_some_and(|s| constant_time_eq(token.as_bytes(), s.as_bytes()));
                    if !valid {
                        return Ok(Response::builder()
                            .status(StatusCode::FORBIDDEN)
                            .body("CSRF token invalid"));
                    }
                }
            }

            let set_cookie_header = if created {
                let secure_attr = if ctx.info().scheme.eq_ignore_ascii_case("https") {
                    "; Secure"
                } else {
                    ""
                };
                let cookie = format!(
                    "{name}={token}; Path=/; HttpOnly; SameSite=Lax{secure_attr}",
                    name = config.cookie_name
                );
                HeaderValue::from_str(&cookie).ok()
            } else {
                None
            };
            ctx.req_mut().extensions_mut().insert(CsrfToken(token));

            let mut resp = ctx.next().await?;
            if let Some(val) = set_cookie_header
                && !is_for_shared_caches(resp.headers())
            {
                resp.headers_mut().append(header::SET_COOKIE, val);
            }
            Ok(resp)
        })
    }
}

pub fn csrf(config: CsrfConfig) -> CsrfMiddleware {
    CsrfMiddleware {
        config: Arc::new(config),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use futures_util::{StreamExt, stream};
    use poem::http::{HeaderValue, Request, StatusCode, header};
    use poem::{Body, Endpoint};

    use crate::security::received_request;
    use crate::{App, CsrfConfig, content_hash, csrf, static_files};

    #[test]
    fn csrf_enforces_scheme_referer_secure_and_missing_origin() -> Result<(), String> {
        struct Report {
            downgrade_match: bool,
            ws_detected: bool,
            cookie_no_origin_status: u16,
            bad_referer_status: u16,
            scheme_downgrade_status: u16,
            https_cookie_has_secure: bool,
        }

        fn produce() -> Report {
            let downgrade_match =
                super::origin_matches_host("http://app.example", "app.example", "https");
            let ws_req = poem::Request::builder()
                .header(header::UPGRADE, "websocket")
                .finish();
            let ws_detected = super::is_websocket_upgrade(&ws_req);

            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                let client = App::<()>::new()
                    .trust_proxy(true)
                    .with(csrf(CsrfConfig::default()))
                    .get("/form", |_ctx| async { "ok" })
                    .post("/submit", |_ctx| async { "saved" })
                    .test_client();

                let cookie_no_origin_status = client
                    .post("/submit")
                    .header(header::COOKIE, "session=abc")
                    .header(header::HOST, "app.example")
                    .send()
                    .await
                    .0
                    .status()
                    .as_u16();

                let bad_referer_status = client
                    .post("/submit")
                    .header(header::REFERER, "https://evil.example/form")
                    .header(header::HOST, "app.example")
                    .send()
                    .await
                    .0
                    .status()
                    .as_u16();

                let scheme_downgrade_status = client
                    .post("/submit")
                    .header("x-forwarded-proto", "https")
                    .header(header::ORIGIN, "http://app.example")
                    .header(header::HOST, "app.example")
                    .send()
                    .await
                    .0
                    .status()
                    .as_u16();

                let https_get = client
                    .get("/form")
                    .header("x-forwarded-proto", "https")
                    .send()
                    .await;
                let https_cookie_has_secure = https_get
                    .0
                    .headers()
                    .get(header::SET_COOKIE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v.contains("; Secure"));

                Report {
                    downgrade_match,
                    ws_detected,
                    cookie_no_origin_status,
                    bad_referer_status,
                    scheme_downgrade_status,
                    https_cookie_has_secure,
                }
            })
        }

        fn assert_report(
            Report {
                downgrade_match,
                ws_detected,
                cookie_no_origin_status,
                bad_referer_status,
                scheme_downgrade_status,
                https_cookie_has_secure,
            }: Report,
        ) -> Result<(), String> {
            if downgrade_match {
                return Err("http origin must not match https server scheme".to_owned());
            }
            if !ws_detected {
                return Err("expected websocket upgrade detection".to_owned());
            }
            if cookie_no_origin_status != StatusCode::FORBIDDEN.as_u16() {
                return Err(format!(
                    "cookie POST without origin must be 403, got {cookie_no_origin_status}"
                ));
            }
            if bad_referer_status != StatusCode::FORBIDDEN.as_u16() {
                return Err(format!(
                    "cross-origin Referer POST must be 403, got {bad_referer_status}"
                ));
            }
            if scheme_downgrade_status != StatusCode::FORBIDDEN.as_u16() {
                return Err(format!(
                    "http origin against https POST must be 403, got {scheme_downgrade_status}"
                ));
            }
            if !https_cookie_has_secure {
                return Err("CSRF cookie on HTTPS must include Secure attribute".to_owned());
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:security.csrf+3/test]
    #[tokio::test]
    async fn csrf_accepts_the_token_from_a_form() -> Result<(), String> {
        const TOKEN: &str = "0123456789abcdef0123456789abcdef";
        const URLENCODED: &str = "application/x-www-form-urlencoded";
        const MULTIPART: &str = "multipart/form-data; boundary=\"XyZ\"";

        struct Report {
            echoes: Vec<(&'static str, String, String)>,
            refusals: Vec<(&'static str, u16)>,
            endless_upload: String,
        }

        async fn submit(handler: fn() -> App<()>, content_type: &str, body: Body) -> (u16, String) {
            let head = Request::post("/submit")
                .header(header::HOST, "app.example")
                .header(header::ORIGIN, "https://app.example")
                .header(header::COOKIE, format!("_frosh_csrf={TOKEN}"))
                .header(header::CONTENT_TYPE, content_type);
            let request = received_request(head, None, body);
            let response = handler().into_endpoint().get_response(request).await;
            let status = response.status().as_u16();
            (status, response.into_body().into_string().await.unwrap())
        }

        fn app() -> App<()> {
            App::new().with(csrf(CsrfConfig::default().require_token(true)))
        }

        fn echo() -> App<()> {
            app().post("/submit", |mut ctx| async move {
                ctx.req_mut().take_body().into_string().await.unwrap()
            })
        }

        fn ignore_body() -> App<()> {
            app().post("/submit", |_ctx| async { "accepted" })
        }

        async fn produce() -> Report {
            let part = |name: &str, value: &str| {
                format!(
                    "--XyZ\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
                )
            };
            let field = format!("_frosh_csrf={TOKEN}");
            let accepted = [
                ("urlencoded", URLENCODED, format!("a=1&{field}&b=x+y%26")),
                (
                    "content type parameters",
                    "Application/X-WWW-Form-Urlencoded; charset=UTF-8",
                    field.clone(),
                ),
                (
                    "multipart",
                    MULTIPART,
                    part("a", "1") + &part("_frosh_csrf", TOKEN) + &part("b", "2") + "--XyZ--\r\n",
                ),
            ];
            let refused = [
                ("wrong token", URLENCODED, "_frosh_csrf=fedcba98".to_owned()),
                ("no token", URLENCODED, "a=1".to_owned()),
                ("another field", URLENCODED, format!("x{field}")),
                (
                    "another multipart field",
                    MULTIPART,
                    part("a", TOKEN) + "--XyZ--\r\n",
                ),
                (
                    "no boundary",
                    "multipart/form-data",
                    part("_frosh_csrf", TOKEN),
                ),
                ("not a form", "text/plain", field.clone()),
                (
                    "token too far in",
                    URLENCODED,
                    format!("a={}&{field}", "x".repeat(1024 * 1024)),
                ),
            ];

            let mut echoes = Vec::new();
            for (label, content_type, body) in accepted {
                // Two-byte chunks: the token has to be found across them.
                let chunks: Vec<_> = body.as_bytes().chunks(2).map(<[u8]>::to_vec).collect();
                let chunks = stream::iter(chunks.into_iter().map(Ok::<_, std::io::Error>));
                let (status, echoed) =
                    submit(echo, content_type, Body::from_bytes_stream(chunks)).await;
                echoes.push((label, format!("200 {body}"), format!("{status} {echoed}")));
            }
            let mut refusals = Vec::new();
            for (label, content_type, body) in refused {
                refusals.push((label, submit(echo, content_type, body.into()).await.0));
            }

            let start = part("_frosh_csrf", TOKEN)
                + "--XyZ\r\nContent-Disposition: form-data; name=\"file\"; filename=\"f\"\r\n\r\n"
                + &"x".repeat(1024 * 1024);
            let endless = stream::iter([Ok::<_, std::io::Error>(start)]).chain(stream::pending());
            let upload = submit(ignore_body, MULTIPART, Body::from_bytes_stream(endless));
            let endless_upload = tokio::time::timeout(Duration::from_secs(20), upload).await;
            Report {
                echoes,
                refusals,
                endless_upload: endless_upload.map_or("no answer".to_owned(), |(_, body)| body),
            }
        }

        fn assert_report(
            Report {
                echoes,
                refusals,
                endless_upload,
            }: Report,
        ) -> Result<(), String> {
            for (label, expected, got) in echoes {
                if got != expected {
                    return Err(format!("{label}: expected {expected:?}, got {got:?}"));
                }
            }
            for (label, status) in refusals {
                if status != StatusCode::FORBIDDEN.as_u16() {
                    return Err(format!("{label}: expected 403, got {status}"));
                }
            }
            if endless_upload != "accepted" {
                return Err(format!(
                    "the rest of an upload must not be awaited: {endless_upload}"
                ));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:security.csrf+3/test]
    #[tokio::test]
    async fn csrf_exempts_only_safe_methods_and_handshakes() -> Result<(), String> {
        struct Report {
            cases: Vec<(&'static str, u16, u16)>,
        }

        async fn produce() -> Report {
            let app = |require_token| {
                App::<()>::new()
                    .with(csrf(CsrfConfig::default().require_token(require_token)))
                    .all("/", |_ctx| async { "served" })
            };
            let from_origin = |method: &str| {
                Request::builder()
                    .method(method)
                    .uri("/")
                    .header(header::HOST, "app.example")
                    .header(header::ORIGIN, "https://app.example")
            };
            let handshake = |method| from_origin(method).header(header::UPGRADE, "websocket");
            let with_cookie = |method: &str, value: &str| {
                from_origin(method)
                    .header(header::COOKIE, format!("_frosh_csrf={value}"))
                    .header("x-csrf-token", value)
            };
            let no_origin = Request::post("/")
                .header(header::UPGRADE, "websocket")
                .header(header::COOKIE, "session=abc");

            let mut cases = Vec::new();
            for (label, expected, require_token, head) in [
                ("GET handshake", 200, true, handshake("GET")),
                ("POST with Upgrade", 403, true, handshake("POST")),
                ("POST with Upgrade, no origin", 403, false, no_origin),
                ("OPTIONS", 200, true, from_origin("OPTIONS")),
                ("PATCH", 403, true, from_origin("PATCH")),
                ("PROPFIND", 403, true, from_origin("PROPFIND")),
                (
                    "issued token",
                    200,
                    true,
                    with_cookie("POST", &"0f".repeat(16)),
                ),
                ("short token", 403, true, with_cookie("POST", "a")),
                ("empty token", 403, true, with_cookie("POST", "")),
                (
                    "upper-case token",
                    403,
                    true,
                    with_cookie("POST", &"0F".repeat(16)),
                ),
            ] {
                let request = received_request(head, None, ());
                let response = app(require_token)
                    .into_endpoint()
                    .get_response(request)
                    .await;
                cases.push((label, expected, response.status().as_u16()));
            }
            Report { cases }
        }

        fn assert_report(Report { cases }: Report) -> Result<(), String> {
            for (label, expected, status) in cases {
                if status != expected {
                    return Err(format!("{label}: expected {expected}, got {status}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:security.csrf+3/test]
    #[tokio::test]
    async fn nested_csrf_agrees_on_a_first_visitors_token() -> Result<(), String> {
        struct Report {
            shown: String,
            cookies: Vec<String>,
        }

        async fn produce() -> Report {
            let guarded = App::<()>::new()
                .with(csrf(CsrfConfig::default().require_token(true)))
                .get("/form", |ctx| async move {
                    ctx.csrf_token().unwrap_or_default().to_owned()
                });
            let app = App::<()>::new()
                .with(csrf(CsrfConfig::default()))
                .mount_app("/admin", guarded)
                .into_endpoint();
            let visit = received_request(Request::get("/admin/form"), None, ());
            let mut response = app.get_response(visit).await;
            let shown = response.take_body().into_string().await.unwrap();
            let cookies = response.headers().get_all(header::SET_COOKIE).iter();
            Report {
                shown,
                cookies: cookies
                    .map(|cookie| cookie.to_str().unwrap().to_owned())
                    .collect(),
            }
        }

        fn assert_report(Report { shown, cookies }: Report) -> Result<(), String> {
            let expected = format!("_frosh_csrf={shown};");
            if cookies.is_empty() || !cookies.iter().all(|cookie| cookie.starts_with(&expected)) {
                return Err(format!(
                    "the page shows {shown}, the cookies are {cookies:?}"
                ));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:security.csrf+3/test]
    #[tokio::test]
    async fn csrf_judges_origin_by_the_request_authority() -> Result<(), String> {
        const TOKEN: &str = "0123456789abcdef0123456789abcdef";
        const BROKEN: &[u8] = b"https://app.example\xff";
        type Headers = &'static [(&'static str, &'static [u8])];

        struct Report {
            cases: Vec<(&'static str, u16, u16)>,
        }

        async fn produce() -> Report {
            let absolute = "https://app.example/submit";
            let requests: [(&str, u16, &str, Headers); 19] = [
                (
                    "HTTP/2",
                    200,
                    absolute,
                    &[("origin", b"https://app.example")],
                ),
                (
                    "HTTP/2 referer",
                    200,
                    absolute,
                    &[("referer", b"https://app.example/form")],
                ),
                (
                    "HTTP/2, other site",
                    403,
                    absolute,
                    &[("origin", b"https://evil.example")],
                ),
                (
                    "the URI outranks Host",
                    403,
                    absolute,
                    &[
                        ("host", b"evil.example"),
                        ("origin", b"https://evil.example"),
                    ],
                ),
                (
                    "split cookies",
                    200,
                    absolute,
                    &[
                        ("origin", b"https://app.example"),
                        ("cookie", b"theme=dark"),
                        ("cookie", b"_frosh_csrf=0123456789abcdef0123456789abcdef"),
                    ],
                ),
                (
                    "a cookie beside one that is not ASCII",
                    200,
                    "/submit",
                    &[
                        ("host", b"app.example"),
                        ("origin", b"https://app.example"),
                        (
                            "cookie",
                            b"name=s\xc3\xa1mi; _frosh_csrf=0123456789abcdef0123456789abcdef",
                        ),
                    ],
                ),
                (
                    "a planted cookie before the issued one",
                    200,
                    "/submit",
                    &[
                        ("host", b"app.example"),
                        ("origin", b"https://app.example"),
                        (
                            "cookie",
                            b"_frosh_csrf=x; _frosh_csrf=0123456789abcdef0123456789abcdef",
                        ),
                    ],
                ),
                (
                    "default port in Host",
                    200,
                    "/submit",
                    &[
                        ("host", b"app.example:443"),
                        ("origin", b"https://app.example"),
                    ],
                ),
                (
                    "another port in Host",
                    403,
                    "/submit",
                    &[
                        ("host", b"app.example:80"),
                        ("origin", b"https://app.example"),
                    ],
                ),
                (
                    "two hosts",
                    403,
                    "/submit",
                    &[
                        ("host", b"app.example"),
                        ("host", b"evil.example"),
                        ("origin", b"https://app.example"),
                    ],
                ),
                (
                    "userinfo",
                    403,
                    "/submit",
                    &[
                        ("host", b"app.example"),
                        ("origin", b"https://app.example@evil.example"),
                    ],
                ),
                ("null origin", 403, absolute, &[("origin", b"null")]),
                ("empty origin", 403, absolute, &[("origin", b"")]),
                ("unreadable origin", 403, absolute, &[("origin", BROKEN)]),
                ("unreadable referer", 403, absolute, &[("referer", BROKEN)]),
                (
                    "unreadable fetch site",
                    403,
                    absolute,
                    &[("sec-fetch-site", BROKEN)],
                ),
                (
                    "two origins",
                    403,
                    absolute,
                    &[
                        ("origin", b"https://app.example"),
                        ("origin", b"https://evil.example"),
                    ],
                ),
                (
                    "two fetch sites",
                    403,
                    absolute,
                    &[
                        ("sec-fetch-site", b"same-origin"),
                        ("sec-fetch-site", b"cross-site"),
                    ],
                ),
                ("no browser", 200, absolute, &[]),
            ];

            let mut cases = Vec::new();
            for (label, expected, uri, headers) in requests {
                let mut head = Request::post(uri).header("x-csrf-token", TOKEN);
                for (name, value) in headers {
                    head = head.header(*name, *value);
                }
                // Cases without cookies are about the origin alone.
                let sends_cookie = headers.iter().any(|(name, _)| *name == "cookie");
                let app = App::<()>::new()
                    .with(csrf(CsrfConfig::default().require_token(sends_cookie)))
                    .post("/submit", |_ctx| async { "saved" })
                    .into_endpoint();
                let response = app.get_response(received_request(head, None, ())).await;
                cases.push((label, expected, response.status().as_u16()));
            }
            Report { cases }
        }

        fn assert_report(Report { cases }: Report) -> Result<(), String> {
            for (label, expected, status) in cases {
                if status != expected {
                    return Err(format!("{label}: expected {expected}, got {status}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:security.csrf+3/test]
    #[tokio::test]
    async fn csrf_cookie_stays_off_shared_responses() -> Result<(), String> {
        struct Report {
            cases: Vec<(&'static str, bool, bool)>,
        }

        async fn produce() -> Report {
            let sets_cookie = async |app: App<()>, path: &str| {
                let request = received_request(Request::get(path), None, ());
                let response = app.into_endpoint().get_response(request).await;
                assert_eq!(response.status(), StatusCode::OK, "{path}");
                response.headers().contains_key(header::SET_COOKIE)
            };
            let app = || App::<()>::new().with(csrf(CsrfConfig::default()));
            let responses: [(&str, bool, &'static [&'static str]); 8] = [
                ("no Cache-Control", true, &[]),
                ("private", true, &["private, max-age=60"]),
                ("browser cache only", true, &["max-age=60"]),
                ("no-store", true, &["no-store"]),
                ("public", false, &["public, max-age=60"]),
                ("upper case", false, &["max-age=60,PUBLIC"]),
                ("second line", false, &["max-age=60", "public"]),
                ("s-maxage", false, &["max-age=0, s-maxage=60"]),
            ];
            let mut cases = Vec::new();
            for (label, expected, lines) in responses {
                let app = app().get("/", move |_ctx| async move {
                    let mut response = poem::Response::default();
                    for line in lines {
                        let value = HeaderValue::from_static(line);
                        response.headers_mut().append(header::CACHE_CONTROL, value);
                    }
                    response
                });
                cases.push((label, expected, sets_cookie(app, "/").await));
            }

            let dir = std::env::temp_dir().join(format!("frosh-csrf-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("app.js"), "shared").unwrap();
            let hashed = format!("/app.js?__frosh={}", content_hash(b"shared"));
            let asset = sets_cookie(app().with(static_files(&dir)), &hashed).await;
            std::fs::remove_dir_all(&dir).unwrap();
            cases.push(("immutable asset", false, asset));
            Report { cases }
        }

        fn assert_report(Report { cases }: Report) -> Result<(), String> {
            for (label, expected, got) in cases {
                if got != expected {
                    return Err(format!("{label}: expected a cookie {expected}, got {got}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
