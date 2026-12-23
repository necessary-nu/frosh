#![cfg(not(target_arch = "wasm32"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use frosh::poem::listener::{Acceptor, Listener, TcpListener};
use frosh_cli::{BuildConfig, SystemRunner, run_build};
use kitchen_sink::app::build_kitchen_sink_app;

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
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

    write_silent_wav(&dist_dir.join("assets/silence.wav")).unwrap();

    let acceptor = TcpListener::bind("127.0.0.1:0")
        .into_acceptor()
        .await
        .unwrap();
    let addr = acceptor.local_addr()[0]
        .as_socket_addr()
        .unwrap()
        .to_owned();

    let static_dir = project.join("static");
    let endpoint = build_kitchen_sink_app(&static_dir, Some(&dist_dir), None).into_endpoint();
    let server_task = tokio::spawn(async move {
        let _ = frosh::poem::Server::new_with_acceptor(acceptor)
            .run(endpoint)
            .await;
    });

    let script = project.join("tests/browser_e2e.mjs");
    let base_url = format!("http://{addr}");
    let output = tokio::task::spawn_blocking(move || {
        Command::new("node")
            .arg(&script)
            .arg(&base_url)
            .output()
            .expect("spawn node browser.test.mjs")
    })
    .await
    .unwrap();

    server_task.abort();
    let _ = fs::remove_dir_all(&dist_dir);

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "Headless Chrome E2E failed (exit {:?}):\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}",
        output.status.code()
    );
    assert!(stdout.contains("ALL HEADLESS CHROME E2E CHECKS PASSED!"));
}
