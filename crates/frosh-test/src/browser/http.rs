use std::sync::Arc;

use poem::endpoint::BoxEndpoint;
use poem::http::{HeaderName, HeaderValue, Method, StatusCode, Uri, header};
use poem::{Body, Endpoint as _, Request};
use url::Url;

use super::cookies::CookieJar;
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

            let resp =
                self.call_once(&current_method, &current_url, &req_headers, &current_body)?;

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
                return Ok(HttpResponse {
                    status: resp.status,
                    final_url: current_url,
                    redirected,
                    headers: resp.headers,
                    body: resp.body,
                });
            }

            let Some(location) = resp.header("location") else {
                return Ok(HttpResponse {
                    status: resp.status,
                    final_url: current_url,
                    redirected,
                    headers: resp.headers,
                    body: resp.body,
                });
            };
            let next_url = current_url
                .join(location)
                .map_err(|err| format!("invalid redirect Location `{location}`: {err}"))?;

            // Do not follow off-origin redirects against the local App endpoint.
            if next_url.origin() != current_url.origin() {
                return Ok(HttpResponse {
                    status: resp.status,
                    final_url: next_url,
                    redirected: true,
                    headers: resp.headers,
                    body: resp.body,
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

    fn call_once(
        &self,
        method: &str,
        url: &Url,
        headers: &[(String, String)],
        body: &[u8],
    ) -> Result<HttpResponse, String> {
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
        let req = builder.body(Body::from(body.to_vec()));
        let endpoint = Arc::clone(&self.endpoint);

        let fut = async move {
            match endpoint.call(req).await {
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    let headers: Vec<(String, String)> = resp
                        .headers()
                        .iter()
                        .filter_map(|(k, v)| {
                            Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned()))
                        })
                        .collect();
                    let bytes = resp
                        .into_body()
                        .into_vec()
                        .await
                        .map_err(|err| format!("failed reading response body: {err}"))?;
                    Ok((status, headers, bytes))
                }
                Err(err) => {
                    let resp = err.into_response();
                    let status = resp.status().as_u16();
                    let headers: Vec<(String, String)> = resp
                        .headers()
                        .iter()
                        .filter_map(|(k, v)| {
                            Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned()))
                        })
                        .collect();
                    let bytes = resp.into_body().into_vec().await.unwrap_or_default();
                    Ok::<_, String>((status, headers, bytes))
                }
            }
        };

        let (status, resp_headers, resp_body) = if tokio::runtime::Handle::try_current().is_ok() {
            tokio::task::block_in_place(|| self.rt.block_on(fut))?
        } else {
            self.rt.block_on(fut)?
        };

        let _ = (StatusCode::OK, header::CONTENT_TYPE);
        Ok(HttpResponse {
            status,
            final_url: url.clone(),
            redirected: false,
            headers: resp_headers,
            body: resp_body,
        })
    }
}

pub(crate) fn resolve_url(base: &Url, target: &str) -> Result<Url, String> {
    base.join(target)
        .map_err(|err| format!("invalid URL `{target}` relative to `{base}`: {err}"))
}

pub(crate) fn encode_urlencoded(fields: &[(String, String)]) -> Vec<u8> {
    let mut ser = form_urlencoded::Serializer::new(String::new());
    for (k, v) in fields {
        ser.append_pair(k, v);
    }
    ser.finish().into_bytes()
}

pub(crate) fn encode_multipart(fields: &[(String, String)], boundary: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, value) in fields {
        out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        let escaped = name.replace('"', "\\\"");
        out.extend_from_slice(
            format!("Content-Disposition: form-data; name=\"{escaped}\"\r\n\r\n").as_bytes(),
        );
        out.extend_from_slice(value.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    out
}
