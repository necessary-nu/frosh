use std::net::IpAddr;
use std::str::FromStr;
use std::sync::Arc;

use poem::Response;
use poem::http::StatusCode;

use crate::context::{BoxFuture, Context, Middleware, RouteResult};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IpNet {
    addr: IpAddr,
    prefix: u8,
}

impl IpNet {
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, ip) {
            (IpAddr::V4(net), IpAddr::V4(target)) => {
                if self.prefix == 0 {
                    return true;
                }
                let mask = u32::MAX
                    .checked_shl(32 - u32::from(self.prefix))
                    .unwrap_or(0);
                (u32::from(net) & mask) == (u32::from(target) & mask)
            }
            (IpAddr::V6(net), IpAddr::V6(target)) => {
                if self.prefix == 0 {
                    return true;
                }
                let mask = u128::MAX
                    .checked_shl(128 - u32::from(self.prefix))
                    .unwrap_or(0);
                (u128::from(net) & mask) == (u128::from(target) & mask)
            }
            _ => false,
        }
    }
}

impl FromStr for IpNet {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if let Some((ip_str, prefix_str)) = s.split_once('/') {
            let addr: IpAddr = ip_str.parse().map_err(|e| format!("invalid IP: {e}"))?;
            let prefix: u8 = prefix_str
                .parse()
                .map_err(|e| format!("invalid prefix: {e}"))?;
            let max = match addr {
                IpAddr::V4(_) => 32,
                IpAddr::V6(_) => 128,
            };
            if prefix > max {
                return Err(format!("prefix {prefix} exceeds {max}"));
            }
            Ok(Self { addr, prefix })
        } else {
            let addr: IpAddr = s.parse().map_err(|e| format!("invalid IP: {e}"))?;
            let prefix = match addr {
                IpAddr::V4(_) => 32,
                IpAddr::V6(_) => 128,
            };
            Ok(Self { addr, prefix })
        }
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

// [spec:frosh:req:security.ip-filter]
impl<S: Clone + Send + Sync + 'static> Middleware<S> for IpFilterMiddleware {
    fn call(&self, ctx: Context<S>) -> BoxFuture<'static, RouteResult> {
        let config = Arc::clone(&self.config);
        Box::pin(async move {
            let ip: Option<IpAddr> = ctx
                .info()
                .remote_addr
                .as_deref()
                .and_then(|s| s.parse().ok());

            if let Some(addr) = ip
                && config.deny.iter().any(|net| net.contains(addr))
            {
                return Ok(Response::builder()
                    .status(StatusCode::FORBIDDEN)
                    .body("IP blocked"));
            }

            if !config.allow.is_empty() {
                let permitted =
                    ip.is_some_and(|addr| config.allow.iter().any(|net| net.contains(addr)));
                if !permitted {
                    return Ok(Response::builder()
                        .status(StatusCode::FORBIDDEN)
                        .body("IP not allowed"));
                }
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
