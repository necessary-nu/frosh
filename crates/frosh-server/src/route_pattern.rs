use std::collections::HashMap;

use regex::Regex;

use crate::request_path::{decode_rest, decode_segment, normalized};

/// A pattern as `App::get` and its like take it: `:name` for one segment or the
/// end of one, `:name<regex>` or `<regex>`, and `*name` for all that is left.
pub(crate) struct RoutePattern {
    /// The pattern with its text in the spelling of request paths.
    pub(crate) source: String,
    parts: Vec<Part>,
}

enum Part {
    Text(String),
    Segment(String),
    Regex(String, Regex),
    Rest(String),
}

/// Orders patterns that match the same path: whichever is more definite where
/// the two first differ comes first.
pub(crate) type Precedence = Vec<(u8, u8)>;

impl RoutePattern {
    // [spec:frosh:req:routing.path-matching+1]
    pub(crate) fn parse(pattern: &str) -> Result<Self, String> {
        let mut pattern = format!("/{pattern}");
        while pattern.contains("//") {
            pattern = pattern.replace("//", "/");
        }
        let mut source = String::new();
        let mut parts = Vec::new();
        let mut rest = pattern.as_str();
        while !rest.is_empty() {
            let (part, after) = Part::take(rest)
                .map_err(|problem| format!("`{pattern}` is not a route pattern: {problem}"))?;
            source.push_str(match &part {
                Part::Text(text) => text,
                _ => &rest[..rest.len() - after.len()],
            });
            parts.push(part);
            rest = after;
        }
        Ok(Self { source, parts })
    }

    pub(crate) fn precedence(&self) -> Precedence {
        let mut precedence = Vec::new();
        for part in &self.parts {
            match part {
                Part::Text(text) => precedence.extend(text.bytes().map(|byte| (0, byte))),
                Part::Regex(..) => precedence.push((1, 0)),
                Part::Segment(_) => precedence.push((2, 0)),
                Part::Rest(_) => precedence.push((3, 0)),
            }
        }
        precedence
    }

    /// The path that the pattern stands for, if it is the only one.
    pub(crate) fn fixed_path(&self) -> Option<&str> {
        let is_text = |part: &Part| matches!(part, Part::Text(_));
        self.parts.iter().all(is_text).then_some(&self.source)
    }

    /// The parameters of `path`, or `None` if it does not match.
    // [spec:frosh:req:routing.path-matching+1]
    pub(crate) fn matches(&self, path: &str) -> Option<HashMap<String, String>> {
        let mut params = HashMap::new();
        let mut rest = path;
        for part in &self.parts {
            let (name, len) = match part {
                Part::Text(text) => {
                    rest = rest.strip_prefix(text.as_str())?;
                    continue;
                }
                Part::Segment(name) => {
                    let len = rest.find('/').unwrap_or(rest.len());
                    (len > 0).then_some((name, len))?
                }
                Part::Regex(name, regex) => {
                    let found = regex.find(rest).filter(|found| found.start() == 0)?;
                    (!rest.is_empty()).then_some((name, found.end()))?
                }
                Part::Rest(name) => (name, rest.len()),
            };
            let (raw, after) = rest.split_at(len);
            rest = after;
            if name.is_empty() {
                continue;
            }
            let value = match part {
                Part::Segment(_) => decode_segment(raw).into_owned(),
                // What may hold several segments keeps an escaped slash apart
                // from the ones between them.
                _ => decode_rest(&raw.split('/').collect::<Vec<_>>()),
            };
            params.insert(name.clone(), value);
        }
        rest.is_empty().then_some(params)
    }
}

impl Part {
    fn take(pattern: &str) -> Result<(Self, &str), String> {
        let until = |text: &str, stops: &[char]| text.find(stops).unwrap_or(text.len());
        if let Some(name) = pattern.strip_prefix('*') {
            return Ok((Self::Rest(name.to_owned()), ""));
        }
        let (name, after) = match pattern.strip_prefix(':') {
            Some(named) => named.split_at(until(named, &['/', '<', '*'])),
            None => ("", pattern),
        };
        if pattern.starts_with(':') && name.is_empty() {
            return Err("a parameter has no name".to_owned());
        }
        if let Some(regex) = after.strip_prefix('<') {
            let (source, after) = regex
                .split_once('>')
                .filter(|(source, _)| !source.is_empty())
                .ok_or("`<` starts a regular expression, which `>` has to close")?;
            let regex = Regex::new(source).map_err(|err| err.to_string())?;
            return Ok((Self::Regex(name.to_owned(), regex), after));
        }
        if pattern.starts_with(':') {
            return Ok((Self::Segment(name.to_owned()), after));
        }
        let (text, after) = pattern.split_at(until(pattern, &[':', '*', '<']));
        Ok((Self::Text(normalized(text)), after))
    }
}

