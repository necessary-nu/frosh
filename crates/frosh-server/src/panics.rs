use std::any::Any;
use std::panic::AssertUnwindSafe;

use dioxus::dioxus_vdom::with_owner;
use dioxus::prelude::{AnyStorage, SyncStorage, UnsyncStorage};
use futures_util::FutureExt;
use poem::Request;
use poem::http::{Method, Uri};

use crate::context::RouteResult;
use crate::error::HttpError;
use crate::request_path::RequestedUri;

/// Runs code that an app wrote.
pub(crate) async fn catch<T>(code: impl Future<Output = T>) -> Result<T, Panicked> {
    let outcome = AssertUnwindSafe(code).catch_unwind().await;
    outcome.map_err(|payload| {
        let hint = is_closure_outside_component(&*payload).then_some(
            "an event handler, a closure or a signal prop stands in `rsx!` outside a component: \
             move that markup into an `#[island]`, or into a `#[component]` if it is for the \
             server only",
        );
        if hint.is_some() {
            drop_stale_owner::<SyncStorage>();
            drop_stale_owner::<UnsyncStorage>();
        }
        Panicked { hint }
    })
}

fn is_closure_outside_component(payload: &(dyn Any + Send)) -> bool {
    const DIOXUS_SAYS: &str = "Must be called from inside a Dioxus runtime";
    let text = payload.downcast_ref::<&str>().copied();
    let text = text.or_else(|| payload.downcast_ref::<String>().map(String::as_str));
    text.is_some_and(|text| text.starts_with(DIOXUS_SAYS))
}

/// Such a panic leaves the owner of the prop in a thread-local of Dioxus, which
/// aborts the process if there is still a value in it when the thread ends.
/// `with_owner` only puts back what it found when nothing unwinds through it,
/// so this trades that owner for an empty one.
fn drop_stale_owner<S: AnyStorage + 'static>() {
    let _ = std::panic::catch_unwind(|| {
        with_owner(S::owner(), || std::panic::resume_unwind(Box::new(())));
    });
}

/// Runs what answers `asked`. A panic in it is an error like any other, except
/// that nothing in the error tells what happened: an error page may show it.
// [spec:frosh:req:app.panics]
pub(crate) async fn answer(asked: Asked, code: impl Future<Output = RouteResult>) -> RouteResult {
    match catch(code).await {
        Ok(outcome) => outcome,
        Err(Panicked { hint }) => {
            let path = asked.uri.path();
            tracing::error!(method = %asked.method, path, hint, "a panic ended this request");
            Err(HttpError::internal("Internal Server Error").into())
        }
    }
}

/// A panic, whose message is not in here because the panic hook has printed it.
pub(crate) struct Panicked {
    pub(crate) hint: Option<&'static str>,
}

/// The request that some code answers, for the log.
pub(crate) struct Asked {
    method: Method,
    uri: Uri,
}

