use std::net::IpAddr;
use std::str::FromStr;
use std::sync::Arc;

use poem::Response;
use poem::http::StatusCode;

use crate::context::{BoxFuture, Context, Middleware, RouteResult};

/// An IPv4 or IPv6 network. An IPv4-mapped IPv6 address
/// (`::ffff:a.b.c.d`) counts as the IPv4 address it carries, in a network
/// and in the addresses compared with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IpNet {
    addr: IpAddr,
    prefix: u8,
}

impl IpNet {
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, ip.to_canonical()) {
            (IpAddr::V4(net), IpAddr::V4(target)) => {
                let mask = u32::MAX
                    .checked_shl(32 - u32::from(self.prefix))
                    .unwrap_or(0);
                (u32::from(net) & mask) == (u32::from(target) & mask)
            }
            (IpAddr::V6(net), IpAddr::V6(target)) => {
                let mask = u128::MAX
                    .checked_shl(128 - u32::from(self.prefix))
                    .unwrap_or(0);
                (u128::from(net) & mask) == (u128::from(target) & mask)
            }
            _ => false,
        }
    }
}

const MAPPED_PREFIX: u8 = 96;

impl FromStr for IpNet {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (ip, prefix) = match s.split_once('/') {
            Some((ip, prefix)) => (ip, Some(prefix)),
            None => (s, None),
        };
        let written: IpAddr = ip.parse().map_err(|e| format!("invalid IP: {e}"))?;
        let max = if written.is_ipv4() { 32 } else { 128 };
        let prefix: u8 = match prefix {
            Some(prefix) => prefix.parse().map_err(|e| format!("invalid prefix: {e}"))?,
            None => max,
        };
        if prefix > max {
            return Err(format!("prefix {prefix} exceeds {max}"));
        }
        let addr = written.to_canonical();
        let prefix = if written.is_ipv6() && addr.is_ipv4() {
            prefix.checked_sub(MAPPED_PREFIX).ok_or_else(|| {
                format!("prefix {prefix} of an IPv4-mapped address is under {MAPPED_PREFIX}")
            })?
        } else {
            prefix
        };
        Ok(Self { addr, prefix })
    }
}

#[derive(Clone, Debug, Default)]
pub struct IpFilterConfig {
    allow: Vec<IpNet>,
    deny: Vec<IpNet>,
}

impl IpFilterConfig {
    pub fn allow(mut self, net: IpNet) -> Self {
        self.allow.push(net);
        self
    }

    pub fn deny(mut self, net: IpNet) -> Self {
        self.deny.push(net);
        self
    }
}

pub struct IpFilterMiddleware {
    config: Arc<IpFilterConfig>,
}

// [spec:frosh:req:security.ip-filter+1]
impl<S: Clone + Send + Sync + 'static> Middleware<S> for IpFilterMiddleware {
    fn call(&self, ctx: Context<S>) -> BoxFuture<'static, RouteResult> {
        let config = Arc::clone(&self.config);
        Box::pin(async move {
            let ip: Option<IpAddr> = ctx
                .info()
                .remote_addr
                .as_deref()
                .and_then(|s| s.parse().ok());
            let listed = |nets: &[IpNet]| ip.map(|ip| nets.iter().any(|net| net.contains(ip)));

            // An unknown address is refused by either list: nothing shows that
            // it is not a denied one.
            if !config.deny.is_empty() && listed(&config.deny) != Some(false) {
                return Ok(Response::builder()
                    .status(StatusCode::FORBIDDEN)
                    .body("IP blocked"));
            }
            if !config.allow.is_empty() && listed(&config.allow) != Some(true) {
                return Ok(Response::builder()
                    .status(StatusCode::FORBIDDEN)
                    .body("IP not allowed"));
            }

            ctx.next().await
        })
    }
}

pub fn ip_filter(config: IpFilterConfig) -> IpFilterMiddleware {
    IpFilterMiddleware {
        config: Arc::new(config),
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use poem::Endpoint;

    use super::IpNet;
    use crate::security::received_request;
    use crate::{App, IpFilterConfig, ip_filter};

    #[derive(Clone, Copy)]
    enum Rule {
        Allow(&'static str),
        Deny(&'static str),
    }

    async fn status(rule: Rule, peer: Option<&str>) -> u16 {
        let config = match rule {
            Rule::Allow(net) => IpFilterConfig::default().allow(net.parse().unwrap()),
            Rule::Deny(net) => IpFilterConfig::default().deny(net.parse().unwrap()),
        };
        let app = App::<()>::new()
            .with(ip_filter(config))
            .get("/", |_ctx| async { "ok" })
            .into_endpoint();
        let request = received_request(
            poem::http::Request::get("/"),
            peer.map(|ip| ip.parse().unwrap()),
            (),
        );
        app.call(request).await.unwrap().status().as_u16()
    }

    // [spec:frosh:req:security.ip-filter+1/test]
    #[tokio::test]
    async fn filter_judges_mapped_peers_as_ipv4() -> Result<(), String> {
        use Rule::{Allow, Deny};

        const CASES: [(Rule, Option<&str>, u16); 10] = [
            (Deny("127.0.0.1/32"), Some("::ffff:127.0.0.1"), 403),
            (Deny("127.0.0.0/8"), Some("::ffff:127.9.9.9"), 403),
            (Deny("127.0.0.1"), Some("::ffff:127.0.0.2"), 200),
            (Allow("127.0.0.0/8"), Some("::ffff:127.0.0.1"), 200),
            (Allow("10.0.0.0/8"), Some("::ffff:127.0.0.1"), 403),
            (Deny("::ffff:127.0.0.0/104"), Some("127.0.0.1"), 403),
            (Deny("::ffff:127.0.0.1"), Some("::ffff:127.0.0.1"), 403),
            (Allow("::/0"), Some("::ffff:127.0.0.1"), 403),
            (Deny("127.0.0.1/32"), None, 403),
            (Allow("127.0.0.1/32"), None, 403),
        ];

        struct Report {
            statuses: Vec<u16>,
            short_mapped_prefix: Result<IpNet, String>,
        }

        async fn produce() -> Report {
            let mut statuses = Vec::new();
            for (rule, peer, _) in CASES {
                statuses.push(status(rule, peer).await);
            }
            Report {
                statuses,
                short_mapped_prefix: IpNet::from_str("::ffff:10.0.0.0/8"),
            }
        }

        fn assert_report(
            Report {
                statuses,
                short_mapped_prefix,
            }: Report,
        ) -> Result<(), String> {
            for (index, ((_, _, expected), got)) in CASES.iter().zip(&statuses).enumerate() {
                if got != expected {
                    return Err(format!("case {index}: expected {expected}, got {got}"));
                }
            }
            if let Ok(net) = short_mapped_prefix {
                return Err(format!(
                    "::ffff:10.0.0.0/8 covers no IPv4 peer, got {net:?}"
                ));
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