#[cfg(test)]
mod tests {
    use dioxus::prelude::*;
    use poem::http::StatusCode;

    use crate::{App, Context, FsRoute, FsRouter};

    async fn visit(app: App<()>, paths: &[&'static str]) -> Vec<(&'static str, u16, String)> {
        let client = app.test_client();
        let mut answers = Vec::new();
        for path in paths {
            let answer = client.get(*path).send().await.0;
            let status = answer.status().as_u16();
            let body = answer.into_body().into_string().await.unwrap();
            answers.push((*path, status, body));
        }
        answers
    }

    /// Names every parameter it finds.
    async fn echo(ctx: Context<()>) -> String {
        ["path", "id", "area", "tail"]
            .into_iter()
            .filter_map(|name| Some(format!("{name}={};", ctx.param(name)?)))
            .collect()
    }

    // [spec:frosh:req:routing.path-matching+1/test]
    #[tokio::test]
    async fn registered_routes_match_what_middleware_compared() -> Result<(), String> {
        struct Report {
            answers: Vec<(&'static str, u16, String)>,
        }

        async fn produce() -> Report {
            let files = || {
                App::<()>::new()
                    .get("/files/*path", echo)
                    .get("/:area/x", echo)
            };
            let guarded = files()
                .use_middleware(|ctx| async move {
                    if ctx.url().path().starts_with("/files/private/") {
                        return Err(poem::Error::from_status(StatusCode::UNAUTHORIZED));
                    }
                    ctx.next().await
                })
                .mount_app("/sub", files());
            let paths = [
                "/files/private/key",
                "/files/%70rivate/key",
                "/files/private%2Fkey",
                "/files/private%2fkey",
                "/files//private/key",
                "/files/./private/key",
                "/files/public/../private/key",
                "/files/%2E%2e/files/private/key",
                "/files//",
                "//x",
                "/sub/files/..%2Fkey",
                "/sub/files//private/key",
                "/sub//files/key",
                "/sub/../files/key",
                "/files/public/key",
            ];
            Report {
                answers: visit(guarded, &paths).await,
            }
        }

        fn assert_report(Report { answers }: Report) -> Result<(), String> {
            for (path, status, body) in answers {
                let expected = match path {
                    "/files/private/key" | "/files/%70rivate/key" => (401, ""),
                    "/files/private%2Fkey" | "/files/private%2fkey" => (200, "path=private%2Fkey;"),
                    "/sub/files/..%2Fkey" => (200, "path=..%2Fkey;"),
                    "/files/public/key" => (200, "path=public/key;"),
                    _ => (404, "not found"),
                };
                if (status, body.as_str()) != expected {
                    return Err(format!(
                        "{path}: expected {expected:?}, got {status} {body:?}"
                    ));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:routing.path-matching+1/test]
    #[tokio::test]
    async fn registered_and_file_routes_accept_the_same_paths() -> Result<(), String> {
        const PATTERNS: [&str; 9] = [
            "/",
            "/søk",
            "/a b/[c]",
            "/100%",
            "/@me",
            "/items/:id",
            "/files/*path",
            "/:area/settings",
            "/sm%c3%b8r%2fbrød",
        ];
        const PATHS: [&str; 34] = [
            "/",
            "/s%C3%B8k",
            "/s%c3%b8k",
            "/søk",
            "/%73%C3%B8k",
            "/s%F8k",
            "/a%20b/%5Bc%5D",
            "/a%20b/[c]",
            "/a+b/[c]",
            "/100%25",
            "/100%",
            "/@me",
            "/%40me",
            "/items/7",
            "/items/a%2Fb",
            "/items/a%252Fb",
            "/items/%FF",
            "/items/100%25",
            "/items/..",
            "/items/%2E",
            "/items/..%2Fkey",
            "/items//",
            "/files/a/b",
            "/files/a%2Fb/%C3%B8",
            "/files/a%252Fb",
            "/files/%FF/a%20b",
            "/files/a//b",
            "/files/a/./b",
            "/files/a/%2e%2e/b",
            "/s%C3%A1mi/settings",
            "/a%2Fb/settings",
            "//settings",
            "/sm%C3%B8r%2Fbr%C3%B8d",
            "/smør/brød",
        ];

        struct Report {
            registered: Vec<(&'static str, u16, String)>,
            file_routes: Vec<(&'static str, u16, String)>,
        }

        async fn produce() -> Report {
            let registered = PATTERNS
                .into_iter()
                .fold(App::new(), |app, pattern| app.get(pattern, echo));
            let router = PATTERNS
                .into_iter()
                .fold(FsRouter::default(), |router, pattern| {
                    router.route(FsRoute::new(pattern).get(echo))
                });
            Report {
                registered: visit(registered, &PATHS).await,
                file_routes: visit(App::new().fs_routes(router), &PATHS).await,
            }
        }

        fn assert_report(
            Report {
                registered,
                file_routes,
            }: Report,
        ) -> Result<(), String> {
            let answered = file_routes.iter().filter(|(_, status, _)| *status == 200);
            if answered.count() < 20 {
                return Err(format!("too few paths match to compare: {file_routes:?}"));
            }
            for (registered, file_route) in registered.iter().zip(&file_routes) {
                if registered != file_route {
                    return Err(format!("{registered:?} differs from {file_route:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:routing.path-matching+1/test]
    #[tokio::test]
    async fn every_poem_pattern_binds_its_parameters() -> Result<(), String> {
        struct Report {
            answers: Vec<(&'static str, u16, String)>,
            merged: Vec<(&'static str, u16, String)>,
        }

        async fn produce() -> Report {
            let app = App::<()>::new()
                .get("/n/<\\d+>", echo)
                .get("/r/:id<\\d+>", echo)
                .get("/r/:id<\\d+>/:tail", echo)
                .get("/s/:area<[^/]+>/end", echo)
                .get("/spans/:path<[^!]+>!", echo)
                .get("/v:id/*tail", echo)
                .get("//d//:id", echo)
                .get("/all/*", echo);
            let paths = [
                "/n/42",
                "/n/x",
                "/r/42",
                "/r/x",
                "/r/ab/12",
                "/r/12/a%2Fb",
                "/s/a%2Fb%20c/end",
                "/spans/a/b%2Fc!",
                "/v2/a/b/",
                "/v2/",
                "/d/7",
                "/all/a/b",
                "/d/7/",
            ];
            let merged = App::<()>::new()
                .post("/s%C3%B8k", |_ctx| async { "posted" })
                .get("/søk", |_ctx| async { "got" });
            Report {
                answers: visit(app, &paths).await,
                merged: visit(merged, &["/søk"]).await,
            }
        }

        fn assert_report(Report { answers, merged }: Report) -> Result<(), String> {
            for (path, status, body) in answers {
                let expected = match path {
                    "/n/42" | "/all/a/b" => (200, ""),
                    "/r/42" => (200, "id=42;"),
                    "/r/12/a%2Fb" => (200, "id=12;tail=a/b;"),
                    "/s/a%2Fb%20c/end" => (200, "area=a%2Fb c;"),
                    "/spans/a/b%2Fc!" => (200, "path=a/b%2Fc;"),
                    "/v2/a/b/" => (200, "id=2;tail=a/b/;"),
                    "/v2/" => (200, "id=2;tail=;"),
                    "/d/7" => (200, "id=7;"),
                    _ => (404, "not found"),
                };
                if (status, body.as_str()) != expected {
                    return Err(format!(
                        "{path}: expected {expected:?}, got {status} {body:?}"
                    ));
                }
            }
            if merged != [("/søk", 200, "got".to_owned())] {
                return Err(format!("two spellings of one pattern collide: {merged:?}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:app.route-ownership+1/test]
    #[tokio::test]
    async fn the_most_definite_pattern_answers() -> Result<(), String> {
        struct Report {
            answers: Vec<(&'static str, u16, String)>,
            below_root: Vec<(&'static str, u16, String)>,
        }

        async fn produce() -> Report {
            let patterns = [
                "/*rest",
                "/",
                "/admin/<\\d+>",
                "/admin/:page",
                "/admin/new",
                "/x",
                "/a/:x/*y",
                "/a/:z/b",
                "/files/",
                "/files/*path",
            ];
            let app = patterns.into_iter().fold(App::new(), |app, pattern| {
                app.get(pattern, move |_ctx| async move { pattern })
            });
            let paths = [
                "/",
                "/42",
                "/admin/42",
                "/admin/x",
                "/admin/new",
                "/a/1/b",
                "/a/1/c",
                "/files/",
                "/files/a",
                "/sub",
            ];
            let site = App::<()>::new()
                .get("/", |_ctx| async { "site" })
                .get("/sub", echo);
            let below_root = App::new()
                .get("/", |_ctx| async { "home" })
                .mount_app("/", site);
            Report {
                answers: visit(app, &paths).await,
                below_root: visit(below_root, &["/", "/sub"]).await,
            }
        }

        fn assert_report(
            Report {
                answers,
                below_root,
            }: Report,
        ) -> Result<(), String> {
            let mounted = [("/", 200, "home".to_owned()), ("/sub", 200, String::new())];
            if below_root != mounted {
                return Err(format!("beside an app mounted at `/`: {below_root:?}"));
            }
            for (path, _, body) in answers {
                let expected = match path {
                    "/" | "/files/" | "/admin/new" => path,
                    "/admin/42" => "/admin/<\\d+>",
                    "/admin/x" => "/admin/:page",
                    "/a/1/b" => "/a/:z/b",
                    "/a/1/c" => "/a/:x/*y",
                    "/files/a" => "/files/*path",
                    _ => "/*rest",
                };
                if body != expected {
                    return Err(format!("{path}: expected {expected:?}, got {body:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:app.route-ownership+1/test]
    #[test]
    fn routes_that_cannot_answer_are_refused() -> Result<(), String> {
        struct Report {
            refusals: Vec<(&'static str, Option<String>)>,
        }

        fn produce() -> Report {
            let refusal = |build: fn() -> App<()>| {
                let built = std::panic::catch_unwind(|| build().into_endpoint());
                let panic = built.err()?;
                let text = panic.downcast_ref::<String>().cloned();
                Some(text.unwrap_or_else(|| panic.downcast_ref::<&str>().unwrap().to_string()))
            };
            Report {
                refusals: vec![
                    ("no name", refusal(|| App::new().get("/a/:/b", echo))),
                    (
                        "open regex",
                        refusal(|| App::new().get("/a/:id<\\d+", echo)),
                    ),
                    ("empty regex", refusal(|| App::new().get("/a/<>", echo))),
                    ("bad regex", refusal(|| App::new().get("/a/<(>", echo))),
                    (
                        "parameter in a mount",
                        refusal(|| App::new().mount_app("/:id", App::<()>::new())),
                    ),
                    (
                        "two mounts",
                        refusal(|| {
                            let app = App::new().mount_app("/a", App::<()>::new());
                            app.mount_app("/a/", App::<()>::new())
                        }),
                    ),
                    (
                        "a mount behind a route",
                        refusal(|| {
                            let app = App::new().mount_app("/a", App::<()>::new());
                            app.get("/a/*rest", echo)
                        }),
                    ),
                ],
            }
        }

        fn assert_report(Report { refusals }: Report) -> Result<(), String> {
            for (label, refusal) in refusals {
                let names_it = refusal.as_deref().is_some_and(|text| text.contains("`/"));
                if !names_it {
                    return Err(format!(
                        "{label}: expected a panic naming it, got {refusal:?}"
                    ));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:routing.path-matching+1/test]
    #[tokio::test]
    async fn layouts_see_the_parameters_of_a_registered_page() -> Result<(), String> {
        struct Report {
            answers: Vec<(&'static str, u16, String)>,
        }

        async fn produce() -> Report {
            let app = App::<()>::new()
                .rsx_layout(|ctx, children| {
                    let id = ctx.param("id").unwrap_or("none").to_owned();
                    rsx! { main { title: id, {children} } }
                })
                .page("/users/:id", |_ctx| async {
                    rsx! { "user" }
                })
                .page("/about", |_ctx| async {
                    rsx! { "about" }
                });
            Report {
                answers: visit(app, &["/users/s%C3%B8k", "/about"]).await,
            }
        }

        fn assert_report(Report { answers }: Report) -> Result<(), String> {
            let expected = [
                r#"<main title="søk">user</main>"#,
                r#"<main title="none">about</main>"#,
            ];
            for ((path, status, body), expected) in answers.iter().zip(expected) {
                if *status != 200 || !body.contains(expected) {
                    return Err(format!("{path}: expected {expected}: {status} {body}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
