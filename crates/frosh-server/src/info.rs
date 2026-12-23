use std::net::IpAddr;

use poem::Request;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConnectionInfo {
    pub remote_addr: Option<String>,
    pub scheme: String,
}

impl ConnectionInfo {
    // [spec:frosh:req:app.trust-proxy]
    pub fn from_request(req: &Request, trust_proxy: bool) -> Self {
        let peer_ip = req
            .remote_addr()
            .as_socket_addr()
            .map(|addr| addr.ip().to_canonical().to_string());
        let direct_scheme = {
            let s = req.scheme().as_str();
            if s.is_empty() { "http" } else { s }.to_owned()
        };

        if !trust_proxy {
            return Self {
                remote_addr: peer_ip,
                scheme: direct_scheme,
            };
        }

        let xff_ip = req
            .headers()
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| select_forwarded_ip(v.split(',')));

        let xfp_proto = req
            .headers()
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.rsplit(',').next())
            .and_then(normalize_forwarded_proto);

        let (fwd_ip, fwd_proto) = req
            .headers()
            .get("forwarded")
            .and_then(|v| v.to_str().ok())
            .map(parse_forwarded_header)
            .unwrap_or((None, None));

        Self {
            remote_addr: xff_ip.or(fwd_ip).or(peer_ip),
            scheme: xfp_proto.or(fwd_proto).unwrap_or(direct_scheme),
        }
    }
}

fn is_private_proxy_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_private() || v4.is_loopback() || v4.is_link_local(),
        IpAddr::V6(v6) => v6.is_loopback() || v6.is_unique_local() || v6.is_unicast_link_local(),
    }
}

fn select_forwarded_ip<'a>(entries: impl DoubleEndedIterator<Item = &'a str>) -> Option<String> {
    let mut rightmost_valid: Option<IpAddr> = None;
    for raw in entries.rev() {
        let candidate = strip_ip_port(raw.trim());
        let Ok(ip) = candidate.parse::<IpAddr>().map(|ip| ip.to_canonical()) else {
            continue;
        };
        if rightmost_valid.is_none() {
            rightmost_valid = Some(ip);
        }
        if !is_private_proxy_ip(ip) {
            return Some(ip.to_string());
        }
    }
    rightmost_valid.map(|ip| ip.to_string())
}

fn normalize_forwarded_proto(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.eq_ignore_ascii_case("https") {
        Some("https".to_owned())
    } else if trimmed.eq_ignore_ascii_case("http") {
        Some("http".to_owned())
    } else {
        None
    }
}

fn parse_forwarded_header(raw: &str) -> (Option<String>, Option<String>) {
    let mut for_entries = Vec::new();
    let mut proto = None;
    for element in raw.split(',') {
        let mut elem_for = None;
        let mut elem_proto = None;
        for part in element.split(';') {
            let Some((k, v)) = part.split_once('=') else {
                continue;
            };
            let key = k.trim();
            let val = v.trim().trim_matches('"');
            if val.is_empty() {
                continue;
            }
            if key.eq_ignore_ascii_case("for") && elem_for.is_none() {
                elem_for = Some(val);
            } else if key.eq_ignore_ascii_case("proto") && elem_proto.is_none() {
                elem_proto = normalize_forwarded_proto(val);
            }
        }
        if let Some(ip) = elem_for {
            for_entries.push(ip);
        }
        if elem_proto.is_some() {
            proto = elem_proto;
        }
    }
    let ip = select_forwarded_ip(for_entries.into_iter());
    (ip, proto)
}

fn strip_ip_port(raw: &str) -> &str {
    if let Some(rest) = raw.strip_prefix('[')
        && let Some((host, _)) = rest.split_once(']')
    {
        return host;
    }
    if raw.matches(':').count() == 1
        && let Some((host, _)) = raw.split_once(':')
    {
        return host;
    }
    raw
}

#[cfg(test)]
mod tests {
    use poem::http::StatusCode;

    use crate::{App, IpFilterConfig, ip_filter};

