use std::sync::{Arc, OnceLock};

use poem::http::header::{HeaderName, HeaderValue};

use crate::context::{BoxFuture, Context, Middleware, RouteResult};
use crate::security::random_hex;

#[derive(Clone, Debug)]
pub struct CspNonce(pub String);

#[derive(Clone, Default)]
pub(crate) struct LazyCspNonce(Arc<OnceLock<String>>);

impl LazyCspNonce {
    pub(crate) fn get(&self) -> &str {
        self.0.get_or_init(|| random_hex(16)).as_str()
    }
}

#[derive(Clone, Debug)]
pub struct CspConfig {
    policy: String,
    report_only: bool,
}

impl CspConfig {
    /// Line breaks and runs of whitespace in the policy become single spaces.
    pub fn new(policy: impl Into<String>) -> Self {
        let policy: String = policy.into();
        let words: Vec<&str> = policy.split_whitespace().collect();
        Self {
            policy: words.join(" "),
            report_only: false,
        }
    }

    pub fn report_only(mut self, report_only: bool) -> Self {
        self.report_only = report_only;
        self
    }
}

#[derive(Clone)]
enum CspPolicy {
    Static(HeaderValue),
    Nonce(Arc<str>),
}

pub struct CspMiddleware {
    policy: CspPolicy,
    header_name: HeaderName,
}

// [spec:frosh:req:security.csp+1]
impl<S: Clone + Send + Sync + 'static> Middleware<S> for CspMiddleware {
    fn call(&self, mut ctx: Context<S>) -> BoxFuture<'static, RouteResult> {
        let policy = self.policy.clone();
        let header_name = self.header_name.clone();
        Box::pin(async move {
            match policy {
                CspPolicy::Static(policy) => {
                    ctx.req_mut()
                        .extensions_mut()
                        .insert(LazyCspNonce::default());
                    let mut resp = ctx.next().await?;
                    resp.headers_mut().insert(header_name, policy);
                    Ok(resp)
                }
                CspPolicy::Nonce(template) => {
                    let nonce = random_hex(16);
                    ctx.req_mut()
                        .extensions_mut()
                        .insert(CspNonce(nonce.clone()));
                    let mut resp = ctx.next().await?;
                    let policy = header_value(&template.replace("{nonce}", &nonce));
                    resp.headers_mut().insert(header_name, policy);
                    Ok(resp)
                }
            }
        })
    }
}

#[track_caller]
fn header_value(policy: &str) -> HeaderValue {
    let Ok(value) = HeaderValue::from_str(policy) else {
        let stray = policy.chars().find(|c| !matches!(c, ' '..='~'));
        panic!("csp: the policy cannot be sent as a header because of {stray:?}: {policy}");
    };
    value
}

/// # Panics
///
/// If the policy holds a character no header can carry, such as a curly quote.
/// The app would otherwise run without the policy.
#[track_caller]
pub fn csp(config: CspConfig) -> CspMiddleware {
    let header_name = if config.report_only {
        HeaderName::from_static("content-security-policy-report-only")
    } else {
        HeaderName::from_static("content-security-policy")
    };
    let sendable = header_value(&config.policy);
    let policy = if config.policy.contains("{nonce}") {
        CspPolicy::Nonce(Arc::from(config.policy))
    } else {
        CspPolicy::Static(sendable)
    };
    CspMiddleware {
        policy,
        header_name,
    }
}

#[cfg(test)]
mod tests {
    use poem::http::header;

    use crate::{App, CspConfig, csp};

    // [spec:frosh:req:security.csp+1/test]
    #[tokio::test]
    async fn csp_sends_or_refuses_every_policy() -> Result<(), String> {
        struct Report {
            multiline: String,
            multiline_nonce: String,
            curly_quotes: Result<String, String>,
            curly_quotes_with_nonce: Result<String, String>,
        }

        async fn sent(app: App<()>) -> String {
            let page = app.get("/", |_ctx| async { "ok" }).test_client();
            let response = page.get("/").send().await.0;
            let policy = response.headers().get(header::CONTENT_SECURITY_POLICY);
            policy.map_or(String::new(), |v| v.to_str().unwrap().to_owned())
        }

        async fn build(policy: &'static str) -> Result<String, String> {
            let app =
                std::panic::catch_unwind(|| App::<()>::new().with(csp(CspConfig::new(policy))));
            match app {
                Ok(app) => Ok(sent(app).await),
                Err(panic) => Err(*panic.downcast::<String>().unwrap()),
            }
        }

        async fn produce() -> Report {
            let multiline = CspConfig::new(
                "default-src 'self';
                 script-src\t'self';\r\n",
            );
            let multiline_nonce = CspConfig::new(
                "default-src 'self';
                 script-src 'nonce-{nonce}'",
            );
            Report {
                multiline: sent(App::new().with(csp(multiline))).await,
                multiline_nonce: sent(App::new().with(csp(multiline_nonce))).await,
                curly_quotes: build("default-src \u{2019}self\u{2019}").await,
                curly_quotes_with_nonce: build("script-src \u{2019}nonce-{nonce}\u{2019}").await,
            }
        }

        fn assert_report(
            Report {
                multiline,
                multiline_nonce,
                curly_quotes,
                curly_quotes_with_nonce,
            }: Report,
        ) -> Result<(), String> {
            if multiline != "default-src 'self'; script-src 'self';" {
                return Err(format!(
                    "expected the policy on one line, got {multiline:?}"
                ));
            }
            if !multiline_nonce.starts_with("default-src 'self'; script-src 'nonce-") {
                return Err(format!("expected a nonce policy, got {multiline_nonce:?}"));
            }
            for refused in [curly_quotes, curly_quotes_with_nonce] {
                match refused {
                    Err(message) if message.contains('\u{2019}') => {}
                    other => {
                        return Err(format!("expected a panic naming the quote, got {other:?}"));
                    }
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
