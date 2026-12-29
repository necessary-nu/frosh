#![cfg(not(target_arch = "wasm32"))]
//! Compiles and serves what `frosh gen` writes for `routes/`, which holds one
//! file for each way an application may export what a route file needs.

use std::path::Path;

use frosh::poem::http::Method;
use frosh::prelude::*;

mod routes;
pub mod shared;

#[derive(Clone, Default)]
pub struct State;

fn regenerate() -> Result<(), String> {
    let project = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/generated_routes");
    let module = project.join("routes/mod.rs");
    let compiled = std::fs::read_to_string(&module).map_err(|err| err.to_string())?;
    let generated = frosh_build::scan_routes(&project)
        .and_then(|routes| frosh_build::generate_routes_module(&routes, "crate::State"))
        .map_err(|err| err.to_string())?;
    if generated != compiled {
        std::fs::write(module, generated).map_err(|err| err.to_string())?;
        return Err("routes/mod.rs was out of date and is now regenerated: test again".into());
    }
    Ok(())
}

// [spec:frosh:req:routing.middleware-forms+1/test]
// [spec:frosh:req:routing.convention-exports/test]
#[tokio::test]
async fn every_convention_export_reaches_the_router() -> Result<(), String> {
    struct Report {
        generated: Result<(), String>,
        guarded: Vec<(&'static str, u16, u16)>,
        page: String,
        error: String,
    }

    async fn produce() -> Report {
        let generated = regenerate();
        let client = App::<State>::new()
            .fs_routes(routes::build_fs_router())
            .test_client();
        let mut guarded = Vec::new();
        for path in [
            "/single",
            "/plural",
            "/reexported",
            "/renamed",
            "/generic",
            "/scoped",
            "/constant",
        ] {
            let anonymous = client.get(path).send().await;
            let request = client.get(path).header("authorization", "yes");
            let signed_in = request.send().await;
            guarded.push((
                path,
                anonymous.0.status().as_u16(),
                signed_in.0.status().as_u16(),
            ));
        }
        let page = client.get("/").send().await;
        let error = client.post("/").send().await;
        Report {
            generated,
            guarded,
            page: page.0.into_body().into_string().await.unwrap_or_default(),
            error: error.0.into_body().into_string().await.unwrap_or_default(),
        }
    }

    fn assert_report(
        Report {
            generated,
            guarded,
            page,
            error,
        }: Report,
    ) -> Result<(), String> {
        generated?;
        if let Some(open) = guarded
            .iter()
            .find(|(_, anon, user)| (*anon, *user) != (401, 200))
        {
            return Err(format!("expected 401 without a header, then 200: {open:?}"));
        }
        if !page.contains("<app><main data-path=\"/\">open</main></app>") {
            return Err(format!("the app wrapper or the layout is missing: {page}"));
        }
        if error != "boundary:405" {
            return Err(format!("expected the error boundary's answer: {error}"));
        }
        Ok(())
    }

    assert_report(produce().await)
}

// [spec:frosh:req:routing.route-exports/test]
#[tokio::test]
async fn every_route_export_reaches_the_router() -> Result<(), String> {
    struct Report {
        generated: Result<(), String>,
        methods: Vec<(Method, u16, String)>,
        head: Option<String>,
        bare: String,
        bare_error: String,
    }

    async fn produce() -> Report {
        let generated = regenerate();
        let client = App::<State>::new()
            .fs_routes(routes::build_fs_router())
            .test_client();
        let mut methods = Vec::new();
        for method in [
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
        ] {
            let answer = client.request(method.clone(), "/methods").send().await.0;
            let status = answer.status().as_u16();
            let body = answer.into_body().into_string().await.unwrap_or_default();
            methods.push((method, status, body));
        }
        let head = client.head("/methods").send().await.0;
        let bare = client.get("/bare").send().await.0;
        let bare_error = client.post("/bare").send().await.0;
        Report {
            generated,
            methods,
            head: head.header("x-handler").map(ToOwned::to_owned),
            bare: bare.into_body().into_string().await.unwrap_or_default(),
            bare_error: bare_error
                .into_body()
                .into_string()
                .await
                .unwrap_or_default(),
        }
    }

    fn assert_report(
        Report {
            generated,
            methods,
            head,
            bare,
            bare_error,
        }: Report,
    ) -> Result<(), String> {
        generated?;
        for (method, status, body) in methods {
            if status != 200 || body != method.as_str().to_lowercase() {
                return Err(format!("{method} answered {status} {body:?}"));
            }
        }
        if head.as_deref() != Some("head") {
            return Err(format!("HEAD did not reach its handler: {head:?}"));
        }
        if !bare.contains("bare") || bare.contains("<app>") || bare.contains("<main") {
            return Err(format!("the route opted out of its wrappers: {bare}"));
        }
        if bare_error != "boundary:405" {
            return Err(format!("the error boundary stays in charge: {bare_error}"));
        }
        Ok(())
    }

    assert_report(produce().await)
}

// [spec:frosh:req:routing.generated-names/test]
#[tokio::test]
async fn generated_params_structs_compile_and_bind() -> Result<(), String> {
    struct Report {
        generated: Result<(), String>,
        answers: Vec<(&'static str, String)>,
    }

    async fn produce() -> Report {
        let generated = regenerate();
        let client = App::<State>::new()
            .fs_routes(routes::build_fs_router())
            .test_client();
        let mut answers = Vec::new();
        for path in [
            "/names/one",
            "/names/one/two",
            "/names/one/two/edit",
            "/names/a/b/post",
            "/names/a_b/post",
            "/names/by/me",
            "/do",
            "/str",
        ] {
            let answer = client.get(path).send().await.0;
            let body = answer.into_body().into_string().await.unwrap_or_default();
            answers.push((path, body));
        }
        Report { generated, answers }
    }

    fn assert_report(Report { generated, answers }: Report) -> Result<(), String> {
        generated?;
        let expected = [
            "RoutesNamesSlugParams one",
            "RoutesNamesSlugAllParams one/two",
            "RoutesNamesSlugEditParams one/two",
            "RoutesNamesABTypeParams post",
            "RoutesNamesABType2Params post",
            "RoutesNamesByUserIdParams me",
            "do",
            "str",
        ];
        for ((path, body), expected) in answers.iter().zip(expected) {
            if body != expected {
                return Err(format!("{path}: expected {expected:?}, got {body:?}"));
            }
        }
        Ok(())
    }

    assert_report(produce().await)
}

// [spec:frosh:req:app.sitemap/test]
#[tokio::test]
async fn the_sitemap_lists_generated_routes() -> Result<(), String> {
    struct Report {
        generated: Result<(), String>,
        sitemap: String,
    }

    async fn produce() -> Report {
        let generated = regenerate();
        let app = App::<State>::new()
            .origin("https://example.com")
            .fs_routes(routes::build_fs_router())
            .sitemap(Sitemap::new());
        let sitemap = app.test_client().get("/sitemap.xml").send().await.0;
        Report {
            generated,
            sitemap: sitemap.into_body().into_string().await.unwrap_or_default(),
        }
    }

    fn assert_report(Report { generated, sitemap }: Report) -> Result<(), String> {
        generated?;
        let lists = |path: &str| sitemap.contains(&format!("<loc>https://example.com{path}</loc>"));
        for path in ["/", "/beside", "/listed/1", "/listed/2"] {
            if !lists(path) {
                return Err(format!("{path} is missing: {sitemap}"));
            }
        }
        // The first skips the app wrapper, and the others have no page.
        for path in ["/bare", "/do", "/methods"] {
            if lists(path) {
                return Err(format!("{path} does not belong there: {sitemap}"));
            }
        }
        Ok(())
    }

    assert_report(produce().await)
}

/// Names functions that exist, as the browser's island registry has to.
macro_rules! existing {
    ($($path:path),* $(,)?) => {
        [$({
            let _ = $path;
            stringify!($path)
        }),*]
    };
}

// [spec:frosh:req:islands.colocated-folders/test]
#[tokio::test]
async fn islands_beside_routes_have_one_module() -> Result<(), String> {
    struct Report {
        generated: Result<(), String>,
        page: String,
        registered: Vec<String>,
    }

    async fn produce() -> Report {
        let generated = regenerate();
        let project = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/generated_routes");
        let islands = frosh_build::discover_islands(&project).unwrap();
        let hydrate = |island: frosh_build::DiscoveredIsland| {
            let (module, name) = (island.module_path, island.component);
            format!("{module}::__frosh_hydrate_{name}")
        };
        let app = App::<State>::new().fs_routes(routes::build_fs_router());
        let page = app.test_client().get("/beside").send().await.0;
        Report {
            generated,
            page: page.into_body().into_string().await.unwrap_or_default(),
            registered: islands.into_iter().map(hydrate).collect(),
        }
    }

    fn assert_report(
        Report {
            generated,
            page,
            registered,
        }: Report,
    ) -> Result<(), String> {
        generated?;
        let existing = existing![
            routes::islands::_islands::banner::__frosh_hydrate_Banner,
            routes::names_slug_all_islands::_islands::søk::__frosh_hydrate_Search,
            routes::names_slug_all_islands::_islands::forms::TextField::__frosh_hydrate_TextField,
            routes::names_slug_all_islands::_islands::r#type::__frosh_hydrate_type_size,
        ];
        if registered != existing {
            return Err(format!(
                "the registry names other functions: {registered:?}"
            ));
        }
        for island in ["Banner", "TextField", "Search", "type_size"] {
            if !page.contains(&format!("data-frosh-island=\"{island}\"")) {
                return Err(format!("{island} is no island of the page: {page}"));
            }
        }
        Ok(())
    }

    assert_report(produce().await)
}
