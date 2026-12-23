use std::sync::Arc;

use poem::http::{HeaderValue, Method, StatusCode, header};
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

fn read_cookie(header_val: &str, name: &str) -> Option<String> {
    for part in header_val.split(';') {
        if let Some((k, v)) = part.trim().split_once('=')
            && k.trim() == name
        {
            return Some(v.trim().to_owned());
        }
    }
    None
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct CsrfOriginVerified;

pub(crate) fn origin_matches_host(origin: &str, host: &str, request_scheme: &str) -> bool {
    let (origin_scheme, without_scheme) = if let Some(rest) = origin.strip_prefix("https://") {
        ("https", rest)
    } else if let Some(rest) = origin.strip_prefix("http://") {
        ("http", rest)
    } else {
        return false;
    };
    if request_scheme.eq_ignore_ascii_case("https") && origin_scheme != "https" {
        return false;
    }
    let authority = without_scheme.split('/').next().unwrap_or("");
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

/// Whether a cookie holds what this middleware puts there, not a value planted
/// by someone else.
fn is_issued_token(value: &str) -> bool {
    value.len() == TOKEN_BYTES * 2
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

async fn submitted_token(req: &mut Request, config: &CsrfConfig) -> Option<String> {
    match req.headers().get(&config.header_name) {
        Some(value) => value.to_str().ok().map(ToOwned::to_owned),
        None => form_field(req, &config.field_name).await,
    }
}

pub struct CsrfMiddleware {
    config: Arc<CsrfConfig>,
}

// [spec:frosh:req:security.csrf+1]
impl<S: Clone + Send + Sync + 'static> Middleware<S> for CsrfMiddleware {
    fn call(&self, mut ctx: Context<S>) -> BoxFuture<'static, RouteResult> {
        let config = Arc::clone(&self.config);
        Box::pin(async move {
            let has_cookie = ctx.req().headers().get(header::COOKIE).is_some();
            let existing_cookie = ctx
                .req()
                .headers()
                .get(header::COOKIE)
                .and_then(|v| v.to_str().ok())
                .and_then(|raw| read_cookie(raw, &config.cookie_name));

            let (token, created) = match existing_cookie {
                Some(token) if is_issued_token(&token) => (token, false),
                // An outer app's `csrf` sets its cookie last, so its token is the
                // one a first visitor keeps.
                _ => match ctx.req().extensions().get::<CsrfToken>() {
                    Some(outer) => (outer.0.clone(), true),
                    None => (random_hex(TOKEN_BYTES), true),
                },
            };

            let ws_upgrade = is_websocket_upgrade(ctx.req());
            if is_state_changing(ctx.req().method()) || ws_upgrade {
                let request_scheme = ctx.info().scheme.as_str();
                let origin = ctx
                    .req()
                    .headers()
                    .get(header::ORIGIN)
                    .and_then(|v| v.to_str().ok());
                let referer = ctx
                    .req()
                    .headers()
                    .get(header::REFERER)
                    .and_then(|v| v.to_str().ok());
                let sec_fetch_site = ctx
                    .req()
                    .headers()
                    .get("sec-fetch-site")
                    .and_then(|v| v.to_str().ok());
                let host = ctx
                    .req()
                    .headers()
                    .get(header::HOST)
                    .and_then(|v| v.to_str().ok());

                let origin_allowed = origin.is_some_and(|o| {
                    config.allowed_origins.iter().any(|a| a == o)
                        || host.is_some_and(|h| origin_matches_host(o, h, request_scheme))
                });
                let referer_allowed = referer.is_some_and(|r| {
                    config.allowed_origins.iter().any(|a| {
                        r == a
                            || r.strip_prefix(a.as_str())
                                .is_some_and(|rest| rest.starts_with('/'))
                    }) || host.is_some_and(|h| origin_matches_host(r, h, request_scheme))
                });

                if let Some(sfs) = sec_fetch_site
                    && !matches!(sfs, "same-origin" | "none")
                    && !origin_allowed
                {
                    return Ok(Response::builder()
                        .status(StatusCode::FORBIDDEN)
                        .body("CSRF check failed"));
                }

                if origin.is_some() && !origin_allowed {
                    return Ok(Response::builder()
                        .status(StatusCode::FORBIDDEN)
                        .body("CSRF origin mismatch"));
                }

                if origin.is_none() && referer.is_some() && !referer_allowed {
                    return Ok(Response::builder()
                        .status(StatusCode::FORBIDDEN)
                        .body("CSRF referer mismatch"));
                }

                if !ws_upgrade
                    && origin.is_none()
                    && referer.is_none()
                    && !matches!(sec_fetch_site, Some("same-origin" | "none"))
                    && has_cookie
                {
                    return Ok(Response::builder()
                        .status(StatusCode::FORBIDDEN)
                        .body("CSRF missing origin"));
                }

                if ws_upgrade && origin_allowed {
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
            if let Some(val) = set_cookie_header {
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
    use poem::http::{Request, StatusCode, header};
    use poem::{Body, Endpoint};

    use crate::security::received_request;
    use crate::{App, CsrfConfig, csrf};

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

    // [spec:frosh:req:security.csrf+1/test]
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

    // [spec:frosh:req:security.csrf+1/test]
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

    // [spec:frosh:req:security.csrf+1/test]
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
}
