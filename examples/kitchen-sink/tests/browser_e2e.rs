#![cfg(not(target_arch = "wasm32"))]

use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use frosh::App;
use frosh::poem::Server;
use frosh::poem::listener::{Acceptor, Listener, TcpListener};
use frosh::serde_json::Value;
use frosh_build::JsFrameworkAdapter;
use frosh_cli::{
    BuildConfig, BuildOutput, JsBundler, SystemRunner, bundle_js_islands, minify_client_js,
    run_build,
};
use kitchen_sink::app::{AppState, build_kitchen_sink_app};
use tokio::task::JoinHandle;

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Not a test, but the app as `frosh dev` runs it, for `browser_e2e.mjs` to
/// start: live reload depends on the environment the process begins with.
#[tokio::test]
async fn serve_dev_app() {
    let Ok(port) = std::env::var("DEV_APP_PORT") else {
        return;
    };
    build_kitchen_sink_app(&manifest_dir().join("static"), None, None)
        .listen(&format!("127.0.0.1:{port}"))
        .await
        .unwrap();
}

/// Four minutes of silence, too long for a browser to load ahead of a seek.
fn write_silent_wav(path: &Path) -> std::io::Result<()> {
    const BYTES_PER_SECOND: u32 = 88_200;
    const DATA_LEN: u32 = 240 * BYTES_PER_SECOND;

    let mut header = b"RIFF".to_vec();
    header.extend((36 + DATA_LEN).to_le_bytes());
    header.extend(b"WAVEfmt ");
    header.extend(16u32.to_le_bytes());
    header.extend([1, 0, 1, 0]);
    header.extend(44_100u32.to_le_bytes());
    header.extend(BYTES_PER_SECOND.to_le_bytes());
    header.extend([2, 0, 16, 0]);
    header.extend(b"data");
    header.extend(DATA_LEN.to_le_bytes());
    fs::write(path, &header)?;
    let file = fs::File::options().write(true).open(path)?;
    file.set_len(header.len() as u64 + u64::from(DATA_LEN))
}

/// A crate that gets a module `wasm_tests` must be added, or its tests never run.
const WASM_TESTED: [&str; 2] = ["frosh-core", "frosh-client"];

fn build_wasm_tests(out_dir: &Path) {
    let output = Command::new(env!("CARGO"))
        .args(["test", "--no-run", "--lib"])
        .args(["--target", "wasm32-unknown-unknown"])
        .args(["--message-format", "json-render-diagnostics"])
        .args(WASM_TESTED.map(|name| format!("--package={name}")))
        .current_dir(manifest_dir())
        .stderr(Stdio::inherit())
        .output()
        .expect("spawn cargo");
    assert!(output.status.success(), "the WASM tests must compile");
    let messages = String::from_utf8(output.stdout).unwrap();
    let messages = messages
        .lines()
        .map(|line| frosh::serde_json::from_str::<Value>(line).unwrap());
    let binaries: Vec<_> = messages
        .filter_map(|message| message["executable"].as_str().map(PathBuf::from))
        .collect();
    assert_eq!(binaries.len(), WASM_TESTED.len(), "{binaries:?}");
    for name in WASM_TESTED {
        let file_name = format!("{}-", name.replace('-', "_"));
        let is_of_crate = |path: &&PathBuf| {
            let file = path.file_name().unwrap().to_string_lossy();
            file.starts_with(&file_name)
        };
        let status = Command::new("wasm-bindgen")
            .arg(binaries.iter().find(is_of_crate).unwrap())
            .args(["--target", "web", "--no-typescript", "--out-name", "tests"])
            .arg("--out-dir")
            .arg(out_dir.join(name))
            .status()
            .expect("spawn wasm-bindgen");
        assert!(status.success(), "wasm-bindgen failed for {name}");
    }
}

/// The islands in `tests/components` come with npm packages, which Deno gets
/// when they are not in its cache, as Cargo does with crates.
fn bundle_components(out_dir: &Path) {
    let bundles = out_dir.with_extension("bundles");
    let found = bundle_js_islands(
        &manifest_dir().join("tests/components"),
        &bundles,
        JsBundler::Deno,
        JsFrameworkAdapter::Auto,
        false,
        &SystemRunner,
    );
    let found = found.expect("this test needs Deno to bundle the component islands");
    fs::create_dir_all(out_dir).unwrap();
    for (_, file) in found {
        fs::copy(&file, out_dir.join(file.file_name().unwrap())).unwrap();
    }
    fs::remove_dir_all(bundles).unwrap();
}

