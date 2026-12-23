use poem::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use poem::{Request, Response};
use url::Url;

use crate::security::{own_host, single_value};

/// Names the other site that a redirect leads to. A script can neither see nor
/// follow such a redirect, so the client runtime takes the visitor there.
const LOCATION_FOR_RUNTIME: HeaderName = HeaderName::from_static("frosh-location");

/// The method of the request that a response answers. After a redirect a script
/// cannot tell whether that was its own or the `GET` a `303` led to.
const METHOD_FOR_RUNTIME: HeaderName = HeaderName::from_static("frosh-method");

pub(crate) fn wants_partial(headers: &HeaderMap) -> bool {
    headers
        .get("frosh-partial")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
}

/// What the redirect in the answer to a request is judged by.
pub(crate) struct AskedFor {
    partial: bool,
    method: Method,
    origin: Option<String>,
    host: Option<String>,
}

impl AskedFor {
    pub(crate) fn by(req: &Request) -> Self {
        Self {
            partial: wants_partial(req.headers()),
            method: req.method().clone(),
            origin: single_value(req.headers(), "origin")
                .ok()
                .flatten()
                .map(ToOwned::to_owned),
            host: own_host(req).map(ToOwned::to_owned),
        }
    }

    // [spec:frosh:req:partials.cross-site-redirects]
    // [spec:frosh:req:partials.redirected-post-method]
    pub(crate) fn answer_with(&self, mut response: Response) -> Response {
        let status = response.status();
        let headers = response.headers_mut();
        // A handler may pass on the headers of a server that is not trusted.
        headers.remove(LOCATION_FOR_RUNTIME);
        headers.remove(METHOD_FOR_RUNTIME);
        let sends_form = !matches!(self.method, Method::GET | Method::HEAD);
        if self.partial
            && sends_form
            && let Ok(method) = HeaderValue::from_str(self.method.as_str())
        {
            headers.insert(METHOD_FOR_RUNTIME, method);
        }
        let Some(target) = self.other_site(status, headers) else {
            return response;
        };
        headers.append(header::VARY, HeaderValue::from_static("Frosh-Partial"));
        if self.partial {
            headers.remove(header::LOCATION);
            let keeps_method = matches!(
                status,
                StatusCode::TEMPORARY_REDIRECT | StatusCode::PERMANENT_REDIRECT
            );
            if !(sends_form && keeps_method) {
                headers.insert(LOCATION_FOR_RUNTIME, target);
            }
        }
        response
    }

    fn other_site(&self, status: StatusCode, headers: &HeaderMap) -> Option<HeaderValue> {
        if !matches!(status.as_u16(), 301..=303 | 307 | 308) {
            return None;
        }
        let location = String::from_utf8_lossy(headers.get(header::LOCATION)?.as_bytes());
        let (target, unknown_scheme) = match Url::parse(&location) {
            Ok(target) => (target, ""),
            Err(_) => {
                // Only `//host` and what browsers read as such, like `/\host`,
                // leads away from the base. It keeps the scheme of the page.
                let base = Url::parse("http://page.invalid/").ok()?;
                let target = base.join(&location).ok()?;
                if target.host() == base.host() {
                    return None;
                }
                (target, "http:")
            }
        };
        if self.is_own(&target) || !matches!(target.scheme(), "http" | "https") {
            return None;
        }
        HeaderValue::from_str(target.as_str().strip_prefix(unknown_scheme)?).ok()
    }

