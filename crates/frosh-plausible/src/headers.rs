use std::net::IpAddr;

use poem::Request;
use poem::http::{HeaderMap, header};
use url::Url;

/// Standard reverse-proxy IP header precedence. Platform-specific single-value
/// headers are omitted by default so untrusted callers cannot spoof them.
pub const DEFAULT_IP_HEADERS: &[&str] = &["x-real-ip", "x-forwarded-for"];

pub struct IpHeaders;

impl IpHeaders {
    pub const DEFAULT: &'static [&'static str] = DEFAULT_IP_HEADERS;
    pub const CLOUDFLARE: &'static [&'static str] =
        &["cf-connecting-ip", "x-real-ip", "x-forwarded-for"];
    pub const FLY: &'static [&'static str] = &["fly-client-ip", "x-real-ip", "x-forwarded-for"];
    pub const AKAMAI: &'static [&'static str] = &["true-client-ip", "x-real-ip", "x-forwarded-for"];
    pub const VERCEL: &'static [&'static str] =
        &["x-vercel-forwarded-for", "x-real-ip", "x-forwarded-for"];
}

// [spec:frosh:req:plausible.event-and-headers]
pub fn is_ip_address(candidate: &str) -> bool {
    !candidate.is_empty() && candidate.parse::<IpAddr>().is_ok()
}

// [spec:frosh:req:plausible.event-and-headers]
pub fn extract_client_ip<S: AsRef<str>>(
    headers: &HeaderMap,
    ip_headers: &[S],
    fallback: Option<&str>,
) -> Option<String> {
    if ip_headers.is_empty() {
        return extract_client_ip(headers, DEFAULT_IP_HEADERS, fallback);
    }
    for name in ip_headers {
        for value in headers.get_all(name.as_ref()) {
            let Ok(raw) = value.to_str() else {
                continue;
            };
            for part in raw.split(',') {
                let candidate = part.trim().trim_start_matches('[').trim_end_matches(']');
                if is_ip_address(candidate) {
                    return Some(candidate.to_owned());
                }
            }
        }
    }
    fallback
        .map(|s| s.trim().trim_start_matches('[').trim_end_matches(']'))
        .filter(|s| is_ip_address(s))
        .map(ToOwned::to_owned)
}

// [spec:frosh:req:plausible.event-and-headers]
pub fn extract_url(req: &Request, fallback_scheme: Option<&str>) -> String {
    let uri = req.uri();
    let proto = req
        .headers()
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| uri.scheme_str().filter(|s| !s.is_empty()))
        .or_else(|| fallback_scheme.filter(|s| !s.is_empty()))
        .or_else(|| {
            let s = req.scheme().as_str();
            (!s.is_empty()).then_some(s)
        })
        .unwrap_or("http");

    let host = req
        .headers()
        .get("x-forwarded-host")
        .or_else(|| req.headers().get(header::HOST))
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| uri.authority().map(|a| a.as_str()))
        .unwrap_or("localhost");

    let path_and_query = uri.path_and_query().map_or("/", |pq| pq.as_str());
    let candidate = format!("{proto}://{host}{path_and_query}");
    Url::parse(&candidate)
        .map(|u| u.to_string())
        .unwrap_or(candidate)
}

/// Formats `host` or `host:port` to match browser `URL.host` semantics.
pub(crate) fn url_host_with_port(url: &Url) -> Option<String> {
    let host = url.host_str()?;
    match url.port() {
        Some(port) => Some(format!("{host}:{port}")),
        None => Some(host.to_owned()),
    }
}

// [spec:frosh:req:plausible.event-and-headers]
pub fn extract_referrer(headers: &HeaderMap, self_host: Option<&str>) -> Option<String> {
    let raw = headers.get(header::REFERER)?.to_str().ok()?.trim();
    if raw.is_empty() {
        return None;
    }
    let Some(expected_host) = self_host else {
        return Some(raw.to_owned());
    };
    let parsed = Url::parse(raw).ok()?;
    if url_host_with_port(&parsed).as_deref() == Some(expected_host) {
        return None;
    }
    Some(raw.to_owned())
}

