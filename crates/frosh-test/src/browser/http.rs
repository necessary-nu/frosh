use std::collections::BTreeMap;
use std::pin::Pin;
use std::sync::Arc;

use frosh_server::ClientBootConfig;
use futures_util::{Stream, StreamExt as _};
use poem::endpoint::BoxEndpoint;
use poem::http::{HeaderName, HeaderValue, Method, StatusCode, Uri, header};
use poem::{Body, Endpoint as _, Request};
use url::Url;

use super::cookies::CookieJar;
use super::forms::FormPart;
use crate::clock::TestClock;

const MAX_REDIRECTS: usize = 10;
pub(crate) const BASE_ORIGIN: &str = "http://localhost";

/// Summary of an HTTP exchange issued by a [`super::TestPage`].
#[derive(Clone, Debug)]
pub struct RecordedRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub status: u16,
    pub response_headers: Vec<(String, String)>,
    pub is_partial: bool,
}

type ByteChunkStream = Pin<Box<dyn Stream<Item = std::io::Result<Vec<u8>>> + Send + 'static>>;

/// Incremental body stream for responses returned by `ctx.render_stream(...)`.
// [spec:frosh:req:testing.streaming]
pub(crate) struct PendingBodyStream {
    stream: ByteChunkStream,
    rt: Arc<tokio::runtime::Runtime>,
}

impl PendingBodyStream {
    pub(crate) fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, String> {
        let fut = async { self.stream.next().await };
        let next = if tokio::runtime::Handle::try_current().is_ok() {
            tokio::task::block_in_place(|| self.rt.block_on(fut))
        } else {
            self.rt.block_on(fut)
        };
        match next {
            None => Ok(None),
            Some(Ok(bytes)) => Ok(Some(bytes)),
            Some(Err(err)) => Err(format!("failed reading streamed response chunk: {err}")),
        }
    }

    pub(crate) fn drain_into(&mut self, out: &mut Vec<u8>) -> Result<(), String> {
        while let Some(chunk) = self.next_chunk()? {
            out.extend_from_slice(&chunk);
        }
        Ok(())
    }
}

pub(crate) struct RawStreamResponse {
    pub(crate) status: u16,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) stream: Option<PendingBodyStream>,
}

pub(crate) struct StreamingHttpResponse {
    pub(crate) status: u16,
    pub(crate) final_url: Url,
    pub(crate) redirected: bool,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) initial_body: Vec<u8>,
    pub(crate) stream: Option<PendingBodyStream>,
}

impl StreamingHttpResponse {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub(crate) fn initial_text(&self) -> String {
        String::from_utf8_lossy(&self.initial_body).into_owned()
    }

    pub(crate) fn into_full(mut self) -> Result<HttpResponse, String> {
        let mut body = self.initial_body;
        if let Some(mut stream) = self.stream.take() {
            stream.drain_into(&mut body)?;
        }
        Ok(HttpResponse {
            status: self.status,
            final_url: self.final_url,
            redirected: self.redirected,
            headers: self.headers,
            body,
        })
    }
}

#[derive(Clone, Debug)]
pub(crate) struct HttpResponse {
    pub(crate) status: u16,
    pub(crate) final_url: Url,
    pub(crate) redirected: bool,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

impl HttpResponse {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub(crate) fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub(crate) fn is_html(&self) -> bool {
        self.header("content-type")
            .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("text/html"))
    }
}

#[derive(Clone)]
pub(crate) struct HttpDriver {
    endpoint: Arc<BoxEndpoint<'static>>,
    rt: Arc<tokio::runtime::Runtime>,
}

impl HttpDriver {
    pub(crate) fn new(endpoint: BoxEndpoint<'static>) -> Result<Self, String> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|err| format!("failed to build tokio runtime for TestApp: {err}"))?;
        Ok(Self {
            endpoint: Arc::new(endpoint),
            rt: Arc::new(rt),
        })
    }