    #[test]
    fn proxy_headers_block_spoofed_ip_and_forwarded_override() -> Result<(), String> {
        struct Report {
            spoofed_xff_status: u16,
            spoofed_forwarded_status: u16,
            invalid_proto_scheme: String,
            trusted_chain_ip: String,
            direct_forwarded_ip: String,
        }

        fn produce() -> Report {
            let direct_req = poem::Request::builder()
                .header(
                    "forwarded",
                    "for=10.0.0.1, for=\"[2001:db8::1]:443\";proto=https",
                )
                .finish();
            let direct_info = super::ConnectionInfo::from_request(&direct_req, true);
            let direct_forwarded_ip = direct_info.remote_addr.unwrap_or_default();

            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                let cfg = IpFilterConfig::default().allow("10.0.0.0/8".parse().unwrap());
                let filtered = App::<()>::new()
                    .trust_proxy(true)
                    .with(ip_filter(cfg))
                    .get("/admin", |_ctx| async { "ok" })
                    .test_client();

                let spoofed_xff_status = filtered
                    .get("/admin")
                    .header("x-forwarded-for", "10.0.0.1, 198.51.100.5")
                    .send()
                    .await
                    .0
                    .status()
                    .as_u16();

                let spoofed_forwarded_status = filtered
                    .get("/admin")
                    .header("x-forwarded-for", "198.51.100.5")
                    .header("forwarded", "for=10.0.0.1;proto=https")
                    .send()
                    .await
                    .0
                    .status()
                    .as_u16();

                let inspector = App::<()>::new()
                    .trust_proxy(true)
                    .get("/info", |ctx| async move {
                        format!(
                            "{}|{}",
                            ctx.info().remote_addr.as_deref().unwrap_or(""),
                            ctx.info().scheme
                        )
                    })
                    .test_client();

                let invalid_proto = inspector
                    .get("/info")
                    .header("x-forwarded-proto", "javascript")
                    .send()
                    .await
                    .0
                    .into_body()
                    .into_string()
                    .await
                    .unwrap_or_default();
                let invalid_proto_scheme = invalid_proto
                    .split_once('|')
                    .map(|(_, s)| s.to_owned())
                    .unwrap_or_default();

                let chain = inspector
                    .get("/info")
                    .header("x-forwarded-for", "203.0.113.10, 10.0.0.1")
                    .send()
                    .await
                    .0
                    .into_body()
                    .into_string()
                    .await
                    .unwrap_or_default();
                let trusted_chain_ip = chain
                    .split_once('|')
                    .map(|(ip, _)| ip.to_owned())
                    .unwrap_or_default();

                Report {
                    spoofed_xff_status,
                    spoofed_forwarded_status,
                    invalid_proto_scheme,
                    trusted_chain_ip,
                    direct_forwarded_ip,
                }
            })
        }

        fn assert_report(
            Report {
                spoofed_xff_status,
                spoofed_forwarded_status,
                invalid_proto_scheme,
                trusted_chain_ip,
                direct_forwarded_ip,
            }: Report,
        ) -> Result<(), String> {
            if spoofed_xff_status != StatusCode::FORBIDDEN.as_u16() {
                return Err(format!(
                    "spoofed leftmost XFF must be 403, got {spoofed_xff_status}"
                ));
            }
            if spoofed_forwarded_status != StatusCode::FORBIDDEN.as_u16() {
                return Err(format!(
                    "forged Forwarded header must not override XFF, got {spoofed_forwarded_status}"
                ));
            }
            if invalid_proto_scheme != "http" {
                return Err(format!(
                    "invalid x-forwarded-proto must fall back to http, got {invalid_proto_scheme}"
                ));
            }
            if trusted_chain_ip != "203.0.113.10" {
                return Err(format!(
                    "expected 203.0.113.10 across private proxy hop, got {trusted_chain_ip}"
                ));
            }
            if direct_forwarded_ip != "2001:db8::1" {
                return Err(format!(
                    "expected 2001:db8::1 from Forwarded header, got {direct_forwarded_ip}"
                ));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:security.ip-filter+1/test]
    #[test]
    fn mapped_addresses_resolve_to_their_ipv4_form() -> Result<(), String> {
        struct Report {
            direct_peer: Option<String>,
            behind_mapped_proxy: Option<String>,
        }

        fn produce() -> Report {
            let peer = Some("::ffff:192.0.2.7".parse().unwrap());
            let resolve = |head, trust_proxy| {
                let request = crate::security::received_request(head, peer, ());
                super::ConnectionInfo::from_request(&request, trust_proxy).remote_addr
            };
            Report {
                direct_peer: resolve(poem::http::Request::get("/"), false),
                behind_mapped_proxy: resolve(
                    poem::http::Request::get("/")
                        .header("x-forwarded-for", "203.0.113.9, ::ffff:10.0.0.1"),
                    true,
                ),
            }
        }

        fn assert_report(
            Report {
                direct_peer,
                behind_mapped_proxy,
            }: Report,
        ) -> Result<(), String> {
            if direct_peer.as_deref() != Some("192.0.2.7") {
                return Err(format!(
                    "expected the peer's IPv4 form, got {direct_peer:?}"
                ));
            }
            if behind_mapped_proxy.as_deref() != Some("203.0.113.9") {
                return Err(format!(
                    "a mapped private proxy must not pass for the client, got {behind_mapped_proxy:?}"
                ));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
