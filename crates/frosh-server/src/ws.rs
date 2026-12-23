use std::borrow::Cow;
use std::future::Future;

pub use futures_util::{SinkExt, StreamExt};
use poem::http::StatusCode;
use poem::web::websocket::WebSocketConfig;
pub use poem::web::websocket::{Message as WsMessage, WebSocket, WebSocketStream};
use poem::{FromRequest, IntoResponse, Response};

use crate::context::{Context, RouteResult};
use crate::security::{CsrfOriginVerified, UnreadableHeader, is_own_origin, single_value};

/// How much memory one socket may use, in bytes. Set it with
/// [`Context::with_ws_limits`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WsLimits {
    /// The largest message the client may send. A larger one ends the socket
    /// with an error. 1 MiB by default.
    pub max_message_size: usize,
    /// The most data kept for a client that is slow to read it. Sending fails
    /// beyond this, so it also caps the size of a message you send. 4 MiB by
    /// default.
    pub max_write_buffer_size: usize,
}

impl Default for WsLimits {
    fn default() -> Self {
        Self {
            max_message_size: 1024 * 1024,
            max_write_buffer_size: 4 * 1024 * 1024,
        }
    }
}

impl WsLimits {
    fn config(self) -> WebSocketConfig {
        let config = WebSocketConfig::default();
        let write_buffer_size = config.write_buffer_size.min(self.max_write_buffer_size / 2);
        config
            .max_message_size(Some(self.max_message_size))
            .max_frame_size(Some(self.max_message_size))
            .write_buffer_size(write_buffer_size)
            // tungstenite panics unless this is above the write buffer size.
            .max_write_buffer_size(self.max_write_buffer_size.max(write_buffer_size + 1))
    }
}

