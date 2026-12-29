mod cors;
mod csp;
mod csrf;
mod csrf_secret;
mod form_field;
mod ip_filter;
mod trailing_slashes;

pub use cors::{CorsConfig, CorsMiddleware, cors};
pub(crate) use cors::{ErrorHeaders, answer_cors_error};
pub(crate) use csp::LazyCspNonce;
pub use csp::{CspConfig, CspMiddleware, CspNonce, csp};
pub use csrf::{CsrfConfig, CsrfMiddleware, CsrfToken, csrf};
pub(crate) use csrf::{
    CsrfOriginVerified, UnreadableHeader, is_own_origin, own_host, single_value,
};
pub use ip_filter::{IpFilterConfig, IpFilterMiddleware, IpNet, ip_filter};
pub(crate) use trailing_slashes::SlashPolicy;
pub use trailing_slashes::{TrailingSlash, TrailingSlashesMiddleware, trailing_slashes};

const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX_DIGITS[(b >> 4) as usize] as char);
        out.push(HEX_DIGITS[(b & 0x0f) as usize] as char);
    }
    out
}

pub(crate) fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).expect("OS CSPRNG unavailable");
    bytes
}

pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// A request as the server hands it over: `TestClient` leaves the peer
/// address and the original URI unset.
#[cfg(test)]
pub(crate) fn received_request(
    head: poem::http::request::Builder,
    peer: Option<std::net::IpAddr>,
    body: impl Into<poem::Body>,
) -> poem::Request {
    use poem::http::uri::Scheme;
    use poem::web::{LocalAddr, RemoteAddr};

    let (parts, ()) = head.body(()).unwrap().into_parts();
    let remote = peer.map_or_else(RemoteAddr::default, |ip| {
        RemoteAddr(std::net::SocketAddr::new(ip, 40_000).into())
    });
    let parts = poem::RequestParts::from((parts, LocalAddr::default(), remote, Scheme::HTTP));
    poem::Request::from_parts(parts, body.into())
}

#[cfg(test)]
mod tests {
    use poem::http::{Method, StatusCode, header};

    use crate::App;
    use crate::security::{
        CorsConfig, CspConfig, CsrfConfig, IpFilterConfig, TrailingSlash, cors, csp, csrf,
        ip_filter, trailing_slashes,
    };

    // [spec:frosh:req:security.cors+1/test]
    #[tokio::test]
    async fn cors_handles_preflight_and_actual_requests() {
        let cfg = CorsConfig::default()
            .allow_origin("https://app.example")
            .allow_methods([Method::GET, Method::POST])
            .allow_headers(["x-custom", "content-type"])
            .expose_headers(["x-total"])
            .max_age(600)
            .allow_credentials(true);

        let client = App::<()>::new()
            .with(cors(cfg))
            .get("/data", |_ctx| async { "ok" })
            .test_client();

        let pre = client
            .options("/data")
            .header(header::ORIGIN, "https://app.example")
            .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
            .header(header::ACCESS_CONTROL_REQUEST_HEADERS, "x-custom")
            .send()
            .await;
        pre.assert_status_is_ok();
        pre.assert_header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "https://app.example");
        pre.assert_header(header::ACCESS_CONTROL_ALLOW_CREDENTIALS, "true");
        pre.assert_header(header::ACCESS_CONTROL_MAX_AGE, "600");

