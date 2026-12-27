use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::Arc;

use futures_util::{SinkExt as _, StreamExt as _};
use poem::endpoint::BoxEndpoint;
use poem::http::uri::Scheme;
use poem::http::{HeaderName, HeaderValue, header};
use poem::listener::Acceptor;
use poem::web::{LocalAddr, RemoteAddr};
use poem::{Addr, Endpoint, Request, Response, Result as PoemResult, Server};
use tokio::io::DuplexStream;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message as TungMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::{WebSocketStream, client_async};
use url::Url;

use super::cookies::CookieJar;
use super::http::{HttpDriver, PendingBodyStream};
use crate::clock::TestClock;

/// A single WebSocket frame received from a [`TestWebSocket`].
// [spec:frosh:req:testing.realtime-and-files]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TestWsMessage {
    Text(String),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close(Option<(u16, String)>),
}

struct SharedEndpoint(Arc<BoxEndpoint<'static>>);

impl Endpoint for SharedEndpoint {
    type Output = Response;

    async fn call(&self, req: Request) -> PoemResult<Self::Output> {
        self.0.call(req).await
    }
}

struct SingleDuplexAcceptor {
    stream: Option<DuplexStream>,
    local: LocalAddr,
}

impl Acceptor for SingleDuplexAcceptor {
    type Io = DuplexStream;

    fn local_addr(&self) -> Vec<LocalAddr> {
        vec![self.local.clone()]
    }

    async fn accept(&mut self) -> std::io::Result<(Self::Io, LocalAddr, RemoteAddr, Scheme)> {
        if let Some(stream) = self.stream.take() {
            let sock: SocketAddr = "127.0.0.1:0".parse().expect("valid static socket addr");
            return Ok((
                stream,
                self.local.clone(),
                RemoteAddr(Addr::SocketAddr(sock)),
                Scheme::HTTP,
            ));
        }
        std::future::pending().await
    }
}

/// Portless in-memory WebSocket client connected to a Frosh `App<S>` via a
/// `tokio::io::duplex` pipe (no TCP sockets or OS ports).
// [spec:frosh:req:testing.realtime-and-files]
pub struct TestWebSocket {
    socket: WebSocketStream<DuplexStream>,
    rt: Arc<tokio::runtime::Runtime>,
    server: JoinHandle<std::io::Result<()>>,
    headers: Vec<(String, String)>,
    protocol: Option<String>,
}

impl TestWebSocket {
    pub(crate) fn connect(
        driver: &HttpDriver,
        url: &Url,
        protocols: &[&str],
        extra_headers: &[(&str, &str)],
        cookies: Option<&mut CookieJar>,
        clock: Option<&TestClock>,
    ) -> Result<Self, String> {
        let mut ws_url = url.clone();
        let _ = ws_url.set_scheme("ws");
        let mut req = ws_url
            .as_str()
            .into_client_request()
            .map_err(|err| format!("invalid WebSocket URL `{url}`: {err}"))?;

        if !protocols.is_empty()
            && let Ok(val) = HeaderValue::from_str(&protocols.join(", "))
        {
            req.headers_mut()
                .insert(header::SEC_WEBSOCKET_PROTOCOL, val);
        }
        let has_origin = extra_headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("origin"));
        if !has_origin {
            let origin = url.origin().ascii_serialization();
            if origin != "null"
                && let Ok(val) = HeaderValue::from_str(&origin)
            {
                req.headers_mut().insert(header::ORIGIN, val);
            }
        }
        if let (Some(jar), Some(clk)) = (cookies, clock)
            && let Some(cookie_hdr) = jar.header_for(url, clk)
            && let Ok(val) = HeaderValue::from_str(&cookie_hdr)
        {
            req.headers_mut().insert(header::COOKIE, val);
        }
        for (name, value) in extra_headers {
            if let (Ok(hn), Ok(hv)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_str(value),
            ) {
                req.headers_mut().insert(hn, hv);
            }
        }

        let endpoint = driver.endpoint();
        let rt = driver.runtime();

        let fut = async move {
            let (client_io, server_io) = tokio::io::duplex(64 * 1024);
            let sock: SocketAddr = "127.0.0.1:0".parse().expect("valid static socket addr");
            let acceptor = SingleDuplexAcceptor {
                stream: Some(server_io),
                local: LocalAddr(Addr::SocketAddr(sock)),
            };
            let server =
                tokio::spawn(Server::new_with_acceptor(acceptor).run(SharedEndpoint(endpoint)));
            match client_async(req, client_io).await {
                Ok((socket, resp)) => {
                    let headers: Vec<(String, String)> = resp
                        .headers()
                        .iter()
                        .filter_map(|(k, v)| {
                            Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned()))
                        })
                        .collect();
                    let protocol = resp
                        .headers()
                        .get(header::SEC_WEBSOCKET_PROTOCOL)
                        .and_then(|v| v.to_str().ok())
                        .map(ToOwned::to_owned);
                    Ok((socket, server, headers, protocol))
                }
                Err(err) => {
                    server.abort();
                    Err(format!("WebSocket handshake failed: {err}"))
                }
            }
        };

        let (socket, server, headers, protocol) = block_on_driver(&rt, fut)?;
        Ok(Self {
            socket,
            rt,
            server,
            headers,
            protocol,
        })
    }

    pub fn protocol(&self) -> Option<&str> {
        self.protocol.as_deref()
    }

    pub fn headers(&self) -> &[(String, String)] {
        &self.headers
    }

    pub fn send_text(&mut self, text: impl Into<String>) -> Result<(), String> {
        let msg = TungMessage::Text(text.into().into());
        let rt = Arc::clone(&self.rt);
        block_on_driver(&rt, async {
            self.socket
                .send(msg)
                .await
                .map_err(|err| format!("WebSocket send_text failed: {err}"))
        })
    }

    pub fn send_binary(&mut self, bytes: impl Into<Vec<u8>>) -> Result<(), String> {
        let msg = TungMessage::Binary(bytes.into().into());
        let rt = Arc::clone(&self.rt);
        block_on_driver(&rt, async {
            self.socket
                .send(msg)
                .await
                .map_err(|err| format!("WebSocket send_binary failed: {err}"))
        })
    }

    pub fn send_ping(&mut self, data: impl Into<Vec<u8>>) -> Result<(), String> {
        let msg = TungMessage::Ping(data.into().into());
        let rt = Arc::clone(&self.rt);
        block_on_driver(&rt, async {
            self.socket
                .send(msg)
                .await
                .map_err(|err| format!("WebSocket send_ping failed: {err}"))
        })
    }

    /// Receives the next WebSocket frame, or `Ok(None)` when the socket closes.
    pub fn recv(&mut self) -> Result<Option<TestWsMessage>, String> {
        let rt = Arc::clone(&self.rt);
        block_on_driver(&rt, async {
            match self.socket.next().await {
                None => Ok(None),
                Some(Ok(TungMessage::Text(s))) => Ok(Some(TestWsMessage::Text(s.to_string()))),
                Some(Ok(TungMessage::Binary(b))) => Ok(Some(TestWsMessage::Binary(b.to_vec()))),
                Some(Ok(TungMessage::Ping(p))) => Ok(Some(TestWsMessage::Ping(p.to_vec()))),
                Some(Ok(TungMessage::Pong(p))) => Ok(Some(TestWsMessage::Pong(p.to_vec()))),
                Some(Ok(TungMessage::Close(frame))) => Ok(Some(TestWsMessage::Close(
                    frame.map(|f| (u16::from(f.code), f.reason.to_string())),
                ))),
                Some(Ok(TungMessage::Frame(_))) => Ok(None),
                Some(Err(err)) => Err(format!("WebSocket recv failed: {err}")),
            }
        })
    }

    /// Receives the next text frame, returning an error on close or non-text frames.
    pub fn recv_text(&mut self) -> Result<String, String> {
        match self.recv()? {
            Some(TestWsMessage::Text(text)) => Ok(text),
            other => Err(format!("expected WebSocket text frame, got {other:?}")),
        }
    }

    pub fn close(&mut self) -> Result<(), String> {
        let rt = Arc::clone(&self.rt);
        block_on_driver(&rt, async {
            self.socket
                .close(None)
                .await
                .map_err(|err| format!("WebSocket close failed: {err}"))
        })
    }
}