    pub(crate) fn endpoint(&self) -> Arc<BoxEndpoint<'static>> {
        Arc::clone(&self.endpoint)
    }

    pub(crate) fn runtime(&self) -> Arc<tokio::runtime::Runtime> {
        Arc::clone(&self.rt)
    }

    /// Issues a `GET` request and returns its raw status, headers, and
    /// unbuffered incremental byte stream (for SSE / streaming endpoints).
    pub(crate) fn open_raw_stream(
        &self,
        url: &Url,
        headers: &[(String, String)],
    ) -> Result<RawStreamResponse, String> {
        let path_and_query = match url.query() {
            Some(q) => format!("{}?{q}", url.path()),
            None => url.path().to_owned(),
        };
        let uri: Uri = path_and_query
            .parse()
            .map_err(|err| format!("invalid URI `{path_and_query}`: {err}"))?;
        let mut builder = Request::builder().method(Method::GET).uri(uri);
        if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("host"))
            && let Some(host) = url.host_str()
            && let Ok(hv) = HeaderValue::from_str(host)
        {
            builder = builder.header(header::HOST, hv);
        }
        for (name, value) in headers {
            if let (Ok(hn), Ok(hv)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_str(value),
            ) {
                builder = builder.header(hn, hv);
            }
        }
        let req = builder.body(Body::empty());
        let endpoint = Arc::clone(&self.endpoint);
        let rt_for_stream = Arc::clone(&self.rt);

        let fut = async move {
            let resp = match endpoint.call(req).await {
                Ok(resp) => resp,
                Err(err) => err.into_response(),
            };
            let status = resp.status().as_u16();
            let resp_headers: Vec<(String, String)> = resp
                .headers()
                .iter()
                .filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned())))
                .collect();
            let stream: ByteChunkStream = Box::pin(
                resp.into_body()
                    .into_bytes_stream()
                    .map(|res| res.map(|b| b.to_vec())),
            );
            Ok::<_, String>(RawStreamResponse {
                status,
                headers: resp_headers,
                stream: Some(PendingBodyStream {
                    stream,
                    rt: rt_for_stream,
                }),
            })
        };

        if tokio::runtime::Handle::try_current().is_ok() {
            tokio::task::block_in_place(|| self.rt.block_on(fut))
        } else {
            self.rt.block_on(fut)
        }
    }

    /// Executes an HTTP request against the mounted Poem endpoint, following
    /// same-origin redirects and updating `cookies` and `log`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn send(
        &self,
        method: &str,
        url: Url,
        extra_headers: &[(String, String)],
        body: Vec<u8>,
        is_partial: bool,
        cookies: &mut CookieJar,
        clock: &TestClock,
        log: &mut Vec<RecordedRequest>,
    ) -> Result<HttpResponse, String> {
        self.send_streaming(
            method,
            url,
            extra_headers,
            body,
            is_partial,
            cookies,
            clock,
            log,
        )?
        .into_full()
    }

    /// Executes an HTTP request and returns immediately after receiving the
    /// first response chunk so callers can inspect and interact with streamed
    /// SSR shells before suspense boundaries resolve.
    // [spec:frosh:req:testing.streaming]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn send_streaming(
        &self,
        method: &str,
        url: Url,
        extra_headers: &[(String, String)],
        body: Vec<u8>,
        is_partial: bool,
        cookies: &mut CookieJar,
        clock: &TestClock,
        log: &mut Vec<RecordedRequest>,
    ) -> Result<StreamingHttpResponse, String> {
        let mut current_method = method.to_owned();
        let mut current_url = url;
        let mut current_body = body;
        let mut redirected = false;

        for _ in 0..=MAX_REDIRECTS {
            let mut req_headers = extra_headers.to_vec();
            if is_partial {
                req_headers.push(("Frosh-Partial".to_owned(), "true".to_owned()));
            }
            if let Some(cookie_hdr) = cookies.header_for(&current_url, clock) {
                req_headers.push(("Cookie".to_owned(), cookie_hdr));
            }
            if !req_headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("host"))
                && let Some(host) = current_url.host_str()
            {
                req_headers.push(("Host".to_owned(), host.to_owned()));
            }
            if !current_method.eq_ignore_ascii_case("GET")
                && !current_method.eq_ignore_ascii_case("HEAD")
                && !req_headers
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("origin"))
            {
                let origin = current_url.origin().ascii_serialization();
                if origin != "null" {
                    req_headers.push(("Origin".to_owned(), origin));
                }
            }

            let resp = self.call_once_streaming(
                &current_method,
                &current_url,
                &req_headers,
                &current_body,
                is_partial,
            )?;

            for (name, value) in &resp.headers {
                if name.eq_ignore_ascii_case("set-cookie") {
                    cookies.apply_set_cookie(value, &current_url, clock);
                }
            }

            log.push(RecordedRequest {
                method: current_method.clone(),
                url: current_url.to_string(),
                headers: req_headers,
                body: current_body.clone(),
                status: resp.status,
                response_headers: resp.headers.clone(),
                is_partial,
            });

            let is_redirect = matches!(resp.status, 301 | 302 | 303 | 307 | 308);
            if !is_redirect {
                return Ok(StreamingHttpResponse {
                    status: resp.status,
                    final_url: current_url,
                    redirected,
                    headers: resp.headers,
                    initial_body: resp.initial_body,
                    stream: resp.stream,
                });
            }

            let Some(location) = resp.header("location") else {
                return Ok(StreamingHttpResponse {
                    status: resp.status,
                    final_url: current_url,
                    redirected,
                    headers: resp.headers,
                    initial_body: resp.initial_body,
                    stream: resp.stream,
                });
            };
            let next_url = current_url
                .join(location)
                .map_err(|err| format!("invalid redirect Location `{location}`: {err}"))?;

            // Do not follow off-origin redirects against the local App endpoint.
            if next_url.origin() != current_url.origin() {
                return Ok(StreamingHttpResponse {
                    status: resp.status,
                    final_url: next_url,
                    redirected: true,
                    headers: resp.headers,
                    initial_body: resp.initial_body,
                    stream: resp.stream,
                });
            }

            redirected = true;
            if matches!(resp.status, 301..=303)
                && !current_method.eq_ignore_ascii_case("GET")
                && !current_method.eq_ignore_ascii_case("HEAD")
            {
                current_method = "GET".to_owned();
                current_body.clear();
            }
            current_url = next_url;
        }

        Err(format!("exceeded {MAX_REDIRECTS} redirects"))
    }

    fn call_once_streaming(
        &self,
        method: &str,
        url: &Url,
        headers: &[(String, String)],
        body: &[u8],
        is_partial: bool,
    ) -> Result<StreamingHttpResponse, String> {
        let parsed_method: Method = method
            .parse()
            .map_err(|err| format!("invalid HTTP method `{method}`: {err}"))?;
        let path_and_query = match url.query() {
            Some(q) => format!("{}?{q}", url.path()),
            None => url.path().to_owned(),
        };
        let uri: Uri = path_and_query
            .parse()
            .map_err(|err| format!("invalid URI `{path_and_query}`: {err}"))?;

        let mut builder = Request::builder().method(parsed_method).uri(uri);
        for (name, value) in headers {
            if let (Ok(hn), Ok(hv)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_str(value),
            ) {
                builder = builder.header(hn, hv);
            }
        }
        let mut req = builder.body(Body::from(body.to_vec()));
        // Provide a fallback ClientBootConfig so streamed SSR boundaries emit
        // their hydration state and `window.__froshShellHead` even when the App
        // has no on-disk WASM client manifest. An App's own PreparedClientBoot
        // still takes precedence inside `Context::page_options`.
        req.extensions_mut().insert(ClientBootConfig {
            runtime_js: "/_frosh/runtime.js".to_owned(),
            wasm_js: Some("/_frosh/client.js".to_owned()),
            wasm_bg: Some("/_frosh/client_bg.wasm".to_owned()),
            islands: BTreeMap::new(),
            js_islands: BTreeMap::new(),
        });
        let endpoint = Arc::clone(&self.endpoint);
        let rt_for_stream = Arc::clone(&self.rt);

        let fut = async move {
            let resp = match endpoint.call(req).await {
                Ok(resp) => resp,
                Err(err) => err.into_response(),
            };
            let status = resp.status().as_u16();
            let headers: Vec<(String, String)> = resp
                .headers()
                .iter()
                .filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned())))
                .collect();
            let is_redirect = matches!(status, 301 | 302 | 303 | 307 | 308);
            let is_html = headers.iter().any(|(k, v)| {
                k.eq_ignore_ascii_case("content-type")
                    && v.to_ascii_lowercase().starts_with("text/html")
            });
            if is_redirect || !is_html || is_partial {
                let bytes = resp
                    .into_body()
                    .into_vec()
                    .await
                    .map_err(|err| format!("failed reading response body: {err}"))?;
                return Ok::<_, String>((status, headers, bytes, None));
            }
            let mut stream: ByteChunkStream = Box::pin(
                resp.into_body()
                    .into_bytes_stream()
                    .map(|res| res.map(|b| b.to_vec())),
            );
            let initial_body = match stream.next().await {
                None => return Ok((status, headers, Vec::new(), None)),
                Some(Ok(chunk)) => chunk,
                Some(Err(err)) => {
                    return Err(format!("failed reading initial response chunk: {err}"));
                }
            };
            Ok((
                status,
                headers,
                initial_body,
                Some(PendingBodyStream {
                    stream,
                    rt: rt_for_stream,
                }),
            ))
        };

        let (status, resp_headers, initial_body, stream) =
            if tokio::runtime::Handle::try_current().is_ok() {
                tokio::task::block_in_place(|| self.rt.block_on(fut))?
            } else {
                self.rt.block_on(fut)?
            };

        let _ = (StatusCode::OK, header::CONTENT_TYPE);
        Ok(StreamingHttpResponse {
            status,
            final_url: url.clone(),
            redirected: false,
            headers: resp_headers,
            initial_body,
            stream,
        })
    }
}

