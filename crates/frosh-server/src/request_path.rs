//! One spelling for each request path. Middleware compares `ctx.url().path()`
//! as text, so a path that a route takes for `/admin/users` and middleware does
//! not is a way around its checks.

use std::borrow::Cow;
use std::fmt::Write;

use poem::Request;
use poem::http::Uri;
use poem::http::uri::PathAndQuery;

use crate::route_name::MountPoint;

fn is_unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"-._~".contains(&byte)
}

pub(crate) fn is_path_byte(byte: u8) -> bool {
    is_unreserved(byte) || b"/!$&'()*+,;=:@".contains(&byte)
}

/// The byte that an escape at the start of `bytes` stands for.
fn escaped_byte(bytes: &[u8]) -> Option<u8> {
    let [b'%', high, low, ..] = bytes else {
        return None;
    };
    let digit = |byte: u8| char::from(byte).to_digit(16);
    u8::try_from(digit(*high)? * 16 + digit(*low)?).ok()
}

/// Escapes what RFC 3986 wants escaped, in upper case, and nothing else. An
/// escaped delimiter stays as it is: `%2F` and `/` are different paths.
pub(crate) fn normalized(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    let mut rest = path.as_bytes();
    while let [byte, tail @ ..] = rest {
        let escaped = escaped_byte(rest);
        rest = if escaped.is_some() { &rest[3..] } else { tail };
        match escaped {
            Some(byte) if is_unreserved(byte) => out.push(char::from(byte)),
            None if is_path_byte(*byte) => out.push(char::from(*byte)),
            _ => {
                let _ = write!(out, "%{:02X}", escaped.unwrap_or(*byte));
            }
        }
    }
    out
}

// [spec:frosh:req:routing.path-matching+1]
pub(crate) fn normalize_uri(uri: &mut Uri) {
    if uri.path().bytes().all(is_path_byte) {
        return;
    }
    let mut target = normalized(uri.path());
    if let Some(query) = uri.query() {
        target.push('?');
        target.push_str(query);
    }
    if let Ok(target) = PathAndQuery::try_from(target) {
        let mut parts = uri.clone().into_parts();
        parts.path_and_query = Some(target);
        if let Ok(normalized) = Uri::from_parts(parts) {
            *uri = normalized;
        }
    }
}

/// What the browser asked for, before any prefix was taken off its path or a
/// middleware chose another route.
#[derive(Clone)]
pub(crate) struct RequestedUri(pub(crate) Uri);

impl RequestedUri {
    /// Has to come before anything changes the URI of `req`: Poem knows the
    /// original one of a received request, but not of one that a test made.
    pub(crate) fn remember(req: &mut Request) {
        if req.extensions().get::<Self>().is_none() {
            let original = Some(req.original_uri()).filter(|uri| **uri != Uri::default());
            let requested = Self(original.unwrap_or(req.uri()).clone());
            req.extensions_mut().insert(requested);
        }
    }
}

/// What follows `prefix`, which names whole segments, in `path`.
pub(crate) fn below<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
    let rest = path.strip_prefix(prefix)?;
    (rest.is_empty() || rest.starts_with('/')).then_some(rest)
}

/// Takes `prefix` off the path of a request, for what is mounted there.
pub(crate) fn enter(req: &mut Request, prefix: &str) {
    if prefix.is_empty() {
        return;
    }
    let target = req
        .uri()
        .path_and_query()
        .map_or("", |target| target.as_str());
    let Some(rest) = target.strip_prefix(prefix) else {
        return;
    };
    let slash = if rest.starts_with('/') { "" } else { "/" };
    let mut parts = req.uri().clone().into_parts();
    parts.path_and_query = PathAndQuery::try_from(format!("{slash}{rest}")).ok();
    if let Ok(uri) = Uri::from_parts(parts) {
        *req.uri_mut() = uri;
        let extensions = req.extensions_mut();
        extensions
            .get_or_insert_default::<MountPoint>()
            .0
            .push_str(prefix);
    }
}

/// `None` for a path with an empty or a dot segment. A handler that joins such
/// a path onto a directory reads another file than middleware saw named.
// [spec:frosh:req:routing.path-matching+1]
pub(crate) fn segments(path: &str) -> Option<Vec<&str>> {
    let path = path.strip_prefix('/').unwrap_or(path);
    let path = match path.strip_suffix('/') {
        Some(rest) if !rest.is_empty() => rest,
        _ => path,
    };
    if path.is_empty() {
        return Some(Vec::new());
    }
    let segments: Vec<&str> = path.split('/').collect();
    let named = segments.iter().all(|s| !matches!(*s, "" | "." | ".."));
    named.then_some(segments)
}

/// The decoded segments of `path`, or `None` unless it is the only spelling of
/// them. What is found under the names this returns has one address, so no
/// request reaches it past a middleware that compares paths.
///
/// Refused on top of what [`segments`] refuses: a trailing slash, an escape of
/// a character that needs none, one that is not UTF-8, and a segment that a
/// file system would split in two.
// [spec:frosh:req:assets.one-path]
pub(crate) fn exact_segments(path: &str) -> Option<Vec<Cow<'_, str>>> {
    if path.ends_with('/') && path != "/" {
        return None;
    }
    let exact = |raw| {
        let name = decode_segment(raw);
        let is_exact = escape_segment(&name) == raw && !name.contains(['/', '\\', '\0']);
        is_exact.then_some(name)
    };
    segments(path)?.into_iter().map(exact).collect()
}