impl Drop for TestWebSocket {
    fn drop(&mut self) {
        self.server.abort();
    }
}

/// One decoded Server-Sent Event from a [`TestEventSource`].
// [spec:frosh:req:testing.realtime-and-files]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SseEvent {
    pub event: String,
    pub data: String,
    pub id: Option<String>,
    pub retry: Option<u64>,
}

/// Portless in-memory Server-Sent Events client reading incrementally from a
/// Frosh `text/event-stream` route.
// [spec:frosh:req:testing.realtime-and-files]
pub struct TestEventSource {
    status: u16,
    headers: Vec<(String, String)>,
    stream: Option<PendingBodyStream>,
    buffer: String,
    pending: VecDeque<SseEvent>,
    cur_event: Option<String>,
    cur_data: Vec<String>,
    cur_id: Option<String>,
    cur_retry: Option<u64>,
}

impl TestEventSource {
    pub(crate) fn connect(
        driver: &HttpDriver,
        url: Url,
        extra_headers: &[(&str, &str)],
        cookies: Option<&mut CookieJar>,
        clock: Option<&TestClock>,
    ) -> Result<Self, String> {
        let mut req_headers: Vec<(String, String)> = extra_headers
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        if !req_headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("accept"))
        {
            req_headers.push(("Accept".to_owned(), "text/event-stream".to_owned()));
        }
        if let (Some(jar), Some(clk)) = (cookies, clock)
            && let Some(cookie_hdr) = jar.header_for(&url, clk)
        {
            req_headers.push(("Cookie".to_owned(), cookie_hdr));
        }