impl Asked {
    pub(crate) fn by(req: &Request) -> Self {
        let requested = req.extensions().get::<RequestedUri>();
        Self {
            method: req.method().clone(),
            uri: requested.map_or(req.uri(), |RequestedUri(uri)| uri).clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Debug;
    use std::sync::atomic::{AtomicIsize, Ordering};
    use std::sync::{Arc, Mutex};

    use dioxus::prelude::*;
    use frosh_core::{Head, JsIsland, Partial};
    use poem::http::StatusCode;
    use tracing::field::{Field, Visit};
    use tracing::span::{Attributes, Id, Record};
    use tracing::{Event as LogEvent, Metadata, Subscriber};

    use crate::{
        App, AssetManifest, Context, FsRoute, FsRouter, HttpError, SharedMiddleware, asset,
        middleware_fn,
    };

    const SECRET: &str = "the password is hunter2";

    fn fail<T>() -> T {
        panic!("{SECRET}")
    }

    #[component]
    fn Broken() -> Element {
        fail()
    }

    #[component]
    fn BrokenMemo() -> Element {
        let value = use_memo(fail::<i32>);
        rsx! { "{value}" }
    }

    #[component]
    fn Refusing() -> Element {
        Err(HttpError::not_found("no such order"))?
    }

    #[component]
    fn TakesClosure(show: Callback<i32, Element>) -> Element {
        show.call(1)
    }

    #[component]
    fn TakesSignal(held: ReadSignal<Counted>) -> Element {
        let _held = held.read();
        rsx! { "read" }
    }

    /// Puts the status of what is inside on the answer.
    fn sees_status() -> SharedMiddleware<()> {
        middleware_fn(|ctx: Context<()>| async move {
            let (status, answer) = match ctx.next().await {
                Ok(answer) => (answer.status(), Ok(answer)),
                Err(err) => (err.status(), Err(err)),
            };
            let mut answer = answer?;
            let status = status.as_u16().into();
            answer.headers_mut().insert("x-seen", status);
            Ok::<_, poem::Error>(answer)
        })
    }

    fn answers_errors(app: App<()>, name: &'static str) -> App<()> {
        app.on_error(move |_ctx, err| async move { (err.status(), format!("{name}: {err}")) })
    }

    fn file_page(route: FsRoute<()>) -> FsRouter<()> {
        FsRouter::default().route(route)
    }

    // [spec:frosh:req:app.panics/test]
    // [spec:frosh:req:ssr.failed-components/test]
    #[tokio::test]
    async fn panics_reach_the_error_handlers() -> Result<(), String> {
        struct Report {
            answers: Vec<(&'static str, &'static str, String)>,
        }

        #[derive(Default)]
        struct Fragile;

        impl Clone for Fragile {
            fn clone(&self) -> Self {
                fail()
            }
        }

        /// Apps that panic for every request to `/shop/x`, and their answers.
        fn apps() -> Vec<(&'static str, App<()>, &'static str)> {
            const HANDLED: &str = "500 seen:500 app: Internal Server Error";
            const MOUNTED: &str = "500 seen:500 shop: Internal Server Error";
            const PLAIN: &str = "500 seen:- Internal Server Error";
            let app = || answers_errors(App::new().with(sees_status_group()), "app");
            let shop = || answers_errors(App::new(), "shop");
            let route = || FsRoute::<()>::new("/shop/x");
            vec![
                (
                    "handler",
                    app().get("/shop/x", |_ctx| async { fail::<String>() }),
                    HANDLED,
                ),
                (
                    "handler before its future",
                    app().get("/shop/x", |_ctx| {
                        fail::<()>();
                        async { "x" }
                    }),
                    HANDLED,
                ),
                (
                    "page",
                    app().page("/shop/x", |_ctx| async { fail::<Element>() }),
                    HANDLED,
                ),
                (
                    "component",
                    app().page("/shop/x", |_ctx| async {
                        rsx! { p { Broken {} } }
                    }),
                    HANDLED,
                ),
                (
                    "component of a file route",
                    app().fs_routes(file_page(FsRoute::page("/shop/x", |_ctx| async {
                        rsx! { Broken {} }
                    }))),
                    HANDLED,
                ),
                (
                    "memo",
                    app().page("/shop/x", |_ctx| async {
                        rsx! { BrokenMemo {} }
                    }),
                    HANDLED,
                ),
                (
                    "error of a component",
                    app().page("/shop/x", |_ctx| async {
                        rsx! { Refusing {} }
                    }),
                    "404 seen:404 app: no such order",
                ),
                (
                    "error of a page in a layout",
                    app()
                        .rsx_layout(|_ctx, page| rsx! { main { {page} } })
                        .page("/shop/x", |_ctx| async {
                            Err(HttpError::not_found("no such order"))?
                        }),
                    "404 seen:404 app: no such order",
                ),
                (
                    "error of a layout in the app shell",
                    app()
                        .rsx_app_wrapper(|_ctx, page| rsx! { main { {page} } })
                        .rsx_layout(|_ctx, _page| Err(HttpError::not_found("no such order"))?)
                        .page("/shop/x", |_ctx| async {
                            rsx! { "x" }
                        }),
                    "404 seen:404 app: no such order",
                ),
                (
                    "event handler outside a component",
                    app().page("/shop/x", |_ctx| async {
                        rsx! { button { onclick: |_| {}, "x" } }
                    }),
                    HANDLED,
                ),
                (
                    "closure prop outside a component",
                    app().page("/shop/x", |_ctx| async {
                        rsx! { TakesClosure { show: |n| rsx! { "{n}" } } }
                    }),
                    HANDLED,
                ),
                (
                    "layout",
                    app()
                        .rsx_layout(|_ctx, _page| fail())
                        .page("/shop/x", |_ctx| async {
                            rsx! { "x" }
                        }),
                    HANDLED,
                ),
                (
                    "HTML layout",
                    app().layout(|_page| fail()).page("/shop/x", |_ctx| async {
                        rsx! { "x" }
                    }),
                    HANDLED,
                ),
                (
                    "HTML layout of a streamed page",
                    app()
                        .layout(|_page| fail())
                        .get("/shop/x", |ctx| async move {
                            ctx.render_stream(|suspense| {
                                suspense.boundary(rsx! { "..." }, async {
                                    rsx! { "x" }
                                })
                            })
                        }),
                    HANDLED,
                ),
                (
                    "shell of a streamed page",
                    app().get(
                        "/shop/x",
                        |ctx| async move { ctx.render_stream(|_| fail()) },
                    ),
                    HANDLED,
                ),
                (
                    "component in that shell",
                    app().get("/shop/x", |ctx| async move {
                        ctx.render_stream(|_| rsx! { Broken {} })
                    }),
                    HANDLED,
                ),
                (
                    "middleware",
                    app().use_middleware(|_ctx| async { fail::<String>() }),
                    HANDLED,
                ),
                (
                    "middleware after its route",
                    app()
                        .use_middleware(|ctx| async move {
                            let _answer = ctx.next().await;
                            fail::<String>()
                        })
                        .get("/shop/x", |_ctx| async { "x" }),
                    HANDLED,
                ),
                (
                    "middleware of a route",
                    app().fs_routes(file_page(
                        route()
                            .get(|_ctx| async { "x" })
                            .with_middlewares(middleware_fn(|_ctx: Context<()>| async {
                                fail::<String>()
                            })),
                    )),
                    HANDLED,
                ),
                (
                    "route with an error page",
                    app().fs_routes(file_page(
                        route()
                            .get(|_ctx| async { fail::<String>() })
                            .with_error_handler(|_ctx, err| async move {
                                (err.status(), format!("route: {err}"))
                            }),
                    )),
                    "500 seen:500 route: Internal Server Error",
                ),
                (
                    "error page of a route",
                    app().fs_routes(file_page(
                        route()
                            .get(|_ctx| async {
                                Err::<String, _>(HttpError::forbidden("no").into())
                            })
                            .with_error_handler(|_ctx, _err| async { fail::<String>() }),
                    )),
                    HANDLED,
                ),
                (
                    "not_found",
                    app().not_found(|_ctx| async { fail::<String>() }),
                    HANDLED,
                ),
                (
                    "on_error",
                    App::new()
                        .with(sees_status_group())
                        .get("/shop/x", |_ctx| async { fail::<String>() })
                        .on_error(|_ctx, _err| async { fail::<String>() }),
                    PLAIN,
                ),
                (
                    "no error handler",
                    App::new()
                        .with(sees_status_group())
                        .get("/shop/x", |_ctx| async { fail::<String>() }),
                    PLAIN,
                ),
                (
                    "mounted app",
                    app().mount_app("/shop", shop().get("/x", |_ctx| async { fail::<String>() })),
                    MOUNTED,
                ),
                (
                    "mounted app without a handler",
                    app().mount_app(
                        "/shop",
                        App::<()>::new().get("/x", |_ctx| async { fail::<String>() }),
                    ),
                    HANDLED,
                ),
                (
                    "on_error of a mounted app",
                    app().mount_app(
                        "/shop",
                        App::<()>::new()
                            .get("/x", |_ctx| async { fail::<String>() })
                            .on_error(|_ctx, _err| async { fail::<String>() }),
                    ),
                    HANDLED,
                ),
                (
                    "state of a mounted app",
                    app().mount_app("/shop", App::with_state(Fragile)),
                    HANDLED,
                ),
            ]
        }

        fn sees_status_group() -> crate::MiddlewareGroup<()> {
            crate::MiddlewareGroup::new(sees_status())
        }

        async fn produce() -> Report {
            let mut answers = Vec::new();
            for partial in ["false", "true"] {
                for (case, app, expected) in apps() {
                    let client = app.test_client();
                    let request = client.get("/shop/x").header("Frosh-Partial", partial);
                    let answer = request.send().await.0;
                    let status = answer.status().as_u16();
                    let seen = answer.header("x-seen").unwrap_or("-").to_owned();
                    let body = answer.into_body().into_string().await.unwrap();
                    answers.push((case, expected, format!("{status} seen:{seen} {body}")));
                }
            }
            let bare = App::with_state(Fragile).test_client();
            let status = bare.get("/").send().await.0.status().as_u16();
            answers.push(("state of the app", "500", status.to_string()));
            Report { answers }
        }

        fn assert_report(Report { answers }: Report) -> Result<(), String> {
            let wrong = answers
                .iter()
                .find(|(_, expected, answer)| expected != answer);
            match wrong {
                Some((case, expected, answer)) => {
                    Err(format!("{case}: expected {expected:?}, got {answer:?}"))
                }
                None => Ok(()),
            }
        }

        assert_report(produce().await)
    }

    /// Writes down the events that frosh logs.
    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Vec<String>>>);

    struct Line(String);

    impl Visit for Line {
        fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
            self.0.push_str(&format!("{field}={value:?} "));
        }
    }

