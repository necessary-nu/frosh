#[cfg(not(target_arch = "wasm32"))]
#[tokio::main]
async fn main() -> std::io::Result<()> {
    let static_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("static");
    let app = kitchen_sink::app::build_kitchen_sink_app(&static_dir, None);
    app.listen("127.0.0.1:3000").await
}

#[cfg(target_arch = "wasm32")]
fn main() {}
