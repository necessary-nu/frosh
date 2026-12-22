use std::sync::Arc;

use poem::Response;
use poem::http::{HeaderValue, Method, StatusCode, header};

use crate::context::{BoxFuture, Context, Middleware, RouteResult};
use crate::security::{constant_time_eq, random_hex};

#[derive(Clone, Debug)]
pub struct CsrfToken(pub String);

#[derive(Clone, Debug)]
pub struct CsrfConfig {
    pub allowed_origins: Vec<String>,
    pub cookie_name: String,
    pub header_name: String,
    pub require_token: bool,
}

impl Default for CsrfConfig {
    fn default() -> Self {
        Self {
            allowed_origins: Vec::new(),
            cookie_name: "_frosh_csrf".to_owned(),
            header_name: "x-csrf-token".to_owned(),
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
    matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    )
}

fn is_websocket_upgrade(req: &poem::Request) -> bool {
    req.headers()
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
}

pub struct CsrfMiddleware {
    config: Arc<CsrfConfig>,
}

// [spec:frosh:req:security.csrf]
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

            let (token, created, had_existing) = match existing_cookie {
                Some(tok) if !tok.is_empty() => (tok, false, true),
                _ => (random_hex(16), true, false),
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
                    let submitted = ctx
                        .req()
                        .headers()
                        .get(&config.header_name)
                        .and_then(|v| v.to_str().ok());
                    let valid = had_existing
                        && submitted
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
    use poem::http::{StatusCode, header};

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
}