// [spec:frosh:req:plausible.event-and-headers]
pub fn extract_user_agent(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::USER_AGENT)?.to_str().ok()?;
    if raw.is_empty() {
        None
    } else {
        Some(raw.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use poem::Request;
    use poem::http::{HeaderMap, HeaderValue};

    use super::{
        IpHeaders, extract_client_ip, extract_referrer, extract_url, extract_user_agent,
        is_ip_address,
    };

    fn headers_from(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for &(k, v) in pairs {
            map.append(k, HeaderValue::from_static(v));
        }
        map
    }

    // [spec:frosh:req:plausible.event-and-headers/test]
    #[test]
    fn ip_validation_and_header_presets() -> Result<(), String> {
        struct Report {
            valid_ips: Vec<bool>,
            invalid_ips: Vec<bool>,
            default_ip: Option<String>,
            cf_ignored_by_default: Option<String>,
            cf_ip: Option<String>,
            fly_ip: Option<String>,
            akamai_ip: Option<String>,
            vercel_ip: Option<String>,
        }

        fn produce() -> Report {
            let h = headers_from(&[
                ("x-real-ip", "203.0.113.7"),
                ("x-forwarded-for", "10.0.0.1, 198.51.100.4"),
            ]);
            let cf = headers_from(&[("cf-connecting-ip", "203.0.113.7")]);
            let fly = headers_from(&[
                ("fly-client-ip", "203.0.113.8"),
                ("x-real-ip", "198.51.100.1"),
            ]);
            let akamai = headers_from(&[("true-client-ip", "203.0.113.9")]);
            let vercel = headers_from(&[("x-vercel-forwarded-for", "203.0.113.10")]);
            Report {
                valid_ips: ["192.0.2.1", "10.0.0.255", "2001:db8::1", "::1"]
                    .into_iter()
                    .map(is_ip_address)
                    .collect(),
                invalid_ips: ["not-an-ip", "999.0.0.1", ""]
                    .into_iter()
                    .map(is_ip_address)
                    .collect(),
                default_ip: extract_client_ip(&h, IpHeaders::DEFAULT, None),
                cf_ignored_by_default: extract_client_ip(&cf, IpHeaders::DEFAULT, None),
                cf_ip: extract_client_ip(&cf, IpHeaders::CLOUDFLARE, None),
                fly_ip: extract_client_ip(&fly, IpHeaders::FLY, None),
                akamai_ip: extract_client_ip(&akamai, IpHeaders::AKAMAI, None),
                vercel_ip: extract_client_ip(&vercel, IpHeaders::VERCEL, None),
            }
        }

        fn assert_report(
            Report {
                valid_ips,
                invalid_ips,
                default_ip,
                cf_ignored_by_default,
                cf_ip,
                fly_ip,
                akamai_ip,
                vercel_ip,
            }: Report,
        ) -> Result<(), String> {
            if !valid_ips.into_iter().all(|ok| ok) {
                return Err("valid IPs must pass is_ip_address".into());
            }
            if invalid_ips.into_iter().any(|ok| ok) {
                return Err("invalid IPs must fail is_ip_address".into());
            }
            if default_ip.as_deref() != Some("203.0.113.7") {
                return Err(format!("unexpected default_ip: {default_ip:?}"));
            }
            if cf_ignored_by_default.is_some() {
                return Err(format!(
                    "cf header must not be default: {cf_ignored_by_default:?}"
                ));
            }
            if cf_ip.as_deref() != Some("203.0.113.7")
                || fly_ip.as_deref() != Some("203.0.113.8")
                || akamai_ip.as_deref() != Some("203.0.113.9")
                || vercel_ip.as_deref() != Some("203.0.113.10")
            {
                return Err(format!(
                    "preset mismatch: cf={cf_ip:?} fly={fly_ip:?} akamai={akamai_ip:?} vercel={vercel_ip:?}"
                ));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:plausible.event-and-headers/test]
    #[test]
    fn client_ip_xff_brackets_and_fallback() -> Result<(), String> {
        struct Report {
            xff_first_valid: Option<String>,
            bracketed_v6: Option<String>,
            fallback_ip: Option<String>,
            garbage_only: Option<String>,
        }

        fn produce() -> Report {
            let xff = headers_from(&[("x-forwarded-for", "  not-ip , 198.51.100.4 , 10.0.0.1")]);
            let v6 = headers_from(&[("x-forwarded-for", "[2001:db8::1]")]);
            let empty = HeaderMap::new();
            let bad = headers_from(&[("x-forwarded-for", "garbage, also-garbage")]);
            Report {
                xff_first_valid: extract_client_ip(&xff, IpHeaders::DEFAULT, None),
                bracketed_v6: extract_client_ip(&v6, IpHeaders::DEFAULT, None),
                fallback_ip: extract_client_ip(&empty, IpHeaders::DEFAULT, Some("198.51.100.9")),
                garbage_only: extract_client_ip(&bad, IpHeaders::DEFAULT, None),
            }
        }

        fn assert_report(
            Report {
                xff_first_valid,
                bracketed_v6,
                fallback_ip,
                garbage_only,
            }: Report,
        ) -> Result<(), String> {
            if xff_first_valid.as_deref() != Some("198.51.100.4") {
                return Err(format!("expected 198.51.100.4, got {xff_first_valid:?}"));
            }
            if bracketed_v6.as_deref() != Some("2001:db8::1") {
                return Err(format!("expected 2001:db8::1, got {bracketed_v6:?}"));
            }
            if fallback_ip.as_deref() != Some("198.51.100.9") {
                return Err(format!("expected 198.51.100.9, got {fallback_ip:?}"));
            }
            if garbage_only.is_some() {
                return Err(format!("expected None for garbage, got {garbage_only:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:plausible.event-and-headers/test]
    #[test]
    fn url_referrer_and_user_agent_extraction() -> Result<(), String> {
        struct Report {
            forwarded_url: String,
            host_url: String,
            external_ref: Option<String>,
            same_host_ref: Option<String>,
            missing_ref: Option<String>,
            user_agent: Option<String>,
        }

        fn produce() -> Report {
            let req = Request::builder()
                .uri("http://localhost:8000/blog?x=1".parse().unwrap())
                .header("x-forwarded-proto", "https, http")
                .header("x-forwarded-host", "example.com, attacker.com")
                .finish();
            let host_req = Request::builder()
                .uri("/x".parse().unwrap())
                .header("host", "my.app")
                .finish();
            let ext = headers_from(&[("referer", "https://google.com/search")]);
            let same = headers_from(&[("referer", "https://example.com/prev")]);
            let ua = headers_from(&[("user-agent", "test/1")]);
            Report {
                forwarded_url: extract_url(&req, None),
                host_url: extract_url(&host_req, None),
                external_ref: extract_referrer(&ext, Some("example.com")),
                same_host_ref: extract_referrer(&same, Some("example.com")),
                missing_ref: extract_referrer(&HeaderMap::new(), Some("example.com")),
                user_agent: extract_user_agent(&ua),
            }
        }

        fn assert_report(
            Report {
                forwarded_url,
                host_url,
                external_ref,
                same_host_ref,
                missing_ref,
                user_agent,
            }: Report,
        ) -> Result<(), String> {
            if forwarded_url != "https://example.com/blog?x=1" {
                return Err(format!("unexpected forwarded_url: {forwarded_url}"));
            }
            if host_url != "http://my.app/x" {
                return Err(format!("unexpected host_url: {host_url}"));
            }
            if external_ref.as_deref() != Some("https://google.com/search") {
                return Err(format!("unexpected external_ref: {external_ref:?}"));
            }
            if same_host_ref.is_some() || missing_ref.is_some() {
                return Err(format!(
                    "expected same/missing referrers dropped: same={same_host_ref:?} missing={missing_ref:?}"
                ));
            }
            if user_agent.as_deref() != Some("test/1") {
                return Err(format!("unexpected user_agent: {user_agent:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
