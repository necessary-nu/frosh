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
            .map(|addr| addr.ip().to_string());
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

        let (fwd_ip, fwd_proto) = req
            .headers()
            .get("forwarded")
            .and_then(|v| v.to_str().ok())
            .map(parse_forwarded_header)
            .unwrap_or((None, None));

        let xff_ip = req
            .headers()
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(strip_ip_port);

        let xfp_proto = req
            .headers()
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);

        Self {
            remote_addr: fwd_ip.or(xff_ip).or(peer_ip),
            scheme: fwd_proto.or(xfp_proto).unwrap_or(direct_scheme),
        }
    }
}

fn parse_forwarded_header(raw: &str) -> (Option<String>, Option<String>) {
    let first = raw.split(',').next().unwrap_or("");
    let mut ip = None;
    let mut proto = None;
    for part in first.split(';') {
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim().trim_matches('"');
        if val.is_empty() {
            continue;
        }
        if key.eq_ignore_ascii_case("for") && ip.is_none() {
            ip = Some(strip_ip_port(val));
        } else if key.eq_ignore_ascii_case("proto") && proto.is_none() {
            proto = Some(val.to_ascii_lowercase());
        }
    }
    (ip, proto)
}

fn strip_ip_port(raw: &str) -> String {
    if let Some(rest) = raw.strip_prefix('[')
        && let Some((host, _)) = rest.split_once(']')
    {
        return host.to_owned();
    }
    if raw.matches(':').count() == 1
        && let Some((host, _)) = raw.split_once(':')
    {
        return host.to_owned();
    }
    raw.to_owned()
}