    /// A page's own `Origin` settles what a proxy may hide from the server: the
    /// scheme and the host it was asked for under.
    fn is_own(&self, target: &Url) -> bool {
        match (&self.origin, &self.host) {
            (Some(origin), _) => target.origin().ascii_serialization() == *origin,
            (None, Some(host)) => Url::parse(&format!("{}://{host}", target.scheme()))
                .is_ok_and(|own| own.origin() == target.origin()),
            (None, None) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use poem::Response;
    use poem::http::Method;

    use crate::App;

    /// An app that answers with the status and headers its request asks for.
    fn obedient_app() -> App<()> {
        App::new().all("/go", |ctx| async move {
            let mut answer = Response::builder();
            for (name, value) in ctx.req().headers() {
                match name.as_str().strip_prefix("x-answer-") {
                    Some("status") => {
                        let status = value.to_str().unwrap().parse::<u16>().unwrap();
                        answer = answer.status(status.try_into().unwrap());
                    }
                    Some(name) => answer = answer.header(name, value),
                    None => {}
                }
            }
            answer.finish()
        })
    }

    async fn ask(method: Method, headers: &[(&'static str, &str)]) -> String {
        let client = App::<()>::new()
            .mount_app("/shop", obedient_app())
            .test_client();
        let mut request = client
            .request(method, "/shop/go")
            .header("host", "app.example");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = request.send().await.0;
        let mut line = response.status().as_u16().to_string();
        for name in ["location", "frosh-location", "vary"] {
            for value in response.headers().get_all(name) {
                line.push_str(&format!(" {name}={}", value.to_str().unwrap()));
            }
        }
        line
    }

    // [spec:frosh:req:partials.cross-site-redirects/test]
    #[tokio::test]
    async fn runtime_learns_where_a_redirect_leads() -> Result<(), String> {
        struct Report {
            answers: Vec<(&'static str, String)>,
        }

        async fn produce() -> Report {
            let from_page = ("origin", "https://app.example");
            let mut answers = Vec::new();
            for location in [
                "https://pay.example/x?a=1#top",
                "//pay.example/x",
                "/\\pay.example/x",
                "https://app.example@pay.example/",
                "https://app.example.pay.example/",
                "http://app.example/x",
                "https://app.example/x",
                "https://APP.example:443/x",
                "/x?next=https://pay.example/",
                "javascript:alert(1)",
                "mailto:shop@pay.example",
            ] {
                let answer = ask(
                    Method::POST,
                    &[
                        from_page,
                        ("frosh-partial", "true"),
                        ("x-answer-status", "303"),
                        ("x-answer-location", location),
                    ],
                )
                .await;
                answers.push((location, answer));
            }
            Report { answers }
        }

        fn assert_report(Report { answers }: Report) -> Result<(), String> {
            let named = |target| format!("303 frosh-location={target} vary=Frosh-Partial");
            let ordinary = |location| format!("303 location={location}");
            for (location, answer) in answers {
                let expected = match location {
                    "https://pay.example/x?a=1#top"
                    | "https://app.example@pay.example/"
                    | "https://app.example.pay.example/"
                    | "http://app.example/x" => named(location),
                    "//pay.example/x" | "/\\pay.example/x" => named("//pay.example/x"),
                    own_or_not_web => ordinary(own_or_not_web),
                };
                if answer != expected {
                    return Err(format!("{location}: expected {expected}, got {answer}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:partials.cross-site-redirects/test]
    #[tokio::test]
    async fn only_partial_requests_get_a_named_redirect() -> Result<(), String> {
        struct Report {
            page: String,
            link: String,
            own_link: String,
            kept_post: String,
            kept_get: String,
            forged: String,
        }

        async fn produce() -> Report {
            let partial = ("frosh-partial", "true");
            let to_other_site = ("x-answer-location", "https://pay.example/");
            Report {
                page: ask(
                    Method::POST,
                    &[
                        ("x-answer-status", "303"),
                        ("x-answer-vary", "Origin"),
                        to_other_site,
                    ],
                )
                .await,
                link: ask(
                    Method::GET,
                    &[partial, ("x-answer-status", "302"), to_other_site],
                )
                .await,
                own_link: ask(
                    Method::GET,
                    &[
                        partial,
                        ("x-answer-status", "302"),
                        ("x-answer-location", "https://app.example/x"),
                    ],
                )
                .await,
                kept_post: ask(
                    Method::POST,
                    &[partial, ("x-answer-status", "307"), to_other_site],
                )
                .await,
                kept_get: ask(
                    Method::GET,
                    &[partial, ("x-answer-status", "307"), to_other_site],
                )
                .await,
                forged: ask(
                    Method::POST,
                    &[
                        partial,
                        ("x-answer-frosh-location", "https://evil.example/"),
                    ],
                )
                .await,
            }
        }

        fn assert_report(
            Report {
                page,
                link,
                own_link,
                kept_post,
                kept_get,
                forged,
            }: Report,
        ) -> Result<(), String> {
            for (name, answer, expected) in [
                (
                    "a browser's own request",
                    page,
                    "303 location=https://pay.example/ vary=Origin vary=Frosh-Partial",
                ),
                (
                    "a link",
                    link,
                    "302 frosh-location=https://pay.example/ vary=Frosh-Partial",
                ),
                (
                    "a link that stays",
                    own_link,
                    "302 location=https://app.example/x",
                ),
                ("a form sent on", kept_post, "307 vary=Frosh-Partial"),
                (
                    "a link sent on",
                    kept_get,
                    "307 frosh-location=https://pay.example/ vary=Frosh-Partial",
                ),
                ("a header from a handler", forged, "200"),
            ] {
                if answer != expected {
                    return Err(format!("{name}: expected {expected}, got {answer}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:partials.redirected-post-method/test]
    #[tokio::test]
    async fn answers_name_the_method_that_sent_a_form() -> Result<(), String> {
        struct Report {
            methods: Vec<(&'static str, Option<String>)>,
        }

        async fn produce() -> Report {
            let client = App::<()>::new()
                .mount_app("/shop", obedient_app())
                .test_client();
            let mut methods = Vec::new();
            for (name, method, headers) in [
                ("a form", Method::POST, &[("frosh-partial", "true")][..]),
                ("a page", Method::GET, &[("frosh-partial", "true")]),
                ("a form without the runtime", Method::POST, &[]),
                (
                    "a page from a handler that says otherwise",
                    Method::GET,
                    &[("frosh-partial", "true"), ("x-answer-frosh-method", "POST")],
                ),
            ] {
                let mut request = client.request(method, "/shop/go");
                for (header, value) in headers {
                    request = request.header(*header, *value);
                }
                let response = request.send().await.0;
                let named = response.headers().get("frosh-method");
                methods.push((name, named.map(|m| m.to_str().unwrap().to_owned())));
            }
            Report { methods }
        }

        fn assert_report(Report { methods }: Report) -> Result<(), String> {
            for (name, method) in methods {
                let expected = (name == "a form").then_some("POST");
                if method.as_deref() != expected {
                    return Err(format!("{name}: expected {expected:?}, got {method:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
