use std::borrow::Cow;
use std::future::Future;

pub use futures_util::{SinkExt, StreamExt};
use poem::http::{StatusCode, header};
pub use poem::web::websocket::{Message as WsMessage, WebSocket, WebSocketStream};
use poem::{FromRequest, IntoResponse, Response};

use crate::context::{Context, RouteResult};
use crate::security::{CsrfOriginVerified, origin_matches_host};

impl<S: Clone + Send + Sync + 'static> Context<S> {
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
        if self
            .req()
            .extensions()
            .get::<CsrfOriginVerified>()
            .is_none()
            && let Some(origin) = self
                .req()
                .headers()
                .get(header::ORIGIN)
                .and_then(|v| v.to_str().ok())
        {
            let host = self
                .req()
                .headers()
                .get(header::HOST)
                .and_then(|v| v.to_str().ok());
            if !host.is_some_and(|h| origin_matches_host(origin, h, &self.info().scheme)) {
                return Ok(Response::builder()
                    .status(StatusCode::FORBIDDEN)
                    .body("WebSocket origin mismatch"));
            }
        }
        let ws = WebSocket::from_request_without_body(self.req()).await?;
        Ok(ws
            .protocols(protocols)
            .on_upgrade(on_upgrade)
            .into_response())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use futures_util::{SinkExt, StreamExt};
    use poem::listener::{Acceptor, Listener, TcpListener};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    use super::WsMessage;
    use crate::{App, Context, FsRoute, FsRouter, RouteResult};

    async fn handshake(app: App<()>, path: &str, headers: &[(&str, &str)]) -> String {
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
        let head = tokio::time::timeout(Duration::from_secs(3), async {
            let mut stream = TcpStream::connect(addr).await.unwrap();
            stream.write_all(request.as_bytes()).await.unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(stream.read_u8().await.unwrap());
            }
            String::from_utf8(head).unwrap()
        })
        .await
        .unwrap();
        server.abort();
        head
    }

    async fn accept_socket(ctx: Context<()>) -> RouteResult {
        ctx.upgrade(|_socket| async {}).await
    }

    fn socket_file_route() -> FsRouter<()> {
        FsRouter::default().route(FsRoute::new("/live").get(accept_socket))
    }

    // [spec:frosh:req:runtime-net.upgrade-routing/test]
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

    // [spec:frosh:req:runtime-net.upgrade-routing/test]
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

    fn build_masked_text_frame(payload: &[u8]) -> Vec<u8> {
        let mask = [0x37u8, 0xfa, 0x21, 0x3d];
        let mut frame = Vec::with_capacity(6 + payload.len());
        frame.push(0x81);
        frame.push(0x80 | (payload.len() as u8));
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

        let frame = build_masked_text_frame(b"frosh");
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
}
