use std::future::Future;

pub use futures_util::{SinkExt, StreamExt};
pub use poem::web::websocket::{Message as WsMessage, WebSocket, WebSocketStream};
use poem::{FromRequest, IntoResponse};

use crate::context::{Context, RouteResult};

impl<S: Clone + Send + Sync + 'static> Context<S> {
    // [spec:frosh:req:runtime-net.websocket-upgrade]
    pub async fn upgrade<F, Fut>(&self, on_upgrade: F) -> RouteResult
    where
        F: FnOnce(WebSocketStream) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let ws = WebSocket::from_request_without_body(self.req()).await?;
        Ok(ws.on_upgrade(on_upgrade).into_response())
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
    use crate::App;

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
}
