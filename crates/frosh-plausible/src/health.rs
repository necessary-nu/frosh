use std::collections::BTreeMap;
use std::time::Duration;

use poem::http::{HeaderMap, Method, StatusCode};
use serde_json::Value;

use crate::transport::{PlausibleTransport, TransportError, TransportRequest};

pub const DEFAULT_HEALTH_ENDPOINT: &str = "https://plausible.io/api/health";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HealthResult {
    pub ok: bool,
    pub status: StatusCode,
    pub subsystems: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug)]
pub struct CheckHealthOptions<'a> {
    pub endpoint: Option<&'a str>,
    pub timeout: Duration,
}

impl Default for CheckHealthOptions<'_> {
    fn default() -> Self {
        Self {
            endpoint: None,
            timeout: Duration::from_secs(5),
        }
    }
}

// [spec:frosh:req:plausible.proxy-and-outbound]
pub async fn check_health(
    transport: &dyn PlausibleTransport,
    opts: CheckHealthOptions<'_>,
) -> Result<HealthResult, TransportError> {
    let endpoint = opts.endpoint.unwrap_or(DEFAULT_HEALTH_ENDPOINT).to_owned();
    let res = transport
        .send(TransportRequest {
            method: Method::GET,
            url: endpoint,
            headers: HeaderMap::new(),
            body: Vec::new(),
            timeout: opts.timeout,
        })
        .await?;

    let mut subsystems = BTreeMap::new();
    if let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(&res.body) {
        for (k, v) in map {
            let rendered = match v {
                Value::String(s) => s,
                other => other.to_string(),
            };
            subsystems.insert(k, rendered);
        }
    }

    let ok = res.status.is_success() && subsystems.values().all(|status| status == "ok");
    Ok(HealthResult {
        ok,
        status: res.status,
        subsystems,
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use parking_lot::Mutex;
    use poem::http::{HeaderMap, StatusCode};

    use super::{CheckHealthOptions, DEFAULT_HEALTH_ENDPOINT, check_health};
    use crate::transport::{
        BoxFuture, PlausibleTransport, TransportError, TransportRequest, TransportResponse,
    };

    struct HealthMock {
        response: Result<(StatusCode, Vec<u8>), TransportError>,
        seen_urls: Mutex<Vec<String>>,
    }

    impl HealthMock {
        fn new(response: Result<(StatusCode, Vec<u8>), TransportError>) -> Self {
            Self {
                response,
                seen_urls: Mutex::new(Vec::new()),
            }
        }
    }

    impl PlausibleTransport for HealthMock {
        fn send(
            &self,
            req: TransportRequest,
        ) -> BoxFuture<'static, Result<TransportResponse, TransportError>> {
            self.seen_urls.lock().push(req.url);
            let out = self
                .response
                .clone()
                .map(|(status, body)| TransportResponse {
                    status,
                    headers: HeaderMap::new(),
                    body,
                });
            Box::pin(async move { out })
        }
    }

    // [spec:frosh:req:plausible.proxy-and-outbound/test]
    #[tokio::test]
    async fn check_health_evaluates_status_and_subsystems() -> Result<(), String> {
        struct Report {
            healthy_ok: bool,
            healthy_postgres: Option<String>,
            default_url_used: bool,
            degraded_ok: bool,
            down_ok: bool,
            down_status: u16,
            plain_text_ok: bool,
            plain_text_empty: bool,
            network_err: bool,
            custom_url_used: bool,
        }

        async fn produce() -> Report {
            let healthy = HealthMock::new(Ok((
                StatusCode::OK,
                br#"{"sessions":"ok","postgres":"ok"}"#.to_vec(),
            )));
            let healthy_res = check_health(&healthy, CheckHealthOptions::default())
                .await
                .unwrap();

            let degraded = HealthMock::new(Ok((
                StatusCode::OK,
                br#"{"sessions":"ok","clickhouse":"degraded"}"#.to_vec(),
            )));
            let degraded_res = check_health(&degraded, CheckHealthOptions::default())
                .await
                .unwrap();

            let down = HealthMock::new(Ok((
                StatusCode::SERVICE_UNAVAILABLE,
                br#"{"sessions":"down"}"#.to_vec(),
            )));
            let down_res = check_health(
                &down,
                CheckHealthOptions {
                    endpoint: Some("https://self.example/api/health"),
                    timeout: Duration::from_millis(100),
                },
            )
            .await
            .unwrap();

            let plain = HealthMock::new(Ok((StatusCode::OK, b"plain text".to_vec())));
            let plain_res = check_health(&plain, CheckHealthOptions::default())
                .await
                .unwrap();

            let failing = HealthMock::new(Err(TransportError::Preflight("unreachable".into())));
            let network_err = check_health(&failing, CheckHealthOptions::default())
                .await
                .is_err();

            Report {
                healthy_ok: healthy_res.ok,
                healthy_postgres: healthy_res.subsystems.get("postgres").cloned(),
                default_url_used: healthy.seen_urls.lock()[0] == DEFAULT_HEALTH_ENDPOINT,
                degraded_ok: degraded_res.ok,
                down_ok: down_res.ok,
                down_status: down_res.status.as_u16(),
                plain_text_ok: plain_res.ok,
                plain_text_empty: plain_res.subsystems.is_empty(),
                network_err,
                custom_url_used: down.seen_urls.lock()[0] == "https://self.example/api/health",
            }
        }

        fn assert_report(
            Report {
                healthy_ok,
                healthy_postgres,
                default_url_used,
                degraded_ok,
                down_ok,
                down_status,
                plain_text_ok,
                plain_text_empty,
                network_err,
                custom_url_used,
            }: Report,
        ) -> Result<(), String> {
            if !healthy_ok || healthy_postgres.as_deref() != Some("ok") || !default_url_used {
                return Err(format!(
                    "healthy check failed: ok={healthy_ok} pg={healthy_postgres:?} default={default_url_used}"
                ));
            }
            if degraded_ok || down_ok || down_status != 503 || !custom_url_used {
                return Err(format!(
                    "unhealthy check failed: deg={degraded_ok} down={down_ok} status={down_status} custom={custom_url_used}"
                ));
            }
            if !plain_text_ok || !plain_text_empty || !network_err {
                return Err(format!(
                    "edge checks failed: plain_ok={plain_text_ok} empty={plain_text_empty} err={network_err}"
                ));
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