    impl Subscriber for Log {
        fn enabled(&self, metadata: &Metadata<'_>) -> bool {
            metadata.is_event() && metadata.target().starts_with("frosh")
        }

        fn new_span(&self, _: &Attributes<'_>) -> Id {
            Id::from_u64(1)
        }

        fn record(&self, _: &Id, _: &Record<'_>) {}

        fn record_follows_from(&self, _: &Id, _: &Id) {}

        fn event(&self, event: &LogEvent<'_>) {
            let mut line = Line(String::new());
            event.record(&mut line);
            self.0.lock().unwrap().push(line.0);
        }

        fn enter(&self, _: &Id) {}

        fn exit(&self, _: &Id) {}
    }

    // [spec:frosh:req:app.panics/test]
    #[tokio::test]
    async fn panics_are_logged_with_their_request() -> Result<(), String> {
        struct Report {
            logs: Vec<(&'static str, Vec<String>)>,
        }

        async fn produce() -> Report {
            let shop = App::<()>::new()
                .page("/closure", |_ctx| async {
                    rsx! { button { onclick: |_| {}, "x" } }
                })
                .page("/component", |_ctx| async {
                    rsx! { Broken {} }
                })
                .get("/handler", |_ctx| async { fail::<String>() })
                .get("/boundary", |ctx| async move {
                    ctx.render_stream(|suspense| {
                        suspense.boundary(rsx! { "..." }, async { fail::<Element>() })
                    })
                });
            let client = App::<()>::new().mount_app("/shop", shop).test_client();
            // With a single subscriber, tracing asks the thread that comes first to an
            // event whether to log it from then on, and that may be another test's.
            let _second = tracing::Dispatch::new(Log::default());
            let log = Log::default();
            let logging = tracing::subscriber::set_default(log.clone());
            let mut logs = Vec::new();
            for path in [
                "/shop/closure",
                "/shop/component",
                "/shop/handler",
                "/shop/boundary",
            ] {
                let answer = client.get(path).send().await.0;
                let _body = answer.into_body().into_string().await;
                logs.push((path, std::mem::take(&mut *log.0.lock().unwrap())));
            }
            drop(logging);
            Report { logs }
        }

        fn assert_report(Report { logs }: Report) -> Result<(), String> {
            for (path, lines) in logs {
                let [line] = lines.as_slice() else {
                    return Err(format!("{path}: expected one line, got {lines:?}"));
                };
                if line.contains(SECRET) {
                    return Err(format!("the panic hook has printed that: {line}"));
                }
                if line.contains("#[island]") != (path == "/shop/closure") {
                    return Err(format!("{path}: a hint for closures only: {line}"));
                }
                if path != "/shop/boundary" && !line.contains(path) {
                    return Err(format!("{path}: which request was it? {line}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    #[component]
    fn Guarded(children: Element) -> Element {
        rsx! {
            ErrorBoundary { handle_error: |_| rsx! { i { "fallback" } }, {children} }
        }
    }

    // [spec:frosh:req:ssr.error-boundaries+1/test]
    #[tokio::test]
    async fn errors_that_boundaries_take_are_logged() -> Result<(), String> {
        struct Report {
            answers: Vec<(&'static str, String)>,
        }

        #[component]
        fn Reflected() -> Element {
            // Rendered twice, and still one error.
            rsx! { JsIsland { module: "Chart", Guarded { Refusing {} } } Guarded { Refusing {} } }
        }

        async fn produce() -> Report {
            let client = App::<()>::new()
                .page("/page", |_ctx| async {
                    rsx! { Guarded { Refusing {} } }
                })
                .page("/js-island", |_ctx| async {
                    rsx! { Reflected {} }
                })
                .page("/panic", |_ctx| async {
                    rsx! { Guarded { Broken {} } }
                })
                .get("/stream", |ctx| async move {
                    ctx.render_stream(|suspense| {
                        suspense.boundary(rsx! { "..." }, async {
                            rsx! { Guarded { Refusing {} } }
                        })
                    })
                })
                .test_client();
            let _second = tracing::Dispatch::new(Log::default());
            let log = Log::default();
            let logging = tracing::subscriber::set_default(log.clone());
            let mut answers = Vec::new();
            for path in ["/page", "/js-island", "/panic", "/stream"] {
                for partial in ["false", "true"] {
                    let request = client.get(path).header("Frosh-Partial", partial);
                    let answer = request.send().await.0;
                    let status = answer.status().as_u16();
                    let body = answer.into_body().into_string().await.unwrap();
                    let shown = body.matches("<i>fallback</i>").count();
                    let lines = std::mem::take(&mut *log.0.lock().unwrap());
                    let logged = |text: &str| lines.iter().filter(|l| l.contains(text)).count();
                    let causes = logged("no such order") + logged("Encountered panic");
                    answers.push((path, format!("{status}: {shown} shown, {causes} logged")));
                }
            }
            drop(logging);
            Report { answers }
        }

        fn assert_report(Report { answers }: Report) -> Result<(), String> {
            for (path, answer) in answers {
                let count = if path == "/js-island" { 2 } else { 1 };
                if answer != format!("200: {count} shown, {count} logged") {
                    return Err(format!("{path}: {answer}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    static LIVE_VALUES: AtomicIsize = AtomicIsize::new(0);

    struct Counted;

    impl Counted {
        fn new() -> Self {
            LIVE_VALUES.fetch_add(1, Ordering::SeqCst);
            Self
        }
    }

    impl Drop for Counted {
        fn drop(&mut self) {
            LIVE_VALUES.fetch_sub(1, Ordering::SeqCst);
        }
    }

    #[component]
    fn Sound(title: String) -> Element {
        let count = use_signal(|| 1);
        let double = use_memo(move || count() * 2);
        let _held = use_signal(Counted::new);
        let logo = asset("/logo.png");
        rsx! {
            Head { title { "{title}" } }
            Partial { name: "main", img { src: logo } "{count} {double}" }
            JsIsland { module: "Chart" }
        }
    }

    // [spec:frosh:req:app.panics/test]
    #[tokio::test]
    async fn requests_after_panics_answer_as_before() -> Result<(), String> {
        const SOUND: [&str; 3] = ["/page", "/stream", "/shop/page"];
        const PANICS: [&str; 9] = [
            "/signal-prop",
            "/handler",
            "/component",
            "/memo",
            "/closure",
            "/prop",
            "/boundary",
            "/shop/component",
            "/nowhere",
        ];

        struct Report {
            fresh: Vec<String>,
            later: Vec<Vec<String>>,
            live_values: isize,
        }

        fn app(name: &'static str) -> App<()> {
            let mut manifest = AssetManifest::default();
            manifest.insert("/logo.png", name);
            App::<()>::new()
                .asset_manifest(manifest)
                .app_wrapper(|page| format!("<html><head></head><body>{page}</body></html>"))
                .page("/page", move |_ctx| async move {
                    rsx! { Sound { title: name } }
                })
                .page("/component", |_ctx| async {
                    rsx! { Sound { title: "x" } Broken {} }
                })
                .page("/memo", |_ctx| async {
                    rsx! { BrokenMemo {} }
                })
                .page("/closure", |_ctx| async {
                    rsx! { button { onclick: |_| {}, "x" } }
                })
                .page("/prop", |_ctx| async {
                    rsx! { TakesClosure { show: |n| rsx! { "{n}" } } }
                })
                .page("/signal-prop", |_ctx| async {
                    rsx! { TakesSignal { held: Counted::new() } }
                })
                .get("/handler", |_ctx| async { fail::<String>() })
                .get("/stream", move |ctx| async move {
                    ctx.render_stream(|suspense| {
                        suspense.boundary(rsx! { "..." }, async move {
                            tokio::task::yield_now().await;
                            rsx! { Sound { title: name } }
                        })
                    })
                })
                .get("/boundary", |ctx| async move {
                    ctx.render_stream(|suspense| {
                        suspense.boundary(rsx! { "..." }, async {
                            rsx! { button { onclick: |_| {}, "x" } }
                        })
                    })
                })
                .not_found(|_ctx| async { fail::<String>() })
        }

        fn whole_app() -> App<()> {
            app("outer").mount_app("/shop", app("shop"))
        }

        async fn visit(app: App<()>, paths: Vec<&'static str>) -> Vec<String> {
            let client = app.test_client();
            let visits = paths.into_iter().map(|path| {
                let client = &client;
                async move {
                    let answer = client.get(path).send().await.0;
                    let status = answer.status();
                    let body = answer.into_body().into_string().await.unwrap();
                    format!("{path} {status} {body}")
                }
            });
            // The names of boundaries hold a random number.
            let token = regex::Regex::new("[0-9a-f]{16}").unwrap();
            let answers = futures_util::future::join_all(visits).await;
            let answers = answers.iter().map(|text| token.replace_all(text, "#"));
            answers.map(|text| text.into_owned()).collect()
        }

        async fn produce() -> Report {
            let fresh = visit(whole_app(), SOUND.to_vec()).await;
            let mut later = Vec::new();
            for round in 0..40 {
                let mut mixed: Vec<&str> = PANICS.into_iter().chain(SOUND).collect();
                mixed.rotate_left(round % 12);
                let mut answers = visit(whole_app(), mixed).await;
                answers.retain(|answer| SOUND.iter().any(|p| answer.starts_with(&format!("{p} "))));
                let place = |answer: &String| {
                    SOUND
                        .iter()
                        .position(|p| answer.starts_with(&format!("{p} ")))
                };
                answers.sort_by_key(place);
                later.push(answers);
            }
            later.push(visit(whole_app(), SOUND.to_vec()).await);
            Report {
                fresh,
                later,
                live_values: LIVE_VALUES.load(Ordering::SeqCst),
            }
        }

        fn assert_report(
            Report {
                fresh,
                later,
                live_values,
            }: Report,
        ) -> Result<(), String> {
            let is_sound = |answer: &String| {
                answer.contains(StatusCode::OK.as_str()) && answer.contains("1 2")
            };
            if !fresh.iter().all(is_sound) {
                return Err(format!("the pages are broken from the start: {fresh:?}"));
            }
            if let Some(answers) = later.iter().find(|answers| **answers != fresh) {
                return Err(format!("expected {fresh:#?}, got {answers:#?}"));
            }
            if live_values != 0 {
                return Err(format!("{live_values} values outlive their requests"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