impl<S: Clone + Send + Sync + 'static> Context<S> {
    /// Replaces the default [`WsLimits`] for this request's socket, whichever
    /// method upgrades it. A middleware can call this before
    /// [`Context::next`] to set them for every socket behind it.
    // [spec:frosh:req:runtime-net.websocket-limits]
    pub fn with_ws_limits(mut self, limits: WsLimits) -> Self {
        self.req_mut().extensions_mut().insert(limits);
        self
    }

    // [spec:frosh:req:runtime-net.websocket-upgrade]
    pub async fn upgrade<F, Fut>(&self, on_upgrade: F) -> RouteResult
    where
        F: FnOnce(WebSocketStream) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.upgrade_with_protocols(std::iter::empty::<&'static str>(), on_upgrade)
            .await
    }

    /// Like [`Context::upgrade`], but answers with the first subprotocol the
    /// client offers that is in `protocols`. Browsers close a socket whose
    /// offered subprotocols all go unanswered.
    // [spec:frosh:req:runtime-net.websocket-subprotocols]
    // [spec:frosh:req:runtime-net.websocket-limits]
    // [spec:frosh:req:security.csrf+4]
    pub async fn upgrade_with_protocols<P, F, Fut>(
        &self,
        protocols: P,
        on_upgrade: F,
    ) -> RouteResult
    where
        P: IntoIterator,
        P::Item: Into<Cow<'static, str>>,
        F: FnOnce(WebSocketStream) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let protocols: Vec<Cow<'static, str>> = protocols.into_iter().map(Into::into).collect();
        let own_origin = match single_value(self.req().headers(), "origin") {
            Ok(None) => true,
            Ok(Some(origin)) => is_own_origin(self.req(), origin, &self.info().scheme),
            Err(UnreadableHeader) => false,
        };
        let verified = self.req().extensions().get::<CsrfOriginVerified>();
        if !own_origin && verified.is_none() {
            return Ok(Response::builder()
                .status(StatusCode::FORBIDDEN)
                .body("WebSocket origin mismatch"));
        }
        let ws = WebSocket::from_request_without_body(self.req()).await?;
        let limits = self.req().extensions().get::<WsLimits>();
        Ok(ws
            .protocols(protocols)
            .config(limits.copied().unwrap_or_default().config())
            .on_upgrade(on_upgrade)
            .into_response())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use futures_util::{SinkExt, StreamExt};
    use poem::Endpoint;
    use poem::listener::{Acceptor, Listener, TcpListener};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use tokio::task::JoinHandle;

    use super::{WebSocketStream, WsLimits, WsMessage};
    use crate::{App, Context, FsRoute, FsRouter, RouteResult};

    async fn connect(
        app: App<()>,
        path: &str,
        headers: &[(&str, &str)],
    ) -> (TcpStream, String, JoinHandle<std::io::Result<()>>) {
        let acceptor = TcpListener::bind("127.0.0.1:0")
            .into_acceptor()
            .await
            .unwrap();
        let addr = *acceptor.local_addr()[0].as_socket_addr().unwrap();
        let server =
            tokio::spawn(poem::Server::new_with_acceptor(acceptor).run(app.into_endpoint()));

        let extra: String = headers
            .iter()
            .map(|(name, value)| format!("{name}: {value}\r\n"))
            .collect();
        let request = format!(
            "GET {path} HTTP/1.1\r\n\
             Host: {addr}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Sec-WebSocket-Version: 13\r\n\
             {extra}\r\n"
        );
        let (stream, head) = tokio::time::timeout(Duration::from_secs(3), async {
            let mut stream = TcpStream::connect(addr).await.unwrap();
            stream.write_all(request.as_bytes()).await.unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(stream.read_u8().await.unwrap());
            }
            (stream, String::from_utf8(head).unwrap())
        })
        .await
        .unwrap();
        (stream, head, server)
    }

    async fn handshake(app: App<()>, path: &str, headers: &[(&str, &str)]) -> String {
        let (_stream, head, server) = connect(app, path, headers).await;
        server.abort();
        head
    }

    /// Sends `frames` over a new socket at `/ws`, then reads until the server
    /// ends it.
    async fn exchange(app: App<()>, frames: &[u8]) -> Vec<u8> {
        let (mut stream, _head, server) = connect(app, "/ws", &[]).await;
        let mut reply = Vec::new();
        tokio::time::timeout(Duration::from_secs(30), async {
            // A server that refuses a message resets the connection while it is
            // still being sent, so either half may fail here.
            let _ = stream.write_all(frames).await;
            let _ = stream.read_to_end(&mut reply).await;
        })
        .await
        .unwrap();
        server.abort();
        reply
    }

    async fn accept_socket(ctx: Context<()>) -> RouteResult {
        ctx.upgrade(|_socket| async {}).await
    }

    fn socket_file_route() -> FsRouter<()> {
        FsRouter::default().route(FsRoute::new("/live").get(accept_socket))
    }

    // [spec:frosh:req:runtime-net.upgrade-routing+1/test]
    #[tokio::test]
    async fn upgrades_reach_file_routes_beside_other_routes() -> Result<(), String> {
        struct Report {
            beside_static: String,
            beside_dynamic: String,
            beside_root_mount: String,
            under_base_path: String,
        }

        async fn produce() -> Report {
            let beside_static = App::new()
                .get("/health", |_ctx| async { "ok" })
                .fs_routes(socket_file_route());
            let beside_dynamic = App::new()
                .get("/items/:id", |_ctx| async { "item" })
                .fs_routes(socket_file_route());
            let beside_root_mount = App::new()
                .mount_app(
                    "/",
                    App::<()>::new()
                        .get("/admin", |_ctx| async { "admin" })
                        .not_found(|_ctx| async { "sub-app fallback" }),
                )
                .fs_routes(socket_file_route());
            let under_base_path = App::new()
                .base_path("/app")
                .get("/items/:id", |_ctx| async { "item" })
                .fs_routes(socket_file_route());
            Report {
                beside_static: handshake(beside_static, "/live", &[]).await,
                beside_dynamic: handshake(beside_dynamic, "/live", &[]).await,
                beside_root_mount: handshake(beside_root_mount, "/live", &[]).await,
                under_base_path: handshake(under_base_path, "/app/live", &[]).await,
            }
        }

        fn assert_report(
            Report {
                beside_static,
                beside_dynamic,
                beside_root_mount,
                under_base_path,
            }: Report,
        ) -> Result<(), String> {
            for (label, head) in [
                ("static route", beside_static),
                ("dynamic route", beside_dynamic),
                ("root mount", beside_root_mount),
                ("base path", under_base_path),
            ] {
                if !head.starts_with("HTTP/1.1 101 ") {
                    return Err(format!("{label}: expected an upgrade, got {head}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:runtime-net.upgrade-routing+1/test]
    #[tokio::test]
    async fn upgrades_prefer_registered_and_mounted_routes() -> Result<(), String> {
        struct Report {
            registered: String,
            mounted: String,
            mounted_file_route: String,
        }

        async fn produce() -> Report {
            let catch_all = || {
                FsRouter::default().route(FsRoute::new("/*rest").get(|_ctx| async { "file route" }))
            };
            let registered = App::new()
                .get("/live", accept_socket)
                .fs_routes(catch_all());
            let mounted = App::new()
                .mount_app("/sub", App::<()>::new().get("/live", accept_socket))
                .fs_routes(catch_all());
            let mounted_file_route = App::new()
                .mount_app("/sub", App::<()>::new().fs_routes(socket_file_route()))
                .fs_routes(catch_all());
            Report {
                registered: handshake(registered, "/live", &[]).await,
                mounted: handshake(mounted, "/sub/live", &[]).await,
                mounted_file_route: handshake(mounted_file_route, "/sub/live", &[]).await,
            }
        }

        fn assert_report(
            Report {
                registered,
                mounted,
                mounted_file_route,
            }: Report,
        ) -> Result<(), String> {
            for (label, head) in [
                ("registered route", registered),
                ("mounted route", mounted),
                ("mounted file route", mounted_file_route),
            ] {
                if !head.starts_with("HTTP/1.1 101 ") {
                    return Err(format!("{label}: expected an upgrade, got {head}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:runtime-net.websocket-subprotocols/test]
    #[tokio::test]
    async fn upgrade_negotiates_subprotocols_and_checks_origin() -> Result<(), String> {
        struct Report {
            preferred: String,
            unsupported: String,
            unoffered: String,
            cross_origin: String,
        }

        async fn produce() -> Report {
            let app = || {
                App::new().get("/live", |ctx| async move {
                    ctx.upgrade_with_protocols(["chat.v1", "chat.v2"], |_socket| async {})
                        .await
                })
            };
            let offer = |value| ("Sec-WebSocket-Protocol", value);
            Report {
                preferred: handshake(app(), "/live", &[offer("chat.v3, chat.v2, chat.v1")]).await,
                unsupported: handshake(app(), "/live", &[offer("chat.v3")]).await,
                unoffered: handshake(app(), "/live", &[]).await,
                cross_origin: handshake(
                    app(),
                    "/live",
                    &[offer("chat.v1"), ("Origin", "https://evil.example")],
                )
                .await,
            }
        }

        fn assert_report(
            Report {
                preferred,
                unsupported,
                unoffered,
                cross_origin,
            }: Report,
        ) -> Result<(), String> {
            let preferred = preferred.to_ascii_lowercase();
            if !preferred.contains("\r\nsec-websocket-protocol: chat.v2\r\n") {
                return Err(format!("expected chat.v2 to be selected, got {preferred}"));
            }
            for head in [unsupported, unoffered] {
                let head = head.to_ascii_lowercase();
                if !head.starts_with("http/1.1 101 ") || head.contains("sec-websocket-protocol") {
                    return Err(format!(
                        "expected an upgrade without a protocol, got {head}"
                    ));
                }
            }
            if !cross_origin.starts_with("HTTP/1.1 403 ") {
                return Err(format!("expected a cross-origin 403, got {cross_origin}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    const TEXT: u8 = 0x81;
    const BINARY: u8 = 0x82;
    const PING: u8 = 0x89;
    const PONG: u8 = 0x8a;

    fn masked_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
        let mask = [0x37u8, 0xfa, 0x21, 0x3d];
        let mut frame = Vec::with_capacity(14 + payload.len());
        frame.push(opcode);
        if payload.len() < 126 {
            frame.push(0x80 | payload.len() as u8);
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        }
        frame.extend_from_slice(&mask);
        for (idx, &byte) in payload.iter().enumerate() {
            frame.push(byte ^ mask[idx % 4]);
        }
        frame
    }

    // [spec:frosh:req:runtime-net.websocket-upgrade/test]
    #[tokio::test]
    async fn websocket_upgrade_rejects_bad_headers_and_echoes_frames() {
        let make_app = || {
            App::<()>::new().get("/ws", |ctx| async move {
                ctx.upgrade(|mut socket| async move {
                    while let Some(Ok(msg)) = socket.next().await {
                        if let WsMessage::Text(text) = msg {
                            let _ = socket.send(WsMessage::Text(format!("echo:{text}"))).await;
                            let _ = socket.close().await;
                            break;
                        }
                    }
                })
                .await
            })
        };

        let missing = make_app().test_client().get("/ws").send().await;
        assert!(missing.0.status().is_client_error());

        let invalid = make_app()
            .test_client()
            .get("/ws")
            .header("upgrade", "websocket")
            .header("connection", "upgrade")
            .header("sec-websocket-version", "99")
            .send()
            .await;
        assert!(invalid.0.status().is_client_error());

        let acceptor = TcpListener::bind("127.0.0.1:0")
            .into_acceptor()
            .await
            .unwrap();
        let addr = acceptor.local_addr()[0]
            .as_socket_addr()
            .unwrap()
            .to_owned();
        let server_app = make_app().into_endpoint();
        let server_task = tokio::spawn(async move {
            let _ = poem::Server::new_with_acceptor(acceptor)
                .run(server_app)
                .await;
        });

        let mut stream = tokio::time::timeout(Duration::from_secs(3), TcpStream::connect(addr))
            .await
            .unwrap()
            .unwrap();

        let handshake = format!(
            "GET /ws HTTP/1.1\r\n\
             Host: {addr}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        );
        stream.write_all(handshake.as_bytes()).await.unwrap();

        let mut head_buf = Vec::new();
        let mut byte = [0u8; 1];
        while !head_buf.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).await.unwrap();
            head_buf.push(byte[0]);
        }
        let head = String::from_utf8(head_buf).unwrap();
        assert!(head.starts_with("HTTP/1.1 101 "));
        assert!(
            head.to_ascii_lowercase()
                .contains("sec-websocket-accept: s3pplmbitxaq9kygzzhzrbk+xoo=")
        );

        let frame = masked_frame(TEXT, b"frosh");
        stream.write_all(&frame).await.unwrap();

        let mut header = [0u8; 2];
        stream.read_exact(&mut header).await.unwrap();
        assert_eq!(header[0], 0x81);
        let len = (header[1] & 0x7f) as usize;
        let mut payload = vec![0u8; len];
        stream.read_exact(&mut payload).await.unwrap();
        assert_eq!(String::from_utf8(payload).unwrap(), "echo:frosh");

        server_task.abort();
    }

    // [spec:frosh:req:runtime-net.websocket-limits/test]
    #[tokio::test]
    async fn websocket_limits_apply_to_both_upgrades() -> Result<(), String> {
        const MIB: usize = 1024 * 1024;

        struct Report {
            default_largest: Vec<u8>,
            default_oversized: Vec<u8>,
            raised: Vec<u8>,
            lowered_largest: Vec<u8>,
            lowered_oversized: Vec<u8>,
            from_middleware: Vec<u8>,
        }

        async fn reply_with_size(mut socket: WebSocketStream) {
            if let Some(Ok(WsMessage::Binary(data))) = socket.next().await {
                let _ = socket.send(WsMessage::Text(data.len().to_string())).await;
            }
        }

        async fn produce() -> Report {
            let defaults = || {
                App::new().get(
                    "/ws",
                    |ctx| async move { ctx.upgrade(reply_with_size).await },
                )
            };
            let raised = App::new().get("/ws", |ctx| async move {
                ctx.with_ws_limits(WsLimits {
                    max_message_size: 2 * MIB,
                    ..WsLimits::default()
                })
                .upgrade(reply_with_size)
                .await
            });
            let small = WsLimits {
                max_message_size: 10,
                max_write_buffer_size: 16,
            };
            let lowered = || {
                App::new().get("/ws", move |ctx| async move {
                    ctx.with_ws_limits(small)
                        .upgrade_with_protocols(["size.v1"], reply_with_size)
                        .await
                })
            };
            let from_middleware =
                defaults().use_middleware(move |ctx| ctx.with_ws_limits(small).next());
            let message = |bytes| masked_frame(BINARY, &vec![0; bytes]);
            Report {
                default_largest: exchange(defaults(), &message(MIB)).await,
                default_oversized: exchange(defaults(), &message(MIB + 1)).await,
                raised: exchange(raised, &message(MIB + 1)).await,
                lowered_largest: exchange(lowered(), &message(10)).await,
                lowered_oversized: exchange(lowered(), &message(11)).await,
                from_middleware: exchange(from_middleware, &message(11)).await,
            }
        }

        fn assert_report(
            Report {
                default_largest,
                default_oversized,
                raised,
                lowered_largest,
                lowered_oversized,
                from_middleware,
            }: Report,
        ) -> Result<(), String> {
            for (label, reply, size) in [
                ("1 MiB by default", default_largest, "1048576"),
                ("over 1 MiB with a raised limit", raised, "1048577"),
                ("10 bytes with a limit of 10", lowered_largest, "10"),
            ] {
                if reply.get(2..) != Some(size.as_bytes()) {
                    return Err(format!("{label}: expected the size {size}, got {reply:?}"));
                }
            }
            for (label, reply) in [
                ("over 1 MiB by default", default_oversized),
                ("11 bytes with a limit of 10", lowered_oversized),
                ("11 bytes with a limit from middleware", from_middleware),
            ] {
                if !reply.is_empty() {
                    return Err(format!("{label}: expected no reply, got {reply:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:runtime-net.websocket-limits/test]
    #[tokio::test]
    async fn unread_pongs_stop_at_the_write_buffer_limit() -> Result<(), String> {
        const PINGS: usize = 64 * 1024;

        struct Report {
            default_write_buffer: usize,
            pongs: usize,
        }

        fn app(limits: WsLimits, configured: Arc<AtomicUsize>) -> App<()> {
            App::new().get("/ws", move |ctx| {
                let configured = Arc::clone(&configured);
                async move {
                    ctx.with_ws_limits(limits)
                        .upgrade(move |mut socket| async move {
                            configured.store(
                                socket.get_config().max_write_buffer_size,
                                Ordering::Relaxed,
                            );
                            while let Some(Ok(WsMessage::Ping(_))) = socket.next().await {}
                            let _ = socket.flush().await;
                        })
                        .await
                }
            })
        }

        async fn produce() -> Report {
            let end = masked_frame(TEXT, b"end");
            let default_write_buffer = Arc::new(AtomicUsize::new(0));
            let defaults = app(WsLimits::default(), Arc::clone(&default_write_buffer));
            exchange(defaults, &end).await;

            let limits = WsLimits {
                max_write_buffer_size: 256 * 1024,
                ..WsLimits::default()
            };
            let mut frames = masked_frame(PING, &[0; 125]).repeat(PINGS);
            frames.extend_from_slice(&end);
            let reply = exchange(app(limits, Arc::default()), &frames).await;
            Report {
                default_write_buffer: default_write_buffer.load(Ordering::Relaxed),
                pongs: reply.chunks(127).filter(|frame| frame[0] == PONG).count(),
            }
        }

        fn assert_report(
            Report {
                default_write_buffer,
                pongs,
            }: Report,
        ) -> Result<(), String> {
            if default_write_buffer != 4 * 1024 * 1024 {
                return Err(format!(
                    "expected a default write buffer of 4 MiB, got {default_write_buffer}"
                ));
            }
            if !(1..PINGS).contains(&pongs) {
                return Err(format!(
                    "expected some of {PINGS} pongs to be dropped, got {pongs}"
                ));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    #[test]
    fn ws_upgrade_rejects_cross_origin_handshakes() -> Result<(), String> {
        struct Report {
            cross_origin_status: u16,
            downgrade_status: u16,
            same_origin_status: u16,
            allowed_origin_status: u16,
        }

        fn produce() -> Report {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                let app = App::<()>::new()
                    .trust_proxy(true)
                    .get(
                        "/ws",
                        |ctx| async move { ctx.upgrade(|_socket| async {}).await },
                    )
                    .test_client();

                let cross_origin_status = app
                    .get("/ws")
                    .header(poem::http::header::ORIGIN, "https://evil.example")
                    .header(poem::http::header::HOST, "good.example")
                    .send()
                    .await
                    .0
                    .status()
                    .as_u16();

                let downgrade_status = app
                    .get("/ws")
                    .header("x-forwarded-proto", "https")
                    .header(poem::http::header::ORIGIN, "http://good.example")
                    .header(poem::http::header::HOST, "good.example")
                    .send()
                    .await
                    .0
                    .status()
                    .as_u16();

                let same_origin_status = app
                    .get("/ws")
                    .header(poem::http::header::ORIGIN, "https://good.example")
                    .header(poem::http::header::HOST, "good.example")
                    .send()
                    .await
                    .0
                    .status()
                    .as_u16();

                let with_csrf = App::<()>::new()
                    .with(crate::csrf(
                        crate::CsrfConfig::default().allow_origin("https://partner.example"),
                    ))
                    .get(
                        "/ws",
                        |ctx| async move { ctx.upgrade(|_socket| async {}).await },
                    )
                    .test_client();

                let allowed_origin_status = with_csrf
                    .get("/ws")
                    .header(poem::http::header::UPGRADE, "websocket")
                    .header(poem::http::header::ORIGIN, "https://partner.example")
                    .header(poem::http::header::HOST, "good.example")
                    .send()
                    .await
                    .0
                    .status()
                    .as_u16();

                Report {
                    cross_origin_status,
                    downgrade_status,
                    same_origin_status,
                    allowed_origin_status,
                }
            })
        }

        fn assert_report(
            Report {
                cross_origin_status,
                downgrade_status,
                same_origin_status,
                allowed_origin_status,
            }: Report,
        ) -> Result<(), String> {
            let forbidden = poem::http::StatusCode::FORBIDDEN.as_u16();
            if cross_origin_status != forbidden {
                return Err(format!(
                    "cross-origin WS must return 403, got {cross_origin_status}"
                ));
            }
            if downgrade_status != forbidden {
                return Err(format!(
                    "scheme-downgrade WS must return 403, got {downgrade_status}"
                ));
            }
            if same_origin_status == forbidden {
                return Err("same-origin WS should pass origin check".to_owned());
            }
            if allowed_origin_status == forbidden {
                return Err("allow-listed WS origin should pass origin check".to_owned());
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:security.csrf+4/test]
    #[tokio::test]
    async fn upgrade_judges_origin_by_the_request_authority() -> Result<(), String> {
        type Headers = &'static [(&'static str, &'static [u8])];

        struct Report {
            cases: Vec<(&'static str, bool, u16)>,
        }

        async fn produce() -> Report {
            let requests: [(&str, bool, &str, Headers); 9] = [
                (
                    "same origin in the URI",
                    false,
                    "https://app.example/ws",
                    &[("origin", b"https://app.example")],
                ),
                (
                    "other origin than the URI",
                    true,
                    "https://app.example/ws",
                    &[
                        ("origin", b"https://evil.example"),
                        ("host", b"evil.example"),
                    ],
                ),
                (
                    "default port in Host",
                    false,
                    "/ws",
                    &[
                        ("origin", b"https://app.example"),
                        ("host", b"app.example:443"),
                    ],
                ),
                (
                    "unreadable origin",
                    true,
                    "/ws",
                    &[
                        ("origin", b"https://evil.example\xff"),
                        ("host", b"app.example"),
                    ],
                ),
                (
                    "two origins",
                    true,
                    "/ws",
                    &[
                        ("origin", b"https://app.example"),
                        ("origin", b"https://evil.example"),
                        ("host", b"app.example"),
                    ],
                ),
                (
                    "null origin",
                    true,
                    "/ws",
                    &[("origin", b"null"), ("host", b"app.example")],
                ),
                (
                    "another port",
                    true,
                    "/ws",
                    &[
                        ("origin", b"https://app.example:8443"),
                        ("host", b"app.example"),
                    ],
                ),
                (
                    "two hosts",
                    true,
                    "/ws",
                    &[
                        ("origin", b"https://evil.example"),
                        ("host", b"evil.example"),
                        ("host", b"app.example"),
                    ],
                ),
                ("no origin", false, "/ws", &[("host", b"app.example")]),
            ];
            let mut cases = Vec::new();
            for (label, refused, uri, headers) in requests {
                let mut head = poem::http::Request::get(uri);
                for (name, value) in headers {
                    head = head.header(*name, *value);
                }
                let app = App::new().get("/ws", accept_socket).into_endpoint();
                let request = crate::security::received_request(head, None, ());
                let response = app.get_response(request).await;
                cases.push((label, refused, response.status().as_u16()));
            }
            Report { cases }
        }

        fn assert_report(Report { cases }: Report) -> Result<(), String> {
            for (label, refused, status) in cases {
                if (status == 403) != refused {
                    return Err(format!("{label}: expected refusal {refused}, got {status}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
