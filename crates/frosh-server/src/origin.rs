use std::sync::Arc;

use poem::Request;
use url::Url;

use crate::base_path::BasePath;
use crate::context::{Context, encode_uri, is_http_url};
use crate::security::own_host;

/// A scheme, host and port, such as `https://example.com`, in the form that a
/// browser gives them in `Origin`.
#[derive(Clone, Debug)]
pub(crate) struct Origin(Arc<str>);

impl Origin {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        // `Url` drops a line break and takes `\` for `/`, and its origin leaves out a
        // user name.
        if text.contains(|c: char| c.is_whitespace() || c.is_control() || "\\@".contains(c)) {
            return None;
        }
        let url = Url::parse(text).ok()?;
        let is_bare = url.path() == "/" && url.query().is_none() && url.fragment().is_none();
        let is_web = matches!(url.scheme(), "http" | "https");
        (is_bare && is_web).then(|| Self(url.origin().ascii_serialization().into()))
    }
}

/// The address of the site, as an extension of a request. The outermost app that
/// names an origin settles it.
#[derive(Clone)]
pub(crate) struct Site {
    pub(crate) origin: Option<Origin>,
    /// That of the outermost app, which every URL of the site starts with.
    pub(crate) base_path: BasePath,
}

impl Site {
    // [spec:frosh:req:app.origin]
    pub(crate) fn enter(&self, req: &mut Request) {
        let outer = req.extensions().get::<Self>();
        if outer.is_none_or(|outer| outer.origin.is_none()) {
            req.extensions_mut().insert(self.clone());
        }
    }

    // [spec:frosh:req:app.origin]
    pub(crate) fn origin_of(req: &Request, scheme: &str) -> Option<String> {
        let named = req
            .extensions()
            .get::<Self>()
            .and_then(|site| site.origin.clone());
        let origin = named.or_else(|| Origin::parse(&format!("{scheme}://{}", own_host(req)?)))?;
        Some(origin.0.as_ref().to_owned())
    }
}

impl<S: Clone + Send + Sync + 'static> Context<S> {
    /// The scheme, host and port that the site is reached at, such as
    /// `https://example.com`: those that [`App::origin`](crate::App::origin) names,
    /// or else those of this request. `None` if the request names no valid host.
    ///
    /// Behind a proxy that takes `https` from the browser, a request only counts as
    /// `https` if the app [trusts the proxy](crate::App::trust_proxies).
    // [spec:frosh:req:app.origin]
    pub fn origin(&self) -> Option<String> {
        Site::origin_of(self.req(), &self.info().scheme)
    }

    /// The full URL of a path of the site, for what is read away from it, such as a
    /// canonical link, a sitemap or an email. The path gets the outermost app's base
    /// path, as in [`asset`](Self::asset), and stays a path if the
    /// [`origin`](Self::origin) is unknown.
    // [spec:frosh:req:app.origin]
    pub fn absolute_url(&self, path: &str) -> String {
        let url = encode_uri(path);
        if url
            .split_once(':')
            .is_some_and(|(scheme, rest)| is_http_url(scheme, rest))
        {
            return url.into_owned();
        }
        // Two slashes at the start would make the rest a host.
        let path = format!("/{}", url.trim_start_matches('/'));
        let site = self.req().extensions().get::<Site>();
        let path = site.map_or_else(|| path.clone(), |site| site.base_path.add_to(&path));
        self.origin().unwrap_or_default() + &path
    }
}

#[cfg(test)]
mod tests {
    use std::panic::catch_unwind;

    use dioxus::prelude::*;

    use crate::{App, Context, FsRoute, FsRouter};

    async fn says(ctx: Context<()>) -> String {
        let origin = ctx.origin().unwrap_or("-".to_owned());
        format!("{origin} {}", ctx.absolute_url("/contact"))
    }

    async fn ask(app: App<()>, path: &str, headers: &[(&str, &str)]) -> String {
        let client = app.test_client();
        let request = headers
            .iter()
            .fold(client.get(path), |request, (name, value)| {
                request.header(*name, *value)
            });
        request
            .send()
            .await
            .0
            .into_body()
            .into_string()
            .await
            .unwrap()
    }