pub(crate) fn resolve_url(base: &Url, target: &str) -> Result<Url, String> {
    base.join(target)
        .map_err(|err| format!("invalid URL `{target}` relative to `{base}`: {err}"))
}

pub(crate) fn encode_urlencoded_parts(parts: &[FormPart]) -> Vec<u8> {
    let mut ser = form_urlencoded::Serializer::new(String::new());
    for part in parts {
        match part {
            FormPart::Text { name, value } => {
                ser.append_pair(name, value);
            }
            FormPart::File { name, file } => {
                ser.append_pair(name, &file.name);
            }
        }
    }
    ser.finish().into_bytes()
}

// [spec:frosh:req:testing.realtime-and-files]
pub(crate) fn encode_multipart_parts(parts: &[FormPart], boundary: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for part in parts {
        out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        match part {
            FormPart::Text { name, value } => {
                let escaped = name.replace('"', "\\\"");
                out.extend_from_slice(
                    format!("Content-Disposition: form-data; name=\"{escaped}\"\r\n\r\n")
                        .as_bytes(),
                );
                out.extend_from_slice(value.as_bytes());
                out.extend_from_slice(b"\r\n");
            }
            FormPart::File { name, file } => {
                let escaped_name = name.replace('"', "\\\"");
                let escaped_file = file.name.replace('"', "\\\"");
                let content_type = if file.content_type.is_empty() {
                    "application/octet-stream"
                } else {
                    &file.content_type
                };
                out.extend_from_slice(
                    format!(
                        "Content-Disposition: form-data; name=\"{escaped_name}\"; filename=\"{escaped_file}\"\r\n\
                         Content-Type: {content_type}\r\n\r\n"
                    )
                    .as_bytes(),
                );
                out.extend_from_slice(&file.bytes);
                out.extend_from_slice(b"\r\n");
            }
        }
    }
    out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    out
}
