#![cfg(not(target_arch = "wasm32"))]

use std::cell::RefCell;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use frosh::poem::http::{StatusCode, header};
use frosh::poem::listener::{Acceptor, Listener, TcpListener};
use frosh::prelude::*;
use frosh_cli::{BuildConfig, CommandRunner, CommandSpec, JsBundler, run_build};
use kitchen_sink::app::build_kitchen_sink_app;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn static_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("static")
}

fn extract_state_json(html: &str) -> Value {
    let marker = "<script id=\"__FROSH_STATE__\" type=\"application/json\">";
    let start = html.find(marker).expect("missing __FROSH_STATE__") + marker.len();
    let end = html[start..].find("</script>").unwrap() + start;
    serde_json::from_str(&html[start..end]).unwrap()
}

struct PackagingStubRunner {
    commands: RefCell<Vec<CommandSpec>>,
}

impl CommandRunner for PackagingStubRunner {
    fn run(&self, spec: &CommandSpec) -> io::Result<()> {
        self.commands.borrow_mut().push(spec.clone());
        if spec.program == "wasm-bindgen"
            && let Some(pos) = spec.args.iter().position(|a| a == "--out-dir")
        {
            let out = PathBuf::from(&spec.args[pos + 1]);
            fs::create_dir_all(&out)?;
            fs::write(out.join("kitchen_sink.js"), b"export default function() {}")?;
            fs::write(out.join("kitchen_sink_bg.wasm"), b"\0asm\x01\0\0\0")?;
        }
        Ok(())
    }
}