fn escape_segment(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for byte in name.bytes() {
        if is_path_byte(byte) && byte != b'/' {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// The URL path of the file at `path`, as [`exact_segments`] wants it spelled.
pub(crate) fn escape_path(path: &str) -> String {
    let segments: Vec<String> = path.split('/').map(escape_segment).collect();
    segments.join("/")
}

pub(crate) fn decode_segment(raw: &str) -> Cow<'_, str> {
    if !raw.contains('%') {
        return Cow::Borrowed(raw);
    }
    let mut decoded = Vec::with_capacity(raw.len());
    let mut rest = raw.as_bytes();
    while let [byte, tail @ ..] = rest {
        let escaped = escaped_byte(rest);
        rest = if escaped.is_some() { &rest[3..] } else { tail };
        decoded.push(escaped.unwrap_or(*byte));
    }
    String::from_utf8(decoded).map_or(Cow::Borrowed(raw), Cow::Owned)
}

/// Every `/` in the result separates two segments of the request path, so a
/// slash inside one stays `%2F`.
pub(crate) fn decode_rest(segments: &[&str]) -> String {
    let decoded: Vec<String> = segments
        .iter()
        .map(|raw| decode_segment(raw).replace('/', "%2F"))
        .collect();
    decoded.join("/")
}

#[cfg(test)]
mod tests {
    use poem::http::StatusCode;

    use crate::{App, Context, FsRoute, FsRouter, middleware_fn};

    fn guarded_app() -> App {
        let router = ["/admin/users", "/søk", "/@me", "/a b", "/100%"]
            .into_iter()
            .fold(FsRouter::<()>::default(), |router, pattern| {
                router.route(FsRoute::new(pattern).get(move |_ctx| async move { pattern }))
            })
            .route(FsRoute::new("/:area/settings").get(|ctx| async move {
                format!("area:{}", ctx.param("area").unwrap_or_default())
            }))
            .route(FsRoute::new("/files/*path").get(|ctx| async move {
                format!("files:{}", ctx.param("path").unwrap_or_default())
            }));
        let sub_app = App::<()>::new().get("/status", |_ctx| async { "status" });
        App::<()>::new()
            .with(crate::MiddlewareGroup::new(middleware_fn(
                |ctx: Context| async move {
                    let path = ctx.url().path();
                    if path.starts_with("/admin/") || path.starts_with("/files/private/") {
                        return Err(poem::Error::from_status(StatusCode::UNAUTHORIZED));
                    }
                    ctx.next().await
                },
            )))
            .get("/admin/panel", |_ctx| async { "panel" })
            .mount_app("/admin/app", sub_app)
            .fs_routes(router)
    }

    async fn answers(paths: &[&'static str]) -> Vec<(&'static str, u16, String)> {
        let client = guarded_app().test_client();
        let mut answers = Vec::new();
        for path in paths {
            let answer = client.get(*path).send().await.0;
            let status = answer.status().as_u16();
            let body = answer.into_body().into_string().await.unwrap_or_default();
            answers.push((*path, status, body));
        }
        answers
    }

    // [spec:frosh:req:routing.path-matching+1/test]
    #[tokio::test]
    async fn no_spelling_of_a_path_avoids_middleware() -> Result<(), String> {
        struct Report {
            answers: Vec<(&'static str, u16, String)>,
        }

        async fn produce() -> Report {
            let paths = [
                "/admin/users",
                "/admin/users/",
                "/%61dmin/users",
                "/%61%64min%2Fusers",
                "/admin%2Fusers",
                "/admin%2fusers",
                "//admin/users",
                "/admin//users",
                "/./admin/users",
                "/x/%2E%2e/admin/users",
                "/%61dmin/settings",
                "/files/%70rivate/key",
                "/files//private/key",
                "/files/public/../private/key",
                "/admin/panel",
                "/%61dmin/panel",
                "/admin%2Fpanel",
                "/%61dmin/app/status",
            ];
            Report {
                answers: answers(&paths).await,
            }
        }

        fn assert_report(Report { answers }: Report) -> Result<(), String> {
            let reached = answers
                .iter()
                .find(|(_, status, _)| ![401, 404].contains(status));
            match reached {
                Some(route) => Err(format!("a route answered past the middleware: {route:?}")),
                None => Ok(()),
            }
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:routing.path-matching+1/test]
    #[tokio::test]
    async fn escapes_reach_the_route_they_name() -> Result<(), String> {
        struct Report {
            answers: Vec<(&'static str, u16, String)>,
        }

        async fn produce() -> Report {
            let paths = [
                "/s%C3%B8k",
                "/s%c3%b8k",
                "/søk",
                "/s%C3%B8k/",
                "/@me",
                "/a%20b",
                "/100%25",
                "/s%C3%A1mi/settings",
                "/a%2Fb/settings",
                "/files/a%20b/%C3%B8",
                "/files/private%2Fkey",
                "/%40me",
            ];
            Report {
                answers: answers(&paths).await,
            }
        }

        fn assert_report(Report { answers }: Report) -> Result<(), String> {
            let expected = [
                "/søk",
                "/søk",
                "/søk",
                "/søk",
                "/@me",
                "/a b",
                "/100%",
                "area:sámi",
                "area:a/b",
                "files:a b/ø",
                "files:private%2Fkey",
            ];
            for ((path, status, body), expected) in answers.iter().zip(expected) {
                if *status != 200 || body != expected {
                    return Err(format!("{path}: expected {expected:?}: {status} {body:?}"));
                }
            }
            match answers.last() {
                Some((_, 404, _)) => Ok(()),
                other => Err(format!("an escaped delimiter is another path: {other:?}")),
            }
        }

        assert_report(produce().await)
    }
}
