#![cfg(not(target_arch = "wasm32"))]
//! Compiles and serves what `frosh gen` writes for `routes/`, which holds one
//! file for each way an application may export what a route file needs.

use std::path::Path;

use frosh::prelude::*;

pub mod shared;

#[rustfmt::skip]
mod routes;

#[derive(Clone, Default)]
pub struct State;

fn regenerate() -> Result<(), String> {
    let project = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/generated_routes");
    let module = project.join("routes/mod.rs");
    let compiled = std::fs::read_to_string(&module).map_err(|err| err.to_string())?;
    frosh_build::write_routes_module(&project, Some("crate::State"))
        .map_err(|err| err.to_string())?;
    let generated = std::fs::read_to_string(&module).map_err(|err| err.to_string())?;
    if generated != compiled {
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
