use std::io::{self, Write};

use futures_util::StreamExt;
use poem::endpoint::BoxEndpoint;
use poem::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use poem::{Body, Endpoint, Request, Response};

/// Bodies this short gain nothing from compression; Deno skips them too.
const MIN_COMPRESSIBLE_LENGTH: u64 = 64;
const RUNTIME_BROTLI_QUALITY: u32 = 6;
const RUNTIME_GZIP_LEVEL: u32 = 6;
const BROTLI_WINDOW: u32 = 22;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContentEncoding {
    Brotli,
    Gzip,
}

impl ContentEncoding {
    pub fn as_str(self) -> &'static str {
        match self {
            ContentEncoding::Brotli => "br",
            ContentEncoding::Gzip => "gzip",
        }
    }

    pub fn file_suffix(self) -> &'static str {
        match self {
            ContentEncoding::Brotli => ".br",
            ContentEncoding::Gzip => ".gz",
        }
    }
}

/// The encodings a request accepts, most preferred first. Brotli wins a tie
/// in `q`, and `*` stands for any encoding the header does not name.
pub fn accepted_encodings(headers: &HeaderMap) -> Vec<ContentEncoding> {
    let mut brotli = None;
    let mut gzip = None;
    let mut wildcard = None;
    for value in headers.get_all(header::ACCEPT_ENCODING) {
        let Ok(value) = value.to_str() else {
            continue;
        };
        for part in value.split(',') {
            let mut params = part.split(';');
            let name = params.next().unwrap_or_default().trim();
            let q = params
                .filter_map(|p| p.trim().strip_prefix("q="))
                .find_map(|q| q.trim().parse::<f32>().ok())
                .unwrap_or(1.0);
            let slot = if name.eq_ignore_ascii_case("br") {
                &mut brotli
            } else if name.eq_ignore_ascii_case("gzip") || name.eq_ignore_ascii_case("x-gzip") {
                &mut gzip
            } else if name == "*" {
                &mut wildcard
            } else {
                continue;
            };
            *slot = Some(q);
        }
    }

    let mut ranked: Vec<(ContentEncoding, f32)> = [
        (ContentEncoding::Brotli, brotli.or(wildcard)),
        (ContentEncoding::Gzip, gzip.or(wildcard)),
    ]
    .into_iter()
    .filter_map(|(encoding, q)| q.filter(|q| *q > 0.0).map(|q| (encoding, q)))
    .collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
    ranked.into_iter().map(|(encoding, _)| encoding).collect()
}

pub fn is_compressible_content_type(content_type: &str) -> bool {
    let essence = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    essence.starts_with("text/")
        || essence.ends_with("+json")
        || essence.ends_with("+xml")
        || matches!(
            essence.as_str(),
            "application/javascript"
                | "application/x-javascript"
                | "application/json"
                | "application/xml"
                | "application/wasm"
                | "application/vnd.ms-fontobject"
                | "image/x-icon"
                | "image/vnd.microsoft.icon"
                | "font/ttf"
                | "font/otf"
        )
}

pub(crate) fn vary_on_accept_encoding(headers: &mut HeaderMap) {
    let listed = headers
        .get_all(header::VARY)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|v| {
            let v = v.trim();
            v == "*" || v.eq_ignore_ascii_case("accept-encoding")
        });
    if !listed {
        headers.append(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    }
}

fn is_eligible(response: &Response) -> bool {
    let status = response.status();
    if status.is_informational()
        || matches!(
            status,
            StatusCode::NO_CONTENT | StatusCode::NOT_MODIFIED | StatusCode::PARTIAL_CONTENT
        )
    {
        return false;
    }
    let headers = response.headers();
    if headers.contains_key(header::CONTENT_ENCODING) || headers.contains_key(header::CONTENT_RANGE)
    {
        return false;
    }
    let no_transform = headers
        .get_all(header::CACHE_CONTROL)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|v| v.to_ascii_lowercase().contains("no-transform"));
    let too_short = declared_length(headers).is_some_and(|len| len < MIN_COMPRESSIBLE_LENGTH);
    !no_transform
        && !too_short
        && headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(is_compressible_content_type)
}

fn declared_length(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
}

// [spec:frosh:req:app.response-compression]
pub(crate) fn compress_response(
    mut response: Response,
    encoding: Option<ContentEncoding>,
) -> Response {
    if !is_eligible(&response) {
        return response;
    }
    vary_on_accept_encoding(response.headers_mut());
    let Some(encoding) = encoding else {
        return response;
    };

    let headers = response.headers_mut();
    // A body without a declared length may be streamed SSR, whose chunks
    // must still reach the browser as they are produced.
    let flush_each_chunk = declared_length(headers).is_none();
    headers.remove(header::CONTENT_LENGTH);
    headers.insert(
        header::CONTENT_ENCODING,
        HeaderValue::from_static(encoding.as_str()),
    );
    if let Some(etag) = headers.get(header::ETAG).and_then(|v| v.to_str().ok())
        && !etag.starts_with("W/")
        && let Ok(weak) = HeaderValue::from_str(&format!("W/{etag}"))
    {
        headers.insert(header::ETAG, weak);
    }

    let body = response.take_body();
    response.set_body(compress_body(body, encoding, flush_each_chunk));
    response
}

