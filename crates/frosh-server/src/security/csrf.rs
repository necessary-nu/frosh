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

fn origin_matches_host(origin: &str, host: &str) -> bool {
    let without_scheme = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"))
        .unwrap_or(origin);
    without_scheme.eq_ignore_ascii_case(host)
}

fn is_state_changing(method: &Method) -> bool {
    matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    )
}

pub struct CsrfMiddleware {
    config: Arc<CsrfConfig>,
}

// [spec:frosh:req:security.csrf]
impl<S: Clone + Send + Sync + 'static> Middleware<S> for CsrfMiddleware {
    fn call(&self, mut ctx: Context<S>) -> BoxFuture<'static, RouteResult> {
        let config = Arc::clone(&self.config);
        Box::pin(async move {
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

            if is_state_changing(ctx.req().method()) {
                let origin = ctx
                    .req()
                    .headers()
                    .get(header::ORIGIN)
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
                        || host.is_some_and(|h| origin_matches_host(o, h))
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

                if config.require_token {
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
                let cookie = format!(
                    "{name}={token}; Path=/; HttpOnly; SameSite=Lax",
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