/// Copies `build` to `dist_dir`, with the scripts that a release would serve.
fn copy_with_minified_scripts(build: &BuildOutput, dist_dir: &Path) {
    let runtime = build.pkg_dir.with_file_name("runtime.js");
    let glue = build.pkg_dir.join("kitchen_sink.js");
    minify_client_js(&runtime, &glue, JsBundler::Deno, &SystemRunner)
        .expect("this test needs Deno to minify the scripts");
    for (url, entry) in &build.manifest.entries {
        let served = Path::new("assets").join(&entry.hashed_path[1..]);
        let file = match url.as_str() {
            "/_frosh/runtime.js" => &runtime,
            "/_frosh/kitchen_sink.js" => &glue,
            url if url.starts_with("/_frosh/snippets/") => continue,
            _ => &build.manifest_path.with_file_name(&served),
        };
        let copy = dist_dir.join(served);
        fs::create_dir_all(copy.parent().unwrap()).unwrap();
        fs::copy(file, copy).unwrap();
    }
    let manifest = build.manifest_path.file_name().unwrap();
    fs::copy(&build.manifest_path, dist_dir.join(manifest)).unwrap();
}

async fn serve(app: App<AppState>) -> (SocketAddr, JoinHandle<()>) {
    let acceptor = TcpListener::bind("127.0.0.1:0")
        .into_acceptor()
        .await
        .unwrap();
    let addr = *acceptor.local_addr()[0].as_socket_addr().unwrap();
    let endpoint = app.into_endpoint();
    let server = tokio::spawn(async move {
        let _ = Server::new_with_acceptor(acceptor).run(endpoint).await;
    });
    (addr, server)
}

// [spec:frosh:req:kitchen-sink.browser-e2e/test]
#[tokio::test]
async fn live_frosh_build_and_headless_chrome_e2e() {
    let chrome = std::env::var("CHROME_BIN")
        .unwrap_or_else(|_| "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".into());
    assert!(
        Path::new(&chrome).is_file(),
        "Chrome binary not found at {chrome}; set CHROME_BIN to run browser E2E"
    );

    let project = manifest_dir();
    let dist_dir = std::env::temp_dir().join(format!("frosh_e2e_dist_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dist_dir);

    let mut cfg = BuildConfig::for_project(&project);
    cfg.out_dir = dist_dir.clone();
    cfg.release = false;
    cfg.embed = false;

    let build_out = run_build(&cfg, &SystemRunner).expect("real frosh build must succeed");
    assert!(build_out.manifest_path.is_file());
    assert!(
        build_out
            .manifest
            .entries
            .contains_key("/_frosh/kitchen_sink_bg.wasm")
    );
    assert!(
        build_out
            .manifest
            .entries
            .contains_key("/_frosh/kitchen_sink.js")
    );
    assert!(
        build_out
            .manifest
            .entries
            .contains_key("/_frosh/runtime.js")
    );

    let minified_dir = dist_dir.with_extension("minified");
    copy_with_minified_scripts(&build_out, &minified_dir);
    write_silent_wav(&dist_dir.join("assets/silence.wav")).unwrap();
    build_wasm_tests(&dist_dir.join("assets/wasm-tests"));
    bundle_components(&dist_dir.join("assets/components"));

    let static_dir = project.join("static");
    let app = |dist_dir| build_kitchen_sink_app(&static_dir, Some(dist_dir), None);
    let (at_root, root_server) = serve(app(&dist_dir)).await;
    let (below_base_path, base_path_server) = serve(app(&minified_dir).base_path("/app")).await;

    let script = project.join("tests/browser_e2e.mjs");
    let output = tokio::task::spawn_blocking(move || {
        Command::new("node")
            .arg(&script)
            .arg(format!("http://{at_root}"))
            .arg(format!("http://{below_base_path}/app"))
            .args(WASM_TESTED)
            .env("DEV_APP_BIN", std::env::current_exe().unwrap())
            .output()
            .expect("spawn node browser_e2e.mjs")
    })
    .await
    .unwrap();

    root_server.abort();
    base_path_server.abort();
    for dir in [dist_dir, minified_dir] {
        let _ = fs::remove_dir_all(dir);
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "Headless Chrome E2E failed (exit {:?}):\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}",
        output.status.code()
    );
    assert!(stdout.contains("ALL HEADLESS CHROME E2E CHECKS PASSED!"));
}