enum Encoder {
    Brotli(Box<brotli::CompressorWriter<Vec<u8>>>),
    Gzip(flate2::write::GzEncoder<Vec<u8>>),
}

impl Encoder {
    fn new(encoding: ContentEncoding) -> Self {
        match encoding {
            ContentEncoding::Brotli => Encoder::Brotli(Box::new(brotli::CompressorWriter::new(
                Vec::new(),
                4096,
                RUNTIME_BROTLI_QUALITY,
                BROTLI_WINDOW,
            ))),
            ContentEncoding::Gzip => Encoder::Gzip(flate2::write::GzEncoder::new(
                Vec::new(),
                flate2::Compression::new(RUNTIME_GZIP_LEVEL),
            )),
        }
    }

    fn write(&mut self, chunk: &[u8], flush: bool) -> io::Result<Vec<u8>> {
        match self {
            Encoder::Brotli(w) => {
                w.write_all(chunk)?;
                if flush {
                    w.flush()?;
                }
                Ok(std::mem::take(w.get_mut()))
            }
            Encoder::Gzip(w) => {
                w.write_all(chunk)?;
                if flush {
                    w.flush()?;
                }
                Ok(std::mem::take(w.get_mut()))
            }
        }
    }

    fn finish(self) -> io::Result<Vec<u8>> {
        match self {
            Encoder::Brotli(w) => Ok(w.into_inner()),
            Encoder::Gzip(w) => w.finish(),
        }
    }
}

fn compress_body(body: Body, encoding: ContentEncoding, flush_each_chunk: bool) -> Body {
    let state = Some((body.into_bytes_stream(), Encoder::new(encoding)));
    let compressed = futures_util::stream::unfold(state, move |state| async move {
        let (mut chunks, mut encoder) = state?;
        loop {
            match chunks.next().await {
                Some(Ok(chunk)) => match encoder.write(&chunk, flush_each_chunk) {
                    Ok(out) if out.is_empty() => continue,
                    Ok(out) => return Some((Ok(out), Some((chunks, encoder)))),
                    Err(err) => return Some((Err(err), None)),
                },
                Some(Err(err)) => return Some((Err(err), None)),
                None => return Some((encoder.finish(), None)),
            }
        }
    });
    Body::from_bytes_stream(compressed)
}

pub(crate) struct CompressionEndpoint {
    pub(crate) inner: BoxEndpoint<'static>,
}

impl Endpoint for CompressionEndpoint {
    type Output = Response;

