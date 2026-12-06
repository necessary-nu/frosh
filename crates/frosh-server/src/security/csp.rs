use poem::http::header::{HeaderName, HeaderValue};

use crate::context::{BoxFuture, Context, Middleware, RouteResult};
use crate::security::random_hex;

#[derive(Clone, Debug)]
pub struct CspNonce(pub String);

#[derive(Clone, Debug)]
pub struct CspConfig {
    policy: String,
    report_only: bool,
}

impl CspConfig {
    pub fn new(policy: impl Into<String>) -> Self {
        Self {
            policy: policy.into(),
            report_only: false,
        }
    }

    pub fn report_only(mut self, report_only: bool) -> Self {
        self.report_only = report_only;
        self
    }
}

pub struct CspMiddleware {
    policy: String,
    header_name: HeaderName,
}

// [spec:frosh:req:security.csp]
impl<S: Clone + Send + Sync + 'static> Middleware<S> for CspMiddleware {
    fn call(&self, mut ctx: Context<S>) -> BoxFuture<'static, RouteResult> {
        let policy = self.policy.clone();
        let header_name = self.header_name.clone();
        Box::pin(async move {
            let nonce = random_hex(16);
            ctx.req_mut()
                .extensions_mut()
                .insert(CspNonce(nonce.clone()));
            let mut resp = ctx.next().await?;
            let rendered = policy.replace("{nonce}", &nonce);
            if let Ok(val) = HeaderValue::from_str(&rendered) {
                resp.headers_mut().insert(header_name, val);
            }
            Ok(resp)
        })
    }
}

pub fn csp(config: CspConfig) -> CspMiddleware {
    let header_name = if config.report_only {
        HeaderName::from_static("content-security-policy-report-only")
    } else {
        HeaderName::from_static("content-security-policy")
    };
    CspMiddleware {
        policy: config.policy,
        header_name,
    }
}
