use std::sync::Arc;

use poem::Response;
use poem::http::{StatusCode, header};

use crate::context::{BoxFuture, Context, Middleware, RouteResult};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrailingSlash {
    Always,
    Never,
}

pub struct TrailingSlashesMiddleware {
    mode: TrailingSlash,
    status: StatusCode,
    skip_files: bool,
    excluded_prefixes: Arc<[String]>,
}

impl TrailingSlashesMiddleware {
    pub fn with_status(mut self, status: StatusCode) -> Self {
        self.status = status;
        self
    }

    // [spec:frosh:req:app.trailing-slashes]
    pub fn skip_files(mut self, skip: bool) -> Self {
        self.skip_files = skip;
        self
    }

    // [spec:frosh:req:app.trailing-slashes]
    pub fn exclude_prefix(mut self, prefix: impl Into<String>) -> Self {
        let mut prefixes = self.excluded_prefixes.to_vec();
        prefixes.push(prefix.into());
        self.excluded_prefixes = Arc::from(prefixes);
        self
    }
}

fn is_file_path(path: &str) -> bool {
    let trimmed = path.trim_end_matches('/');
    trimmed
        .rsplit('/')
        .next()
        .is_some_and(|seg| !seg.is_empty() && seg.contains('.'))
}

fn matches_excluded_prefix(path: &str, prefixes: &[String]) -> bool {
    prefixes.iter().any(|prefix| {
        let norm = prefix.trim_end_matches('/');
        if norm.is_empty() {
            return false;
        }
        path == norm
            || path
                .strip_prefix(norm)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

// [spec:frosh:req:security.trailing-slashes]
// [spec:frosh:req:app.trailing-slashes]
impl<S: Clone + Send + Sync + 'static> Middleware<S> for TrailingSlashesMiddleware {
    fn call(&self, ctx: Context<S>) -> BoxFuture<'static, RouteResult> {
        let mode = self.mode;
        let status = self.status;
        let skip_files = self.skip_files;
        let excluded_prefixes = Arc::clone(&self.excluded_prefixes);
        Box::pin(async move {
            let uri = ctx.url();
            let path = uri.path();
            if path != "/"
                && !path.starts_with("//")
                && !path.starts_with("/\\")
                && !(skip_files && is_file_path(path))
                && !matches_excluded_prefix(path, &excluded_prefixes)
            {
                let target_path = match mode {
                    TrailingSlash::Always if !path.ends_with('/') => Some(format!("{path}/")),
                    TrailingSlash::Never if path.ends_with('/') => {
                        let trimmed = path.trim_end_matches('/');
                        Some(if trimmed.is_empty() {
                            "/".to_owned()
                        } else {
                            trimmed.to_owned()
                        })
                    }
                    _ => None,
                };

                if let Some(new_path) = target_path
                    && !new_path.starts_with("//")
                    && !new_path.starts_with("/\\")
                {
                    let location = match uri.query() {
                        Some(q) => format!("{new_path}?{q}"),
                        None => new_path,
                    };
                    return Ok(Response::builder()
                        .status(status)
                        .header(header::LOCATION, location)
                        .finish());
                }
            }
            ctx.next().await
        })
    }
}

pub fn trailing_slashes(mode: TrailingSlash) -> TrailingSlashesMiddleware {
    TrailingSlashesMiddleware {
        mode,
        status: StatusCode::PERMANENT_REDIRECT,
        skip_files: true,
        excluded_prefixes: Arc::from([]),
    }
}

#[cfg(test)]
mod tests {
    use poem::http::header;

    use crate::{App, TrailingSlash, trailing_slashes};

    #[test]
    fn trailing_slashes_blocks_protocol_relative_redirects() -> Result<(), String> {
        struct Report {
            always_double_slash_loc: Option<String>,
            never_double_slash_loc: Option<String>,
            normal_always_loc: Option<String>,
        }

        fn produce() -> Report {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                let always = App::<()>::new()
                    .with(trailing_slashes(TrailingSlash::Always))
                    .get("/about/", |_ctx| async { "about" })
                    .test_client();
                let never = App::<()>::new()
                    .with(trailing_slashes(TrailingSlash::Never))
                    .get("/about", |_ctx| async { "about" })
                    .test_client();

                let loc = |res: poem::test::TestResponse| {
                    res.0
                        .headers()
                        .get(header::LOCATION)
                        .and_then(|v| v.to_str().ok())
                        .map(ToOwned::to_owned)
                };

                Report {
                    always_double_slash_loc: loc(always.get("//evil.example").send().await),
                    never_double_slash_loc: loc(never.get("//evil.example/").send().await),
                    normal_always_loc: loc(always.get("/about").send().await),
                }
            })
        }

        fn assert_report(
            Report {
                always_double_slash_loc,
                never_double_slash_loc,
                normal_always_loc,
            }: Report,
        ) -> Result<(), String> {
            if always_double_slash_loc.is_some() {
                return Err(format!(
                    "Always mode must not redirect //host, got {always_double_slash_loc:?}"
                ));
            }
            if never_double_slash_loc.is_some() {
                return Err(format!(
                    "Never mode must not redirect //host/, got {never_double_slash_loc:?}"
                ));
            }
            if normal_always_loc.as_deref() != Some("/about/") {
                return Err(format!(
                    "expected /about/ redirect, got {normal_always_loc:?}"
                ));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