    async fn call(&self, req: Request) -> poem::Result<Self::Output> {
        let encoding = if req.method() == Method::HEAD {
            None
        } else {
            accepted_encodings(req.headers()).first().copied()
        };
        let response = self.inner.call(req).await?;
        Ok(compress_response(response, encoding))
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use futures_util::StreamExt;
    use poem::http::{HeaderMap, HeaderValue, StatusCode, header};
    use poem::{Body, Response};

    use super::{ContentEncoding, accepted_encodings, compress_body, is_compressible_content_type};
    use crate::App;

    const PAGE: &str = "<!DOCTYPE html><html><body><p>The same paragraph, repeated so the body is worth compressing.</p></body></html>";

    fn accept(value: &'static str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static(value));
        headers
    }

    fn unbrotli(bytes: &[u8]) -> String {
        let mut out = String::new();
        brotli::Decompressor::new(bytes, 4096)
            .read_to_string(&mut out)
            .unwrap();
        out
    }

    fn ungzip(bytes: &[u8]) -> String {
        let mut out = String::new();
        flate2::read::GzDecoder::new(bytes)
            .read_to_string(&mut out)
            .unwrap();
        out
    }

    fn app() -> App<()> {
        App::<()>::new()
            .get("/page", |_ctx| async {
                Response::builder()
                    .content_type("text/html; charset=utf-8")
                    .header(header::ETAG, "\"v1\"")
                    .body(PAGE)
            })
            .get("/image", |_ctx| async {
                Response::builder().content_type("image/png").body(PAGE)
            })
            .get("/short", |_ctx| async {
                Response::builder()
                    .content_type("text/plain")
                    .header(header::CONTENT_LENGTH, "2")
                    .body("ok")
            })
            .get("/encoded", |_ctx| async {
                Response::builder()
                    .content_type("text/plain")
                    .header(header::CONTENT_ENCODING, "identity")
                    .body(PAGE)
            })
            .get("/no-transform", |_ctx| async {
                Response::builder()
                    .content_type("text/plain")
                    .header(header::CACHE_CONTROL, "public, no-transform")
                    .body(PAGE)
            })
    }

    // [spec:frosh:req:app.response-compression/test]
    #[test]
    fn accept_encoding_ranks_brotli_over_gzip_by_q() {
        use ContentEncoding::{Brotli, Gzip};
        assert_eq!(
            accepted_encodings(&accept("gzip, deflate, br")),
            [Brotli, Gzip]
        );
        assert_eq!(
            accepted_encodings(&accept("gzip;q=1, br;q=0.5")),
            [Gzip, Brotli]
        );
        assert_eq!(accepted_encodings(&accept("br;q=0, gzip")), [Gzip]);
        assert_eq!(accepted_encodings(&accept("*")), [Brotli, Gzip]);
        assert_eq!(accepted_encodings(&accept("*;q=0.1, gzip")), [Gzip, Brotli]);
        assert_eq!(accepted_encodings(&accept("identity")), []);
        assert_eq!(accepted_encodings(&HeaderMap::new()), []);

        assert!(is_compressible_content_type("text/html; charset=utf-8"));
        assert!(is_compressible_content_type("application/wasm"));
        assert!(is_compressible_content_type("image/svg+xml"));
        assert!(is_compressible_content_type("application/manifest+json"));
        assert!(!is_compressible_content_type("image/png"));
        assert!(!is_compressible_content_type("font/woff2"));
    }

    // [spec:frosh:req:app.response-compression/test]
    #[tokio::test]
    async fn responses_are_compressed_as_the_request_prefers() {
        let client = app().test_client();

        let res = client
            .get("/page")
            .header(header::ACCEPT_ENCODING, "gzip, br")
            .send()
            .await;
        res.assert_status_is_ok();
        res.assert_header(header::CONTENT_ENCODING, "br");
        res.assert_header(header::VARY, "Accept-Encoding");
        res.assert_header(header::ETAG, "W/\"v1\"");
        assert!(res.0.headers().get(header::CONTENT_LENGTH).is_none());
        let body = res.0.into_body().into_vec().await.unwrap();
        assert_eq!(unbrotli(&body), PAGE);

        let res = client
            .get("/page")
            .header(header::ACCEPT_ENCODING, "gzip")
            .send()
            .await;
        res.assert_header(header::CONTENT_ENCODING, "gzip");
        let body = res.0.into_body().into_vec().await.unwrap();
        assert_eq!(ungzip(&body), PAGE);

        let res = client.get("/page").send().await;
        assert!(res.0.headers().get(header::CONTENT_ENCODING).is_none());
        res.assert_header(header::VARY, "Accept-Encoding");
        res.assert_header(header::ETAG, "\"v1\"");
        res.assert_text(PAGE).await;

        let res = client
            .head("/page")
            .header(header::ACCEPT_ENCODING, "br")
            .send()
            .await;
        assert!(res.0.headers().get(header::CONTENT_ENCODING).is_none());
    }

    // [spec:frosh:req:app.response-compression/test]
    #[tokio::test]
    async fn ineligible_responses_pass_through() {
        let client = app().test_client();
        for path in ["/image", "/short", "/encoded", "/no-transform"] {
            let res = client
                .get(path)
                .header(header::ACCEPT_ENCODING, "br, gzip")
                .send()
                .await;
            let encoding = res.0.headers().get(header::CONTENT_ENCODING).cloned();
            assert!(
                encoding.is_none() || encoding.unwrap() == "identity",
                "{path} must not be compressed"
            );
        }
        let image = client
            .get("/image")
            .header(header::ACCEPT_ENCODING, "br")
            .send()
            .await;
        assert!(image.0.headers().get(header::VARY).is_none());

        let off = app().compression(false).test_client();
        let res = off
            .get("/page")
            .header(header::ACCEPT_ENCODING, "br")
            .send()
            .await;
        assert!(res.0.headers().get(header::CONTENT_ENCODING).is_none());
        assert_eq!(res.0.status(), StatusCode::OK);
    }

    // [spec:frosh:req:app.response-compression/test]
    #[tokio::test]
    async fn streamed_bodies_flush_each_chunk() {
        let chunks: Vec<Result<&'static str, std::io::Error>> =
            vec![Ok("<p>shell</p>"), Ok("<p>resolved later</p>")];
        let body = Body::from_bytes_stream(futures_util::stream::iter(chunks));
        let mut out = compress_body(body, ContentEncoding::Brotli, true).into_bytes_stream();

        let first = out.next().await.unwrap().unwrap();
        let mut prefix = Vec::new();
        brotli::Decompressor::new(&first[..], 4096)
            .read_to_end(&mut prefix)
            .ok();
        assert_eq!(String::from_utf8_lossy(&prefix), "<p>shell</p>");

        let mut all = first.to_vec();
        while let Some(chunk) = out.next().await {
            all.extend_from_slice(&chunk.unwrap());
        }
        assert_eq!(unbrotli(&all), "<p>shell</p><p>resolved later</p>");
    }
}
