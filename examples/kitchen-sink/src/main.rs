#[cfg(not(target_arch = "wasm32"))]
#[tokio::main]
async fn main() -> std::io::Result<()> {
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let static_dir = manifest_dir.join("static");
    let dist_dir = manifest_dir.join("dist");
    let app = kitchen_sink::app::build_kitchen_sink_app(
        &static_dir,
        dist_dir.is_dir().then_some(dist_dir.as_path()),
        None,
    );
    app.listen("127.0.0.1:3000").await
}

#[cfg(target_arch = "wasm32")]
fn main() {}