        let get = client
            .get("/data")
            .header(header::ORIGIN, "https://app.example")
            .send()
            .await;
        get.assert_status_is_ok();
        get.assert_header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "https://app.example");
        get.assert_header(header::ACCESS_CONTROL_EXPOSE_HEADERS, "x-total");
    }

    // [spec:frosh:req:security.csrf+4/test]
    #[tokio::test]
    async fn csrf_rejects_cross_origin_and_validates_token() {
        let client = App::<()>::new()
            .with(csrf(CsrfConfig::default().require_token(true)))
            .get("/form", |ctx| async move {
                ctx.csrf_token().unwrap_or_default().to_owned()
            })
            .post("/submit", |_ctx| async { "saved" })
            .test_client();

        let get = client.get("/form").send().await;
        get.assert_status_is_ok();
        let set_cookie = get.0.headers().get(header::SET_COOKIE).unwrap();
        let set_cookie = set_cookie.to_str().unwrap().to_owned();
        let cookie = set_cookie.split(';').next().unwrap();
        let token = get.0.into_body().into_string().await.unwrap();
        assert_eq!(token.len(), 64);

        let cross = client
            .post("/submit")
            .header("sec-fetch-site", "cross-site")
            .header(header::ORIGIN, "https://evil.example")
            .header(header::HOST, "good.example")
            .send()
            .await;
        cross.assert_status(StatusCode::FORBIDDEN);

        let missing_tok = client
            .post("/submit")
            .header("sec-fetch-site", "same-origin")
            .header(header::COOKIE, cookie)
            .send()
            .await;
        missing_tok.assert_status(StatusCode::FORBIDDEN);

        let ok = client
            .post("/submit")
            .header("sec-fetch-site", "same-origin")
            .header(header::ORIGIN, "https://good.example")
            .header(header::HOST, "good.example")
            .header(header::COOKIE, cookie)
            .header("x-csrf-token", &token)
            .send()
            .await;
        ok.assert_status_is_ok();
        ok.assert_text("saved").await;
    }

    // [spec:frosh:req:security.csp+2/test]
    #[tokio::test]
    async fn csp_emits_header_and_per_request_nonce() {
        let client = App::<()>::new()
            .with(csp(CspConfig::new(
                "default-src 'self'; script-src 'nonce-{nonce}'",
            )))
            .get("/page", |ctx| async move {
                ctx.csp_nonce().unwrap_or_default().to_owned()
            })
            .test_client();

        let r1 = client.get("/page").send().await;
        r1.assert_status_is_ok();
        let h1 =
            r1.0.headers()
                .get(header::CONTENT_SECURITY_POLICY)
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned();
        let n1 = r1.0.into_body().into_string().await.unwrap();
        assert!(h1.contains(&format!("'nonce-{n1}'")));

        let r2 = client.get("/page").send().await;
        let n2 = r2.0.into_body().into_string().await.unwrap();
        assert_ne!(n1, n2);

        let ro_client = App::<()>::new()
            .with(csp(CspConfig::new("default-src 'none'").report_only(true)))
            .get("/ro", |_ctx| async { "ok" })
            .test_client();
        let ro = ro_client.get("/ro").send().await;
        ro.assert_header(
            header::CONTENT_SECURITY_POLICY_REPORT_ONLY,
            "default-src 'none'",
        );
    }

    // [spec:frosh:req:security.ip-filter+1/test]
    #[tokio::test]
    async fn ip_filter_enforces_cidr_allow_and_deny() {
        let cfg = IpFilterConfig::default()
            .allow("10.0.0.0/8".parse().unwrap())
            .deny("10.0.0.99/32".parse().unwrap());

        let client = App::<()>::new()
            .trust_proxy(true)
            .with(ip_filter(cfg))
            .get("/secret", |_ctx| async { "ok" })
            .test_client();

        let allowed = client
            .get("/secret")
            .header("x-forwarded-for", "10.1.2.3")
            .send()
            .await;
        allowed.assert_status_is_ok();

        let denied = client
            .get("/secret")
            .header("x-forwarded-for", "10.0.0.99")
            .send()
            .await;
        denied.assert_status(StatusCode::FORBIDDEN);

        let outside = client
            .get("/secret")
            .header("x-forwarded-for", "198.51.100.5")
            .send()
            .await;
        outside.assert_status(StatusCode::FORBIDDEN);
    }

    // [spec:frosh:req:security.trailing-slashes/test]
    #[tokio::test]
    async fn trailing_slashes_redirects_and_preserves_query() {
        let never = App::<()>::new()
            .with(trailing_slashes(TrailingSlash::Never))
            .get("/", |_ctx| async { "root" })
            .get("/about", |_ctx| async { "about" })
            .test_client();

        never.get("/").send().await.assert_status_is_ok();
        let r = never.get("/about/?tab=1").send().await;
        r.assert_status(StatusCode::PERMANENT_REDIRECT);
        r.assert_header(header::LOCATION, "/about?tab=1");

        let always = App::<()>::new()
            .with(trailing_slashes(TrailingSlash::Always))
            .get("/", |_ctx| async { "root" })
            .get("/about/", |_ctx| async { "about" })
            .test_client();

        always.get("/").send().await.assert_status_is_ok();
        let r = always.get("/about?tab=2").send().await;
        r.assert_status(StatusCode::PERMANENT_REDIRECT);
        r.assert_header(header::LOCATION, "/about/?tab=2");
    }

    // [spec:frosh:req:app.trailing-slashes+2/test]
    #[tokio::test]
    async fn trailing_slashes_exclusions_and_fs_routes() {
        let router = crate::FsRouter::<()>::default()
            .route(crate::FsRoute::new("/:lang?").get(|ctx| async move {
                format!(
                    "home:{}:{}",
                    ctx.param("lang").unwrap_or("none"),
                    ctx.url().path()
                )
            }))
            .route(crate::FsRoute::new("/:lang?/about").get(|ctx| async move {
                format!(
                    "about:{}:{}",
                    ctx.param("lang").unwrap_or("none"),
                    ctx.url().path()
                )
            }))
            .route(crate::FsRoute::new("/api/search").get(|ctx| async move {
                format!("api:{}", ctx.query_param("q").unwrap_or_default())
            }));

        let client = App::<()>::new()
            .with(
                trailing_slashes(TrailingSlash::Always)
                    .with_status(StatusCode::MOVED_PERMANENTLY)
                    .exclude_prefix("/api/"),
            )
            .get("/favicon.svg", |_ctx| async { "svg-icon" })
            .fs_routes(router)
            .test_client();

        let redir = client.get("/se/about?q=1").send().await;
        redir.assert_status(StatusCode::MOVED_PERMANENTLY);
        redir.assert_header(header::LOCATION, "/se/about/?q=1");

        client
            .get("/se/")
            .send()
            .await
            .assert_text("home:se:/se/")
            .await;
        client
            .get("/se/about/")
            .send()
            .await
            .assert_text("about:se:/se/about/")
            .await;
        client
            .get("/about/")
            .send()
            .await
            .assert_text("about:none:/about/")
            .await;
        client
            .get("/favicon.svg")
            .send()
            .await
            .assert_text("svg-icon")
            .await;
        client
            .get("/api/search?q=sami")
            .send()
            .await
            .assert_text("api:sami")
            .await;
    }
}
