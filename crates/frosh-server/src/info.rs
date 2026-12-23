use std::net::IpAddr;
use std::sync::Arc;

use poem::Request;
use poem::http::HeaderMap;

use crate::security::IpNet;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConnectionInfo {
    pub remote_addr: Option<String>,
    pub scheme: String,
}

/// Whose word an app takes for where a request came from.
#[derive(Clone)]
pub enum ProxyTrust {
    Nobody,
    AnyPeer,
    Named(Arc<[IpNet]>),
}

impl From<bool> for ProxyTrust {
    fn from(trust_proxy: bool) -> Self {
        if trust_proxy {
            Self::AnyPeer
        } else {
            Self::Nobody
        }
    }
}

impl ProxyTrust {
    fn believes(&self, peer: Option<IpAddr>) -> bool {
        match self {
            Self::Nobody => false,
            Self::AnyPeer => true,
            Self::Named(_) => peer.is_some_and(|ip| self.is_proxy(ip)),
        }
    }

    /// Without names to go by, any private address is taken for a proxy.
    fn is_proxy(&self, ip: IpAddr) -> bool {
        match self {
            Self::Nobody => false,
            Self::AnyPeer => is_private_proxy_ip(ip),
            Self::Named(proxies) => proxies.iter().any(|net| net.contains(ip)),
        }
    }

    /// The nearest address that is no proxy's, reading from the server outwards.
    /// A hop that is no address ends the walk with nothing: whatever stands
    /// beyond it was written by someone unknown.
    fn select_client<'a>(&self, hops: impl DoubleEndedIterator<Item = &'a str>) -> Option<IpAddr> {
        let mut nearest = None;
        for hop in hops.rev() {
            let ip = parse_hop(hop)?;
            if !self.is_proxy(ip) {
                return Some(ip);
            }
            nearest.get_or_insert(ip);
        }
        nearest
    }
}

impl ConnectionInfo {
    // [spec:frosh:req:app.trust-proxy+2]
    // [spec:frosh:req:app.trusted-proxies]
    pub fn from_request(req: &Request, trust: impl Into<ProxyTrust>) -> Self {
        let trust = trust.into();
        let peer_ip = req
            .remote_addr()
            .as_socket_addr()
            .map(|addr| addr.ip().to_canonical());
        let direct_scheme = {
            let s = req.scheme().as_str();
            if s.is_empty() { "http" } else { s }.to_owned()
        };

        if !trust.believes(peer_ip) {
            return Self {
                remote_addr: peer_ip.map(|ip| ip.to_string()),
                scheme: direct_scheme,
            };
        }

        let x_forwarded = ProxyClaim::from_x_forwarded(req.headers(), &trust);
        let forwarded = ProxyClaim::from_forwarded(req.headers(), &trust);
        let client_ip = match (x_forwarded.client, forwarded.client) {
            (None, None) => peer_ip,
            (Some(client), None) | (None, Some(client)) => client,
            // A proxy passes on the headers it does not write itself, so one of
            // two differing claims may be the client's own.
            (Some(client), Some(other)) => client.filter(|_| client == other),
        };
        // https is the claim that leaves CSRF checks and cookies strictest.
        let claimed = [x_forwarded.scheme, forwarded.scheme];
        let scheme = claimed.into_iter().flatten().max();

        Self {
            remote_addr: client_ip.map(|ip| ip.to_string()),
            scheme: scheme.map_or(direct_scheme, ToOwned::to_owned),
        }
    }
}

/// What one family of proxy headers says about the client.
struct ProxyClaim {
    /// `Some(None)` if it speaks of the client without a usable address.
    client: Option<Option<IpAddr>>,
    scheme: Option<&'static str>,
}

impl ProxyClaim {
    fn from_x_forwarded(headers: &HeaderMap, trust: &ProxyTrust) -> Self {
        let hops = header_lines(headers, "x-forwarded-for").join(",");
        let hops: Vec<&str> = list_items(&hops).collect();
        let protos = header_lines(headers, "x-forwarded-proto").join(",");
        Self {
            client: (!hops.is_empty()).then(|| trust.select_client(hops.into_iter())),
            scheme: list_items(&protos).last().and_then(known_scheme),
        }
    }

    fn from_forwarded(headers: &HeaderMap, trust: &ProxyTrust) -> Self {
        let mut hops = Vec::new();
        for line in header_lines(headers, "forwarded") {
            hops.extend(forwarded_hops(&line).unwrap_or_else(|| vec![Hop::unreadable()]));
        }
        let names_client = hops.iter().any(|hop| hop.client.is_some());
        let clients = hops
            .iter()
            .map(|hop| hop.client.as_deref().unwrap_or_default());
        let mut protos = hops.iter().rev().filter_map(|hop| hop.proto.as_deref());
        Self {
            client: names_client.then(|| trust.select_client(clients)),
            scheme: protos.find_map(known_scheme),
        }
    }
}

