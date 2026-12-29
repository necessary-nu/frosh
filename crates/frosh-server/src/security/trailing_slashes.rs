use std::sync::Arc;

use poem::Response;
use poem::http::{StatusCode, header};

use crate::context::{BoxFuture, Context, Middleware, RouteResult};
use crate::either_slash::EitherSlash;
use crate::request_path::normalized;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrailingSlash {
    Always,
    Never,
}

/// Which paths get or lose a trailing slash. As an extension of a request, that of
/// the middleware which let it through.
#[derive(Clone)]
pub(crate) struct SlashPolicy {
    mode: TrailingSlash,
    skip_files: bool,
    excluded_prefixes: Arc<[String]>,
}

enum Settled {
    /// A file, an excluded prefix or the root, whose slash counts as it was sent.
    Exempt,
    AsItIs,
    To(String),
}

impl SlashPolicy {
    fn settle(&self, path: &str) -> Settled {
        // `OPTIONS *` and `CONNECT` name no path.
        if !path.starts_with('/')
            || path == "/"
            || path.starts_with("//")
            || path.starts_with("/\\")
            || (self.skip_files && is_file_path(path))
            || matches_excluded_prefix(path, &self.excluded_prefixes)
        {
            return Settled::Exempt;
        }
        match self.mode {
            TrailingSlash::Always if !path.ends_with('/') => Settled::To(format!("{path}/")),
            TrailingSlash::Never if path.ends_with('/') => {
                let trimmed = path.trim_end_matches('/');
                Settled::To(if trimmed.is_empty() { "/" } else { trimmed }.to_owned())
            }
            _ => Settled::AsItIs,
        }
    }

    /// The URL that a request for `url` ends up at.
    pub(crate) fn settle_url(&self, url: &str) -> String {
        let (path, query) = url.split_at(url.find(['?', '#']).unwrap_or(url.len()));
        match self.settle(path) {
            Settled::To(path) => path + query,
            Settled::Exempt | Settled::AsItIs => url.to_owned(),
        }
    }
}

pub struct TrailingSlashesMiddleware {
    policy: SlashPolicy,
    status: StatusCode,
}

impl TrailingSlashesMiddleware {
    pub fn with_status(mut self, status: StatusCode) -> Self {
        self.status = status;
        self
    }

    // [spec:frosh:req:app.trailing-slashes+2]
    pub fn skip_files(mut self, skip: bool) -> Self {
        self.policy.skip_files = skip;
        self
    }

    // [spec:frosh:req:app.trailing-slashes+2]
    pub fn exclude_prefix(mut self, prefix: impl Into<String>) -> Self {
        let mut prefixes = self.policy.excluded_prefixes.to_vec();
        prefixes.push(prefix.into());
        self.policy.excluded_prefixes = Arc::from(prefixes);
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
// [spec:frosh:req:app.trailing-slashes+2]
impl<S: Clone + Send + Sync + 'static> Middleware<S> for TrailingSlashesMiddleware {
    fn call(&self, mut ctx: Context<S>) -> BoxFuture<'static, RouteResult> {
        let status = self.status;
        let policy = self.policy.clone();
        Box::pin(async move {
            let uri = ctx.url();
            let path = uri.path();
            let settled = policy.settle(path);
            if let Settled::To(target) = &settled {
                // A mounted app sees the path without its prefix, which the browser
                // needs back.
                let full_path = normalized(ctx.req().original_uri().path());
                let prefix = full_path.strip_suffix(path).unwrap_or_default();
                let new_path = format!("{prefix}{target}");
                if !new_path.starts_with("//") && !new_path.starts_with("/\\") {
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
            let extensions = ctx.req_mut().extensions_mut();
            if matches!(settled, Settled::AsItIs) {
                extensions.insert(EitherSlash);
            }
            extensions.insert(policy);
            ctx.next().await
        })
    }
}

pub fn trailing_slashes(mode: TrailingSlash) -> TrailingSlashesMiddleware {
    TrailingSlashesMiddleware {
        policy: SlashPolicy {
            mode,
            skip_files: true,
            excluded_prefixes: Arc::from([]),
        },
        status: StatusCode::PERMANENT_REDIRECT,
    }
}

#[cfg(test)]
mod tests {
    use poem::Endpoint;
    use poem::http::header;

    use crate::security::received_request;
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

    // [spec:frosh:req:app.trailing-slashes+2/test]
    #[tokio::test]
    async fn redirects_keep_the_prefix_of_a_mount() -> Result<(), String> {
        struct Report {
            cases: Vec<(&'static str, Option<&'static str>, Option<String>)>,
        }

        async fn produce() -> Report {
            use TrailingSlash::{Always, Never};

            let slashes = |mode| {
                trailing_slashes(mode)
                    .skip_files(false)
                    .exclude_prefix("/api")
            };
            let mounted = |prefix, mode| {
                App::<()>::new().mount_app(prefix, App::<()>::new().with(slashes(mode)))
            };
            let whole = |mode| App::<()>::new().with(slashes(mode));
            let requests = [
                (
                    mounted("/admin", Never),
                    "/admin/users/?q=1",
                    Some("/admin/users?q=1"),
                ),
                (
                    mounted("/admin", Always),
                    "/admin/users",
                    Some("/admin/users/"),
                ),
                (mounted("/admin", Never), "/admin/", None),
                (mounted("/admin", Always), "/admin/api/users", None),
                (
                    mounted("/admin", Always),
                    "/admin/logo.svg",
                    Some("/admin/logo.svg/"),
                ),
                (
                    mounted("/admin", Never),
                    "/admin/%75sers/s%c3%b8k/",
                    Some("/admin/users/s%C3%B8k"),
                ),
                (mounted("/", Never), "/users/", Some("/users")),
                (mounted("/", Always), "//evil.example/users", None),
                (
                    mounted("/admin", Never).base_path("/app"),
                    "/app/admin/users/",
                    Some("/app/admin/users"),
                ),
                (
                    App::new().mount_app("/a", mounted("/b", Always)),
                    "/a/b/c",
                    Some("/a/b/c/"),
                ),
                (
                    whole(Never).base_path("/app"),
                    "/app/users/",
                    Some("/app/users"),
                ),
                (whole(Always), "/users/users", Some("/users/users/")),
                (whole(Always), "*", None),
                (whole(Always), "example.com:443", None),
            ];

            let mut cases = Vec::new();
            for (app, path, expected) in requests {
                let head = poem::http::Request::options(path);
                let request = received_request(head, None, ());
                let response = app.into_endpoint().get_response(request).await;
                let location = response.headers().get(header::LOCATION);
                let location = location.map(|v| v.to_str().unwrap().to_owned());
                cases.push((path, expected, location));
            }
            Report { cases }
        }

        fn assert_report(Report { cases }: Report) -> Result<(), String> {
            for (path, expected, location) in cases {
                if location.as_deref() != expected {
                    return Err(format!("{path}: expected {expected:?}, got {location:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