    // [spec:frosh:req:app.origin/test]
    #[tokio::test]
    async fn the_origin_is_named_or_derived() -> Result<(), String> {
        struct Report {
            answers: Vec<(&'static str, String, &'static str)>,
        }

        async fn produce() -> Report {
            let app = || App::<()>::new().get("/", says);
            let named = || app().origin("https://Example.com:443/");
            let shop = || App::new().mount_app("/shop", app().origin("https://shop.example"));
            let page = || FsRouter::default().route(FsRoute::new("/shop/help").get(says));
            let wrapped = App::<()>::new()
                .origin("https://example.com")
                .rsx_app_wrapper(|ctx, _page| {
                    let url = ctx.absolute_url("/contact");
                    rsx! { "{url}" }
                })
                .page("/", |_ctx| async {
                    rsx! {}
                });
            let proxied = [("host", "example.com"), ("x-forwarded-proto", "https")];
            let host = |host| [("host", host)];
            let mut answers = Vec::new();
            let mut note = |case, answer, expected| answers.push((case, answer, expected));

            let derived = "http://example.com http://example.com/contact";
            let https = "https://example.com https://example.com/contact";
            let unknown = "- /contact";
            note(
                "a host",
                ask(app(), "/", &host("example.com")).await,
                derived,
            );
            note(
                "port 80",
                ask(app(), "/", &host("example.com:80")).await,
                derived,
            );
            let port = "http://localhost:8000 http://localhost:8000/contact";
            note(
                "a port",
                ask(app(), "/", &host("localhost:8000")).await,
                port,
            );
            note("a proxy", ask(app(), "/", &proxied).await, derived);
            note(
                "a trusted proxy",
                ask(app().trust_proxy(true), "/", &proxied).await,
                https,
            );
            note("no host", ask(app(), "/", &[]).await, unknown);
            for host_header in [
                "example.com/a",
                "me@example.com",
                "a b",
                "example.com\\a",
                "a#b",
            ] {
                note(
                    host_header,
                    ask(app(), "/", &host(host_header)).await,
                    unknown,
                );
            }
            note(
                "a name",
                ask(named(), "/", &host("www.example.com")).await,
                https,
            );
            note("a name and no host", ask(named(), "/", &[]).await, https);
            let shop_only = "https://shop.example https://shop.example/contact";
            note(
                "a mount",
                ask(shop(), "/shop", &host("example.com")).await,
                shop_only,
            );
            let outer = shop().origin("https://example.com");
            note("a named outer app", ask(outer, "/shop", &[]).await, https);
            let fallthrough = ask(shop().fs_routes(page()), "/shop/help", &proxied).await;
            note("an outer route", fallthrough, derived);
            let in_wrapper = ask(wrapped, "/", &[]).await;
            let url = in_wrapper.contains("https://example.com/contact");
            note("an app wrapper", url.to_string(), "true");
            Report { answers }
        }

        fn assert_report(Report { answers }: Report) -> Result<(), String> {
            for (case, answer, expected) in answers {
                if answer != expected {
                    return Err(format!("{case}: expected {expected:?}, got {answer:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:app.origin/test]
    #[tokio::test]
    async fn absolute_urls_stay_on_the_site() -> Result<(), String> {
        struct Report {
            urls: Vec<(&'static str, String)>,
        }

        async fn produce() -> Report {
            let paths = [
                "/a",
                "a",
                "",
                "/app/a",
                "//evil.example/a",
                "/å b?q=ä",
                "/%C3%A5",
                "javascript:alert(1)",
                "https:evil.example",
                "https://other.example/a",
            ];
            let mut urls = Vec::new();
            for path in paths {
                let app = App::<()>::new()
                    .base_path("/app")
                    .origin("https://example.com")
                    .get("/", move |ctx| async move { ctx.absolute_url(path) });
                urls.push((path, ask(app, "/app", &[]).await));
            }
            Report { urls }
        }

        fn assert_report(Report { urls }: Report) -> Result<(), String> {
            for (path, url) in urls {
                let expected = match path {
                    "/a" | "a" | "/app/a" => "https://example.com/app/a",
                    "" => "https://example.com/app/",
                    "//evil.example/a" => "https://example.com/app/evil.example/a",
                    "/å b?q=ä" => "https://example.com/app/%C3%A5%20b?q=%C3%A4",
                    "/%C3%A5" => "https://example.com/app/%C3%A5",
                    "javascript:alert(1)" => "https://example.com/app/javascript:alert(1)",
                    "https:evil.example" => "https://example.com/app/https:evil.example",
                    _ => path,
                };
                if url != expected {
                    return Err(format!("{path}: expected {expected:?}, got {url:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:app.origin/test]
    #[test]
    fn what_is_no_origin_is_refused() -> Result<(), String> {
        struct Report {
            accepted: Vec<&'static str>,
        }

        fn produce() -> Report {
            let refused = [
                "",
                "example.com",
                "/",
                "ftp://example.com",
                "https://",
                "https://example.com/app",
                "https://example.com?a",
                "https://example.com#a",
                "https://me@example.com",
                "https://example.com\n",
            ];
            let accepts = |origin: &&str| {
                let origin = origin.to_owned();
                catch_unwind(|| App::<()>::new().origin(origin)).is_ok()
            };
            Report {
                accepted: refused.into_iter().filter(accepts).collect(),
            }
        }

        fn assert_report(Report { accepted }: Report) -> Result<(), String> {
            if accepted.is_empty() {
                Ok(())
            } else {
                Err(format!("accepted as origins: {accepted:?}"))
            }
        }

        assert_report(produce())
    }
}
