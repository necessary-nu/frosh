use std::sync::{Arc, OnceLock};

use poem::http::header::{HeaderName, HeaderValue};

use crate::context::{BoxFuture, Context, Middleware, RouteResult};
use crate::security::{encode_hex, random_bytes};

#[derive(Clone, Debug)]
pub struct CspNonce(pub String);

fn new_nonce() -> String {
    encode_hex(&random_bytes::<16>())
}

#[derive(Clone, Default)]
pub(crate) struct LazyCspNonce(Arc<OnceLock<String>>);

impl LazyCspNonce {
    pub(crate) fn get(&self) -> &str {
        self.0.get_or_init(new_nonce).as_str()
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

// [spec:frosh:req:security.csp+2]
impl<S: Clone + Send + Sync + 'static> Middleware<S> for CspMiddleware {
    fn call(&self, mut ctx: Context<S>) -> BoxFuture<'static, RouteResult> {
        let policy = self.policy.clone();
        let header_name = self.header_name.clone();
        Box::pin(async move {
            let policy = match policy {
                CspPolicy::Static(policy) => {
                    let extensions = ctx.req_mut().extensions_mut();
                    extensions.get_or_insert_default::<LazyCspNonce>();
                    policy
                }
                CspPolicy::Nonce(template) => {
                    // A page's scripts carry one nonce, so a policy outside
                    // this one may have settled it already.
                    let nonce = ctx.csp_nonce().map(ToOwned::to_owned);
                    let nonce = nonce.unwrap_or_else(new_nonce);
                    let policy = header_value(&template.replace("{nonce}", &nonce));
                    ctx.req_mut().extensions_mut().insert(CspNonce(nonce));
                    policy
                }
            };
            let mut resp = ctx.next().await?;
            // Browsers enforce every policy sent, so replacing one from further
            // in would lift what it forbids.
            resp.headers_mut().append(header_name, policy);
            Ok(resp)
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
    use poem::IntoResponse;
    use poem::http::header;

    use crate::{App, Context, CspConfig, csp};

    // [spec:frosh:req:security.csp+2/test]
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

    // [spec:frosh:req:security.csp+2/test]
    #[tokio::test]
    async fn stacked_policies_admit_the_pages_nonce() -> Result<(), String> {
        const NONCE: &str = "script-src 'nonce-{nonce}'";
        const STATIC: &str = "default-src 'self'";

        struct Report {
            cases: Vec<(&'static str, String, String)>,
        }

        async fn produce() -> Report {
            let nonce_page =
                |ctx: Context<()>| async move { ctx.csp_nonce().unwrap_or_default().to_owned() };
            let enforced = |policy| csp(CspConfig::new(policy));
            let reported = |policy| csp(CspConfig::new(policy).report_only(true));
            let mount = |outer, inner| {
                let inner = App::<()>::new().with(inner).get("/", nonce_page);
                App::<()>::new().with(outer).mount_app("/sub", inner)
            };
            let one_app = App::<()>::new()
                .with(enforced(NONCE))
                .with(reported(NONCE))
                .get("/sub", nonce_page);
            let own_header = App::<()>::new()
                .with(enforced(NONCE))
                .get("/sub", |ctx| async move {
                    let nonce = ctx.csp_nonce().unwrap_or_default().to_owned();
                    nonce.with_header(header::CONTENT_SECURITY_POLICY, "frame-ancestors 'none'")
                });
            let read_between = App::<()>::new()
                .with(enforced(STATIC))
                .use_middleware(|ctx| async move {
                    let nonce = ctx.csp_nonce().unwrap_or_default().to_owned();
                    let mut response = ctx.next().await?;
                    let seen = nonce.parse().unwrap();
                    response.headers_mut().insert("x-nonce", seen);
                    Ok::<_, poem::Error>(response)
                })
                .with(enforced(STATIC))
                .get("/sub", nonce_page);

            let mut cases = Vec::new();
            for (label, app, expected) in [
                (
                    "both with a nonce",
                    mount(enforced(NONCE), enforced(NONCE)),
                    "script-src 'nonce-N' | script-src 'nonce-N' | ",
                ),
                (
                    "a reported policy over an enforced one",
                    mount(reported(NONCE), enforced(NONCE)),
                    "script-src 'nonce-N' | script-src 'nonce-N' | ",
                ),
                (
                    "a nonce over none",
                    mount(enforced(NONCE), enforced(STATIC)),
                    "default-src 'self' | script-src 'nonce-N' | ",
                ),
                (
                    "a nonce under none",
                    mount(enforced(STATIC), enforced(NONCE)),
                    "script-src 'nonce-N' | default-src 'self' | ",
                ),
                (
                    "two on one app",
                    one_app,
                    "script-src 'nonce-N' | script-src 'nonce-N' | ",
                ),
                (
                    "a handler's own policy",
                    own_header,
                    "frame-ancestors 'none' | script-src 'nonce-N' | ",
                ),
                (
                    "a middleware between two",
                    read_between,
                    "default-src 'self' | default-src 'self' | N",
                ),
            ] {
                let mut response = app.test_client().get("/sub").send().await.0;
                let nonce = response.take_body().into_string().await.unwrap();
                let headers = response.headers();
                let mut policies: Vec<&str> = Vec::new();
                for name in [
                    header::CONTENT_SECURITY_POLICY,
                    header::CONTENT_SECURITY_POLICY_REPORT_ONLY,
                ] {
                    policies.extend(headers.get_all(name).iter().map(|v| v.to_str().unwrap()));
                }
                let seen = headers.get("x-nonce").map_or("", |v| v.to_str().unwrap());
                let got = format!("{} | {seen}", policies.join(" | ")).replace(&nonce, "N");
                cases.push((label, expected.to_owned(), got));
            }
            Report { cases }
        }

        fn assert_report(Report { cases }: Report) -> Result<(), String> {
            for (label, expected, got) in cases {
                if got != expected {
                    return Err(format!("{label}: expected `{expected}`, got `{got}`"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