/// One element of a `Forwarded` header.
#[derive(Default)]
struct Hop {
    client: Option<String>,
    proto: Option<String>,
}

impl Hop {
    /// Stands for a client that has no address.
    fn unreadable() -> Self {
        Self {
            client: Some(String::new()),
            proto: None,
        }
    }
}

/// The elements of one line of `Forwarded`, or `None` if the line is malformed. A
/// proxy may append to the client's line, and a quote left open there would
/// otherwise take in what the proxy wrote.
fn forwarded_hops(line: &str) -> Option<Vec<Hop>> {
    let mut hops = Vec::new();
    let mut rest = line.trim();
    let mut starts_hop = true;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix([',', ';']) {
            starts_hop |= rest.starts_with(',');
            rest = after.trim_start();
            continue;
        }
        let (name, after) = rest.split_once('=')?;
        let name = name.trim_end();
        let (value, after) = parameter_value(after.trim_start())?;
        rest = after.trim_start();
        let closed = rest.is_empty() || rest.starts_with([',', ';']);
        if !closed || name.contains([',', ';', '"', '\\', ' ', '\t']) {
            return None;
        }
        if std::mem::take(&mut starts_hop) {
            hops.push(Hop::default());
        }
        let hop = hops.last_mut()?;
        if name.eq_ignore_ascii_case("for") {
            hop.client.get_or_insert(value);
        } else if name.eq_ignore_ascii_case("proto") {
            hop.proto.get_or_insert(value);
        }
    }
    Some(hops)
}

/// A parameter's value, and what follows it.
fn parameter_value(text: &str) -> Option<(String, &str)> {
    let Some(quoted) = text.strip_prefix('"') else {
        let end = text.find([',', ';']).unwrap_or(text.len());
        let (value, rest) = text.split_at(end);
        let readable = !value.contains(['"', '\\']);
        return readable.then(|| (value.trim_end().to_owned(), rest));
    };
    let mut value = String::new();
    let mut chars = quoted.chars();
    loop {
        match chars.next()? {
            '"' => return Some((value, chars.as_str())),
            '\\' => value.push(chars.next()?),
            c => value.push(c),
        }
    }
}

/// Every line of a header: a proxy may add its own below the client's. Bytes
/// that are not UTF-8 spoil only the item they are in.
fn header_lines(headers: &HeaderMap, name: &str) -> Vec<String> {
    let lines = headers.get_all(name).iter();
    lines
        .map(|line| String::from_utf8_lossy(line.as_bytes()).into_owned())
        .collect()
}

fn list_items(list: &str) -> impl DoubleEndedIterator<Item = &str> {
    list.split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
}

/// Carrier-grade NAT addresses (100.64.0.0/10) count as private: cloud networks
/// and VPNs give them to proxies.
fn is_private_proxy_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [first, second, ..] = v4.octets();
            let shared = first == 100 && second & 0xc0 == 64;
            v4.is_private() || v4.is_loopback() || v4.is_link_local() || shared
        }
        IpAddr::V6(v6) => v6.is_loopback() || v6.is_unique_local() || v6.is_unicast_link_local(),
    }
}

fn parse_hop(raw: &str) -> Option<IpAddr> {
    let host = strip_ip_port(raw);
    let ip = match host.split_once('%') {
        Some((address, _zone)) => IpAddr::V6(address.parse().ok()?),
        None => host.parse().ok()?,
    };
    Some(ip.to_canonical())
}