        let raw = driver.open_raw_stream(&url, &req_headers)?;
        Ok(Self {
            status: raw.status,
            headers: raw.headers,
            stream: raw.stream,
            buffer: String::new(),
            pending: VecDeque::new(),
            cur_event: None,
            cur_data: Vec::new(),
            cur_id: None,
            cur_retry: None,
        })
    }

    pub fn status(&self) -> u16 {
        self.status
    }

    pub fn headers(&self) -> &[(String, String)] {
        &self.headers
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// Reads and returns the next SSE event, or `Ok(None)` when the stream ends.
    pub fn next_event(&mut self) -> Result<Option<SseEvent>, String> {
        loop {
            if let Some(evt) = self.pending.pop_front() {
                return Ok(Some(evt));
            }
            let chunk = match self.stream.as_mut() {
                Some(stream) => stream.next_chunk()?,
                None => return Ok(None),
            };
            match chunk {
                Some(bytes) => {
                    self.buffer.push_str(&String::from_utf8_lossy(&bytes));
                    self.drain_lines(false);
                }
                None => {
                    self.stream = None;
                    self.drain_lines(true);
                    if let Some(evt) = self.pending.pop_front() {
                        return Ok(Some(evt));
                    }
                    return Ok(None);
                }
            }
        }
    }

    /// Reads up to `max` SSE events from the stream.
    pub fn collect_events(&mut self, max: usize) -> Result<Vec<SseEvent>, String> {
        let mut out = Vec::new();
        while out.len() < max {
            match self.next_event()? {
                Some(evt) => out.push(evt),
                None => break,
            }
        }
        Ok(out)
    }

    fn drain_lines(&mut self, eof: bool) {
        loop {
            let line_end = self.buffer.find(['\n', '\r']);
            let line = match line_end {
                Some(pos) => {
                    let next_pos = if self.buffer.as_bytes()[pos] == b'\r' {
                        if pos + 1 < self.buffer.len() && self.buffer.as_bytes()[pos + 1] == b'\n' {
                            pos + 2
                        } else if !eof && pos + 1 == self.buffer.len() {
                            break;
                        } else {
                            pos + 1
                        }
                    } else {
                        pos + 1
                    };
                    let line = self.buffer[..pos].to_owned();
                    self.buffer.drain(..next_pos);
                    line
                }
                None => {
                    if eof && !self.buffer.is_empty() {
                        std::mem::take(&mut self.buffer)
                    } else {
                        break;
                    }
                }
            };
            self.process_line(&line);
        }
        if eof && !self.cur_data.is_empty() {
            self.dispatch_current();
        }
    }

    fn process_line(&mut self, line: &str) {
        if line.is_empty() {
            self.dispatch_current();
            return;
        }
        if line.starts_with(':') {
            return;
        }
        let (field, value) = match line.split_once(':') {
            Some((f, rest)) => (f, rest.strip_prefix(' ').unwrap_or(rest)),
            None => (line, ""),
        };
        match field {
            "event" => self.cur_event = Some(value.to_owned()),
            "data" => self.cur_data.push(value.to_owned()),
            "id" if !value.contains('\0') => self.cur_id = Some(value.to_owned()),
            "retry" => {
                if let Ok(ms) = value.parse::<u64>() {
                    self.cur_retry = Some(ms);
                }
            }
            _ => {}
        }
    }

    fn dispatch_current(&mut self) {
        if self.cur_data.is_empty() {
            self.cur_event = None;
            return;
        }
        let data = self.cur_data.join("\n");
        self.cur_data.clear();
        let event = self
            .cur_event
            .take()
            .unwrap_or_else(|| "message".to_owned());
        self.pending.push_back(SseEvent {
            event,
            data,
            id: self.cur_id.clone(),
            retry: self.cur_retry.take(),
        });
    }
}

fn block_on_driver<F: std::future::Future>(rt: &tokio::runtime::Runtime, fut: F) -> F::Output {
    if tokio::runtime::Handle::try_current().is_ok() {
        tokio::task::block_in_place(|| rt.block_on(fut))
    } else {
        rt.block_on(fut)
    }
}