// [spec:frosh:req:kitchen-sink.fresh2-parity/test]
#[tokio::test]
async fn kitchen_sink_verifies_ssr_islands_partials_and_routing() {
    let spans: Arc<Mutex<Vec<SpanRecord>>> = Arc::new(Mutex::new(Vec::new()));
    let client =
        build_kitchen_sink_app(&static_dir(), None, Some(Arc::clone(&spans))).test_client();

    let incoming_tp = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
    let res = client
        .get("/")
        .header("traceparent", incoming_tp)
        .send()
        .await;
    res.assert_status_is_ok();
    res.assert_header("x-frosh-example", "kitchen-sink");
    assert!(res.0.headers().contains_key("content-security-policy"));
    assert!(res.0.headers().contains_key("traceparent"));

    let html = res.0.into_body().into_string().await.unwrap();
    assert!(html.contains("<title>Frosh Kitchen Sink</title>"));
    assert!(!html.contains("<title>Frosh Default</title>"));
    assert!(html.contains("<div class=\"site-layout\">"));
    assert!(html.contains("data-current=\"true\""));
    assert!(html.contains("aria-current=\"page\""));
    assert!(html.contains("name=\"_frosh_csrf\""));
    assert!(html.contains("/styles.css?__frosh="));
    assert!(html.contains("src=\"/logo.svg?__frosh="));
    assert!(html.contains("data-frosh-disable-lock=\"true\""));
    assert!(html.contains("<tbody data-frosh-island=\"TableRows\""));
    assert!(html.contains("data-frosh-island=\"OuterCard\""));
    assert!(html.contains("<template data-frosh-slot=\"0\">"));
    assert!(html.contains("Server slot body"));
    assert!(html.contains("positive"));
    assert!(html.contains("islands"));
    assert!(html.contains("partials"));

    let state = extract_state_json(&html);
    assert_eq!(state["signals"]["ks_shared"], 10);
    let islands = state["islands"].as_array().unwrap();
    let names: Vec<&str> = islands
        .iter()
        .map(|i| i["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"Counter"));
    assert!(names.contains(&"TableRows"));
    assert!(names.contains(&"OuterCard"));
    assert!(names.contains(&"SlotShell"));
    assert!(names.contains(&"SignalDisplay"));
    assert!(names.contains(&"SignalTrigger"));
    assert_eq!(
        names.iter().filter(|&&n| n == "Counter").count(),
        2,
        "hero Counter + slot-nested Counter only (OuterCard inner Counter is not separately hydrated)"
    );

    let blog = client.get("/blog/fresh-2-parity").send().await;
    blog.assert_status_is_ok();
    let blog_html = blog.0.into_body().into_string().await.unwrap();
    assert!(blog_html.contains("Post: fresh-2-parity"));
    assert!(blog_html.contains("Trace: fs-mw-1,fs-mw-2"));

    let blog_405 = client.delete("/blog/fresh-2-parity").send().await;
    blog_405.assert_status(StatusCode::METHOD_NOT_ALLOWED);
    blog_405.assert_text("blog-error:405").await;

    let docs = client.get("/docs/getting-started/islands").send().await;
    docs.assert_status_is_ok();
    let docs_html = docs.0.into_body().into_string().await.unwrap();
    assert!(docs_html.contains("getting-started/islands"));

    let admin = client.get("/admin/status").send().await;
    admin.assert_status_is_ok();
    admin
        .assert_text("<div class=\"admin-shell\">admin-ok</div>")
        .await;

    let missing = client.get("/does-not-exist").send().await;
    missing.assert_status(StatusCode::NOT_FOUND);
    missing
        .assert_text("kitchen-sink-404:/does-not-exist")
        .await;

    let redir = client.get("/redirect-check").send().await;
    redir.assert_status(StatusCode::FOUND);
    redir.assert_header(header::LOCATION, "/");

    let slash = client.get("/about/").send().await;
    slash.assert_status(StatusCode::PERMANENT_REDIRECT);
    slash.assert_header(header::LOCATION, "/about");

    let async_res = client.get("/async-page").send().await;
    async_res.assert_status_is_ok();
    let async_html = async_res.0.into_body().into_string().await.unwrap();
    assert!(async_html.contains("Loaded asynchronously"));
    assert!(async_html.contains("<title>Async Ready</title>"));

    let stream_res = client.get("/stream").send().await;
    stream_res.assert_status_is_ok();
    let stream_html = stream_res.0.into_body().into_string().await.unwrap();
    assert!(stream_html.contains("Streaming Page"));
    assert!(stream_html.contains("Streamed!"));

    let partial_res = client
        .get("/partials")
        .header("frosh-partial", "true")
        .send()
        .await;
    partial_res.assert_status_is_ok();
    partial_res.assert_header(header::VARY, "Frosh-Partial");
    let partial_html = partial_res.0.into_body().into_string().await.unwrap();
    assert!(partial_html.contains("<!--frosh-partial:feed:append-->"));
    assert!(partial_html.contains("data-frosh-head-delta"));
    assert!(!partial_html.contains("outside-partial"));
    let partial_state = extract_state_json(&partial_html);
    assert_eq!(partial_state["islands"].as_array().unwrap().len(), 1);
    assert_eq!(partial_state["islands"][0]["key"], "inside-partial");

    let recorded = spans.lock().unwrap();
    assert!(!recorded.is_empty());
    assert_eq!(recorded[0].service_name, "frosh-kitchen-sink");
    assert_eq!(recorded[0].trace_id, "4bf92f3577b34da6a3ce929d0e0e4736");
}

#[tokio::test]
async fn kitchen_sink_verifies_assets_security_ws_and_packaging() {
    let client = build_kitchen_sink_app(&static_dir(), None, None).test_client();

    let asset_res = client.get("/logo.svg").send().await;
    asset_res.assert_status_is_ok();
    let etag = asset_res
        .0
        .headers()
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let not_mod = client
        .get("/logo.svg")
        .header(header::IF_NONE_MATCH, etag)
        .send()
        .await;
    not_mod.assert_status(StatusCode::NOT_MODIFIED);

    let embedded = client.get("/embedded.txt").send().await;
    embedded.assert_status_is_ok();
    embedded.assert_text("embedded-payload").await;

    let csrf_block = client
        .post("/submit")
        .header(header::ORIGIN, "https://evil.example")
        .header(header::HOST, "localhost:3000")
        .send()
        .await;
    csrf_block.assert_status(StatusCode::FORBIDDEN);

    let filtered = App::<()>::new()
        .trust_proxy(true)
        .with(ip_filter(
            IpFilterConfig::default().allow("10.0.0.0/8".parse().unwrap()),
        ))
        .get("/internal", |_ctx| async { "ok" })
        .test_client();
    filtered
        .get("/internal")
        .header("x-forwarded-for", "10.1.2.3")
        .send()
        .await
        .assert_status_is_ok();
    filtered
        .get("/internal")
        .header("x-forwarded-for", "198.51.100.7")
        .send()
        .await
        .assert_status(StatusCode::FORBIDDEN);

    let ws_bad = client.get("/ws").send().await;
    assert!(ws_bad.0.status().is_client_error());

    let acceptor = TcpListener::bind("127.0.0.1:0")
        .into_acceptor()
        .await
        .unwrap();
    let addr = acceptor.local_addr()[0]
        .as_socket_addr()
        .unwrap()
        .to_owned();
    let server_ep = build_kitchen_sink_app(&static_dir(), None, None).into_endpoint();
    let task = tokio::spawn(async move {
        let _ = frosh::poem::Server::new_with_acceptor(acceptor)
            .run(server_ep)
            .await;
    });

    let mut stream = tokio::time::timeout(Duration::from_secs(3), TcpStream::connect(addr))
        .await
        .unwrap()
        .unwrap();
    let req = format!(
        "GET /ws HTTP/1.1\r\nHost: {addr}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    let mut b = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut b).await.unwrap();
        buf.push(b[0]);
    }
    let head = String::from_utf8(buf).unwrap();
    assert!(
        head.starts_with("HTTP/1.1 101 "),
        "unexpected ws head: {head}"
    );

    let mask = [0x12u8, 0x34, 0x56, 0x78];
    let payload = b"ping";
    let mut frame = vec![0x81, 0x80 | (payload.len() as u8)];
    frame.extend_from_slice(&mask);
    for (i, &byte) in payload.iter().enumerate() {
        frame.push(byte ^ mask[i % 4]);
    }
    stream.write_all(&frame).await.unwrap();

    let mut hdr = [0u8; 2];
    stream.read_exact(&mut hdr).await.unwrap();
    let mut echo = vec![0u8; (hdr[1] & 0x7f) as usize];
    stream.read_exact(&mut echo).await.unwrap();
    assert_eq!(String::from_utf8(echo).unwrap(), "ks-echo:ping");
    task.abort();

    let out_dir = std::env::temp_dir().join(format!("frosh_ks_dist_{}", std::process::id()));
    let _ = fs::remove_dir_all(&out_dir);
    let mut cfg = BuildConfig::for_project(env!("CARGO_MANIFEST_DIR"));
    cfg.out_dir = out_dir.clone();
    cfg.release = true;
    cfg.embed = true;
    cfg.js_bundler = JsBundler::CopyEsm;
    let runner = PackagingStubRunner {
        commands: RefCell::new(Vec::new()),
    };
    let output = run_build(&cfg, &runner).unwrap();
    assert!(output.manifest.entries.contains_key("/logo.svg"));
    assert!(output.manifest.entries.contains_key("/_frosh/runtime.js"));
    assert!(
        output
            .manifest
            .entries
            .contains_key("/_frosh/kitchen_sink_bg.wasm")
    );
    let embed_mod = fs::read_to_string(output.embedded_module_path.unwrap()).unwrap();
    assert!(embed_mod.contains("include_bytes!("));
    let _ = fs::remove_dir_all(&out_dir);
}

// [spec:frosh:req:kitchen-sink.fresh2-parity/test]
#[tokio::test]
async fn kitchen_sink_guards_its_forms_and_responses() -> Result<(), String> {
    struct Report {
        partner: Option<String>,
        stranger: Option<String>,
        without_token: u16,
        with_token: u16,
        admin_policies: Vec<String>,
    }

    async fn produce() -> Report {
        let client = build_kitchen_sink_app(&static_dir(), None, None).test_client();
        let allowed_origin = async |origin: &str| {
            let request = client.get("/logo.svg").header(header::ORIGIN, origin);
            let response = request.send().await.0;
            let allowed = response.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN);
            allowed.map(|v| v.to_str().unwrap().to_owned())
        };
        let submit = async |body: String| {
            let request = client
                .post("/admin/settings")
                .content_type("application/x-www-form-urlencoded");
            let request = request
                .header(header::HOST, "app.example")
                .header(header::ORIGIN, "https://app.example")
                .header(header::COOKIE, format!("_frosh_csrf={}", "0f".repeat(16)));
            request.body(body).send().await.0.status().as_u16()
        };
        let admin = client.get("/admin/settings").send().await.0;
        let admin_policies = admin.headers().get_all(header::CONTENT_SECURITY_POLICY);
        let admin_policies = admin_policies
            .iter()
            .map(|v| v.to_str().unwrap().to_owned());
        Report {
            admin_policies: admin_policies.collect(),
            partner: allowed_origin("https://partner.example").await,
            stranger: allowed_origin("https://evil.example").await,
            without_token: submit(String::new()).await,
            with_token: submit(format!("_frosh_csrf={}", "0f".repeat(16))).await,
        }
    }

    fn assert_report(
        Report {
            partner,
            stranger,
            without_token,
            with_token,
            admin_policies,
        }: Report,
    ) -> Result<(), String> {
        if partner.as_deref() != Some("https://partner.example") {
            return Err(format!("the partner must be admitted, got {partner:?}"));
        }
        if stranger.is_some() {
            return Err(format!("no other site is admitted, got {stranger:?}"));
        }
        if (without_token, with_token) != (403, 200) {
            return Err(format!(
                "a form needs its token: {without_token} without, {with_token} with"
            ));
        }
        let mut nonces = admin_policies
            .iter()
            .filter_map(|policy| policy.split_once("'nonce-")?.1.split('\'').next());
        if admin_policies.len() != 2 || nonces.next() != nonces.next() {
            return Err(format!(
                "expected two policies with one nonce: {admin_policies:?}"
            ));
        }
        Ok(())
    }

    assert_report(produce().await)
}