fn known_scheme(claimed: &str) -> Option<&'static str> {
    let claimed = claimed.trim_matches('"');
    let mut known = ["http", "https"].into_iter();
    known.find(|scheme| claimed.eq_ignore_ascii_case(scheme))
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
    use poem::Endpoint;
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

    // [spec:frosh:req:app.trust-proxy+2/test]
    #[test]
    fn forwarded_headers_are_read_across_lines() -> Result<(), String> {
        const PEER: &str = "192.0.2.1";
        const XFF: &str = "x-forwarded-for";
        const XFP: &str = "x-forwarded-proto";
        const FWD: &str = "forwarded";
        type Case = (&'static [(&'static str, &'static [u8])], &'static str);
        const CASES: &[Case] = &[
            (
                &[(XFF, b"10.0.0.1"), (XFF, b"198.51.100.5")],
                "198.51.100.5|http",
            ),
            (
                &[(XFF, b"198.51.100.5"), (XFF, b"10.0.0.1")],
                "198.51.100.5|http",
            ),
            (&[(XFP, b"https"), (XFP, b"http")], "192.0.2.1|http"),
            (
                &[
                    (FWD, b"for=10.0.0.1;proto=https"),
                    (FWD, b"For=198.51.100.5;Proto=http"),
                ],
                "198.51.100.5|http",
            ),
            (&[(XFF, b"\xff, 198.51.100.5")], "198.51.100.5|http"),
            (&[(XFF, b"10.0.0.1, unknown")], "-|http"),
            (&[(XFF, b"unknown, 10.0.0.1")], "-|http"),
            (&[(XFF, b"10.0.0.1, fe80::1%en0")], "fe80::1|http"),
            (
                &[(XFF, b"10.0.0.1, [2001:db8::7%5]:443")],
                "2001:db8::7|http",
            ),
            (
                &[(XFF, b"10.0.0.1, 198.51.100.5:4711")],
                "198.51.100.5|http",
            ),
            (
                &[(XFF, b"203.0.113.9, 100.64.0.1, ::ffff:100.127.255.254")],
                "203.0.113.9|http",
            ),
            (&[(XFF, b"203.0.113.9, 100.128.0.1")], "100.128.0.1|http"),
            (&[(XFF, b" , ")], "192.0.2.1|http"),
            (&[(FWD, b"for=10.0.0.1, by=203.0.113.1")], "-|http"),
            (&[(FWD, b"for=_hidden")], "-|http"),
            (&[(FWD, b"proto=https")], "192.0.2.1|https"),
            (
                &[(FWD, b"for=\"10.0.0.1"), (FWD, b"for=198.51.100.5")],
                "198.51.100.5|http",
            ),
            (
                &[(
                    FWD,
                    b"for=198.51.100.5;host=\"x,for=203.0.113.9;\\\"\";proto=https",
                )],
                "198.51.100.5|https",
            ),
            (
                &[(FWD, b", For=\"198.51.100.5\" ; Proto=HTTPS;, ")],
                "198.51.100.5|https",
            ),
            (
                &[(FWD, b"for=203.0.113.9;x=\", for=198.51.100.5")],
                "-|http",
            ),
            (
                &[(FWD, b"for=203.0.113.9;x=\", for=\"[2001:db8::7]\"")],
                "-|http",
            ),
            (
                &[(
                    FWD,
                    b"for=203.0.113.9;x=\", for=198.51.100.5;host=\"a\\\"b\"",
                )],
                "-|http",
            ),
            (
                &[(
                    FWD,
                    b"x=\", for=198.51.100.5;host=\",for=203.0.113.9;y=\\\"\"",
                )],
                "-|http",
            ),
            (&[(FWD, b"spam, for=203.0.113.9")], "-|http"),
            (
                &[(FWD, b"x-id=7;for = 198.51.100.5; proto = https")],
                "198.51.100.5|https",
            ),
            (&[(XFF, b"198.51.100.5"), (FWD, b"for=10.0.0.1")], "-|http"),
            (&[(XFF, b"10.0.0.1"), (FWD, b"for=198.51.100.5")], "-|http"),
            (
                &[
                    (XFF, b"198.51.100.5"),
                    (FWD, b"for=\"198.51.100.5:80\";proto=https"),
                ],
                "198.51.100.5|https",
            ),
            (&[(XFP, b"http"), (FWD, b"proto=https")], "192.0.2.1|https"),
            (&[(XFP, b"https, javascript")], "192.0.2.1|http"),
        ];

        struct Report {
            resolved: Vec<String>,
        }

        fn produce() -> Report {
            let resolve = |headers: &[(&str, &[u8])]| {
                let mut head = poem::http::Request::get("/");
                for (name, value) in headers {
                    head = head.header(*name, *value);
                }
                let peer = Some(PEER.parse().unwrap());
                let request = crate::security::received_request(head, peer, ());
                let info = super::ConnectionInfo::from_request(&request, true);
                format!(
                    "{}|{}",
                    info.remote_addr.as_deref().unwrap_or("-"),
                    info.scheme
                )
            };
            Report {
                resolved: CASES.iter().map(|(headers, _)| resolve(headers)).collect(),
            }
        }

        fn assert_report(Report { resolved }: Report) -> Result<(), String> {
            for ((headers, expected), got) in CASES.iter().zip(resolved) {
                if got != *expected {
                    let lines = headers.iter();
                    let lines: Vec<String> = lines
                        .map(|(name, value)| format!("{name}: {}", value.escape_ascii()))
                        .collect();
                    return Err(format!("{lines:?}: expected {expected}, got {got}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:app.trusted-proxies/test]
    #[tokio::test]
    async fn only_named_proxies_are_believed() -> Result<(), String> {
        const XFF: &str = "x-forwarded-for";
        const XFP: &str = "x-forwarded-proto";
        type Headers = &'static [(&'static str, &'static str)];

        struct Report {
            cases: Vec<(&'static str, &'static str, String)>,
        }

        fn shows_connection(app: App<()>) -> App<()> {
            app.get("/", |ctx| async move {
                let info = ctx.info();
                let address = info.remote_addr.as_deref().unwrap_or("-");
                format!("{address} {}", info.scheme)
            })
        }

        async fn visit(app: App<()>, path: &str, peer: Option<&str>, headers: Headers) -> String {
            let mut head = poem::http::Request::get(path);
            for (name, value) in headers {
                head = head.header(*name, *value);
            }
            let peer = peer.map(|ip| ip.parse().unwrap());
            let request = crate::security::received_request(head, peer, ());
            let response = app.into_endpoint().get_response(request).await;
            response.into_body().into_string().await.unwrap()
        }

        async fn produce() -> Report {
            let nets = || ["10.0.0.0/30", "2001:db8:1::/48"].map(|net| net.parse().unwrap());
            let named = || shows_connection(App::new().trust_proxies(nets()));
            let from_proxy = Some("10.0.0.1");
            let mut cases = Vec::new();
            for (label, expected, peer, headers) in [
                (
                    "a named proxy",
                    "203.0.113.9 https",
                    from_proxy,
                    &[(XFF, "203.0.113.9"), (XFP, "https")] as Headers,
                ),
                (
                    "a neighbour of the proxy",
                    "10.0.0.42 http",
                    Some("10.0.0.42"),
                    &[(XFF, "203.0.113.9"), (XFP, "https")],
                ),
                (
                    "a neighbour with a Forwarded header",
                    "10.0.0.42 http",
                    Some("10.0.0.42"),
                    &[("forwarded", "for=203.0.113.9;proto=https")],
                ),
                (
                    "nobody known",
                    "- http",
                    None,
                    &[(XFF, "203.0.113.9"), (XFP, "https")],
                ),
                (
                    "a private client behind the proxy",
                    "10.0.0.42 http",
                    from_proxy,
                    &[(XFF, "203.0.113.9, 10.0.0.42")],
                ),
                (
                    "two named proxies",
                    "192.168.7.7 http",
                    from_proxy,
                    &[(XFF, "203.0.113.9, 192.168.7.7, 2001:db8:1::5")],
                ),
                (
                    "only named proxies",
                    "10.0.0.2 http",
                    from_proxy,
                    &[(XFF, "10.0.0.3, 10.0.0.2")],
                ),
                (
                    "a mapped proxy",
                    "203.0.113.9 http",
                    Some("::ffff:10.0.0.1"),
                    &[(XFF, "203.0.113.9")],
                ),
                (
                    "a proxy that says nothing",
                    "10.0.0.1 http",
                    from_proxy,
                    &[],
                ),
                (
                    "a hop that is no address",
                    "- http",
                    from_proxy,
                    &[(XFF, "203.0.113.9, unknown")],
                ),
            ] {
                cases.push((label, expected, visit(named(), "/", peer, headers).await));
            }

            let spoofed: Headers = &[(XFF, "203.0.113.9"), (XFP, "https")];
            let neighbour = Some("10.0.0.42");
            for (label, expected, app) in [
                (
                    "trust_proxy(true) after it",
                    "203.0.113.9 https",
                    shows_connection(App::new().trust_proxies(nets()).trust_proxy(true)),
                ),
                (
                    "trust_proxy(true) before it",
                    "10.0.0.42 http",
                    shows_connection(App::new().trust_proxy(true).trust_proxies(nets())),
                ),
                (
                    "no proxies",
                    "10.0.0.42 http",
                    shows_connection(App::new().trust_proxies([])),
                ),
                (
                    "a mounted app",
                    "10.0.0.42 http",
                    App::new()
                        .trust_proxies(nets())
                        .mount_app("/", shows_connection(App::new())),
                ),
                (
                    "a mounted app with proxies of its own",
                    "10.0.0.42 http",
                    App::new()
                        .trust_proxy(true)
                        .mount_app("/", shows_connection(App::new().trust_proxies(nets()))),
                ),
            ] {
                cases.push((label, expected, visit(app, "/", neighbour, spoofed).await));
            }
            Report { cases }
        }

        fn assert_report(Report { cases }: Report) -> Result<(), String> {
            for (label, expected, got) in cases {
                if got != expected {
                    return Err(format!("{label}: expected {expected:?}, got {got:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
