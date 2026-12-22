use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll};
use std::time::Instant;

use poem::http::HeaderValue;

use crate::context::{BoxFuture, Context, Middleware, RouteResult};

#[derive(Clone, Debug, PartialEq)]
pub enum TraceSampler {
    AlwaysOn,
    AlwaysOff,
    ParentBasedAlwaysOn,
    ParentBasedAlwaysOff,
    TraceIdRatio(f64),
}

#[derive(Clone, Debug, PartialEq)]
pub struct OtelConfig {
    pub disabled: bool,
    pub service_name: String,
    pub otlp_endpoint: Option<String>,
    pub sampler: TraceSampler,
    pub resource_attributes: BTreeMap<String, String>,
}

impl Default for OtelConfig {
    fn default() -> Self {
        Self {
            disabled: false,
            service_name: "frosh-app".to_owned(),
            otlp_endpoint: None,
            sampler: TraceSampler::ParentBasedAlwaysOn,
            resource_attributes: BTreeMap::new(),
        }
    }
}

impl OtelConfig {
    // [spec:frosh:req:runtime-net.opentelemetry]
    pub fn from_env() -> Self {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    pub fn from_lookup<F>(lookup: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        let mut cfg = Self::default();
        if let Some(val) = lookup("OTEL_SDK_DISABLED") {
            cfg.disabled = val.trim().eq_ignore_ascii_case("true");
        }
        if let Some(val) = lookup("OTEL_SERVICE_NAME")
            && !val.trim().is_empty()
        {
            cfg.service_name = val.trim().to_owned();
        }
        if let Some(val) = lookup("OTEL_EXPORTER_OTLP_ENDPOINT")
            && !val.trim().is_empty()
        {
            cfg.otlp_endpoint = Some(val.trim().to_owned());
        }
        if let Some(val) = lookup("OTEL_TRACES_SAMPLER") {
            let ratio = lookup("OTEL_TRACES_SAMPLER_ARG")
                .and_then(|s| s.trim().parse::<f64>().ok())
                .unwrap_or(1.0)
                .clamp(0.0, 1.0);
            cfg.sampler = match val.trim().to_ascii_lowercase().as_str() {
                "always_on" => TraceSampler::AlwaysOn,
                "always_off" => TraceSampler::AlwaysOff,
                "parentbased_always_off" => TraceSampler::ParentBasedAlwaysOff,
                "traceidratio" => TraceSampler::TraceIdRatio(ratio),
                _ => TraceSampler::ParentBasedAlwaysOn,
            };
        }
        if let Some(raw) = lookup("OTEL_RESOURCE_ATTRIBUTES") {
            for pair in raw.split(',') {
                if let Some((k, v)) = pair.split_once('=') {
                    let key = k.trim();
                    let val = v.trim();
                    if !key.is_empty() {
                        cfg.resource_attributes
                            .insert(key.to_owned(), val.to_owned());
                    }
                }
            }
        }
        cfg
    }

    fn should_sample(&self, parent_sampled: Option<bool>, trace_id: &str) -> bool {
        if self.disabled {
            return false;
        }
        match self.sampler {
            TraceSampler::AlwaysOn => true,
            TraceSampler::AlwaysOff => false,
            TraceSampler::ParentBasedAlwaysOn => parent_sampled.unwrap_or(true),
            TraceSampler::ParentBasedAlwaysOff => parent_sampled.unwrap_or(false),
            TraceSampler::TraceIdRatio(ratio) => {
                if ratio <= 0.0 {
                    return false;
                }
                if ratio >= 1.0 {
                    return true;
                }
                let prefix = trace_id.get(..16).unwrap_or(trace_id);
                let bucket = u64::from_str_radix(prefix, 16).unwrap_or(0);
                (bucket as f64 / u64::MAX as f64) < ratio
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceContext {
    pub trace_id: String,
    pub span_id: String,
    pub parent_span_id: Option<String>,
    pub sampled: bool,
    pub tracestate: Option<String>,
}

impl TraceContext {
    // [spec:frosh:req:runtime-net.opentelemetry]
    pub fn parse_traceparent(header_val: &str) -> Option<(String, String, bool)> {
        let mut parts = header_val.trim().split('-');
        let version = parts.next()?;
        let trace_id = parts.next()?;
        let parent_id = parts.next()?;
        let flags = parts.next()?;
        if parts.next().is_some() {
            return None;
        }
        if version.len() != 2 || !is_lower_hex(version) || version == "ff" {
            return None;
        }
        if trace_id.len() != 32 || !is_lower_hex(trace_id) || trace_id.bytes().all(|b| b == b'0') {
            return None;
        }
        if parent_id.len() != 16 || !is_lower_hex(parent_id) || parent_id.bytes().all(|b| b == b'0')
        {
            return None;
        }
        if flags.len() != 2 || !is_lower_hex(flags) {
            return None;
        }
        let flag_byte = u8::from_str_radix(flags, 16).ok()?;
        Some((
            trace_id.to_owned(),
            parent_id.to_owned(),
            (flag_byte & 0x01) == 0x01,
        ))
    }

    pub fn to_traceparent(&self) -> String {
        let flags = if self.sampled { "01" } else { "00" };
        format!("00-{}-{}-{flags}", self.trace_id, self.span_id)
    }
}

fn is_lower_hex(s: &str) -> bool {
    s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

fn random_hex<const N: usize>() -> String {
    let mut buf = [0u8; N];
    let _ = getrandom::fill(&mut buf);
    if buf.iter().all(|&b| b == 0) {
        buf[N - 1] = 1;
    }
    let mut out = String::with_capacity(N * 2);
    for byte in buf {
        out.push(HEX_DIGITS[(byte >> 4) as usize] as char);
        out.push(HEX_DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpanRecord {
    pub service_name: String,
    pub method: String,
    pub route: String,
    pub status_code: u16,
    pub trace_id: String,
    pub span_id: String,
    pub parent_span_id: Option<String>,
    pub sampled: bool,
    pub duration_micros: u128,
}

type SpanSink = Arc<dyn Fn(SpanRecord) + Send + Sync>;

struct SpanFuture<F> {
    inner: F,
    span: tracing::Span,
}

impl<F: Future> Future for SpanFuture<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Self::Output> {
        let this = unsafe { self.get_unchecked_mut() };
        let _guard = this.span.enter();
        unsafe { Pin::new_unchecked(&mut this.inner) }.poll(cx)
    }
}

#[derive(Clone)]
pub struct OtelMiddleware {
    config: Arc<OtelConfig>,
    sink: Option<SpanSink>,
}

impl OtelMiddleware {
    pub fn with_sink<F>(mut self, sink: F) -> Self
    where
        F: Fn(SpanRecord) + Send + Sync + 'static,
    {
        self.sink = Some(Arc::new(sink));
        self
    }
}

// [spec:frosh:req:runtime-net.opentelemetry]
pub fn opentelemetry() -> OtelMiddleware {
    OtelMiddleware {
        config: Arc::new(OtelConfig::from_env()),
        sink: None,
    }
}

pub fn opentelemetry_with(config: OtelConfig) -> OtelMiddleware {
    OtelMiddleware {
        config: Arc::new(config),
        sink: None,
    }
}

impl<S: Clone + Send + Sync + 'static> Middleware<S> for OtelMiddleware {
    // [spec:frosh:req:runtime-net.opentelemetry]
    fn call(&self, mut ctx: Context<S>) -> BoxFuture<'static, RouteResult> {
        let config = Arc::clone(&self.config);
        let sink = self.sink.clone();

        Box::pin(async move {
            if config.disabled {
                return ctx.next().await;
            }

            let sink_meta = sink.is_some().then(|| {
                (
                    ctx.req().method().as_str().to_owned(),
                    ctx.url().path().to_owned(),
                )
            });
            let incoming_tp = ctx
                .req()
                .headers()
                .get("traceparent")
                .and_then(|v| v.to_str().ok())
                .and_then(TraceContext::parse_traceparent);
            let tracestate = ctx
                .req()
                .headers()
                .get("tracestate")
                .and_then(|v| v.to_str().ok())
                .and_then(sanitize_tracestate);

            let (trace_id, parent_span_id, parent_sampled) = match incoming_tp {
                Some((tid, pid, sampled)) => (tid, Some(pid), Some(sampled)),
                None => (random_hex::<16>(), None, None),
            };
            let span_id = random_hex::<8>();
            let sampled = config.should_sample(parent_sampled, &trace_id);

            let span = {
                let method_str = ctx.req().method().as_str();
                let route_str = ctx.url().path();
                tracing::info_span!(
                    "http.request",
                    otel.name = %format_args!("{method_str} {route_str}"),
                    service.name = %config.service_name,
                    http.request.method = method_str,
                    http.route = route_str,
                    http.response.status_code = tracing::field::Empty,
                    trace_id = %trace_id,
                    span_id = %span_id,
                    parent_span_id = parent_span_id.as_deref().unwrap_or(""),
                )
            };

            let trace_ctx = TraceContext {
                trace_id,
                span_id,
                parent_span_id,
                sampled,
                tracestate,
            };
            let out_traceparent = HeaderValue::from_str(&trace_ctx.to_traceparent()).ok();
            let out_tracestate = trace_ctx
                .tracestate
                .as_deref()
                .and_then(|ts| HeaderValue::from_str(ts).ok());

            let sink_ids = if sink.is_some() {
                ctx.req_mut().extensions_mut().insert(trace_ctx.clone());
                Some((
                    trace_ctx.trace_id,
                    trace_ctx.span_id,
                    trace_ctx.parent_span_id,
                ))
            } else {
                ctx.req_mut().extensions_mut().insert(trace_ctx);
                None
            };

            let started = Instant::now();
            let result = SpanFuture {
                inner: ctx.next(),
                span: span.clone(),
            }
            .await;
            let duration_micros = started.elapsed().as_micros();

            let status_code = match &result {
                Ok(res) => res.status().as_u16(),
                Err(err) => err.status().as_u16(),
            };
            span.record("http.response.status_code", status_code);

            if let (
                Some(sink_fn),
                Some((method, route)),
                Some((trace_id, span_id, parent_span_id)),
            ) = (sink, sink_meta, sink_ids)
            {
                sink_fn(SpanRecord {
                    service_name: config.service_name.clone(),
                    method,
                    route,
                    status_code,
                    trace_id,
                    span_id,
                    parent_span_id,
                    sampled,
                    duration_micros,
                });
            }

            let mut response = result?;
            if let Some(val) = out_traceparent {
                response.headers_mut().insert("traceparent", val);
            }
            if let Some(val) = out_tracestate {
                response.headers_mut().insert("tracestate", val);
            }
            Ok(response)
        })
    }
}

const MAX_TRACESTATE_BYTES: usize = 512;
const MAX_TRACESTATE_MEMBERS: usize = 32;

fn sanitize_tracestate(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return None;
    }
    let mut out = String::new();
    let mut count = 0usize;
    for member in trimmed.split(',') {
        let item = member.trim();
        if item.is_empty() {
            continue;
        }
        if count >= MAX_TRACESTATE_MEMBERS {
            break;
        }
        let extra = if out.is_empty() {
            item.len()
        } else {
            item.len() + 1
        };
        if out.len() + extra > MAX_TRACESTATE_BYTES {
            break;
        }
        if !out.is_empty() {
            out.push(',');
        }
        out.push_str(item);
        count += 1;
    }
    if out.is_empty() { None } else { Some(out) }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use poem::http::StatusCode;

    use super::{OtelConfig, SpanRecord, TraceContext, TraceSampler, opentelemetry_with};
    use crate::App;

    // [spec:frosh:req:runtime-net.opentelemetry/test]
    #[tokio::test]
    async fn otel_records_spans_propagates_w3c_and_honors_env() {
        let env = HashMap::from([
            ("OTEL_SERVICE_NAME", "frosh-billing"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://127.0.0.1:4318"),
            ("OTEL_TRACES_SAMPLER", "parentbased_always_on"),
            ("OTEL_RESOURCE_ATTRIBUTES", "env=staging,region=eu"),
        ]);
        let cfg = OtelConfig::from_lookup(|k| env.get(k).map(|v| (*v).to_owned()));
        assert_eq!(cfg.service_name, "frosh-billing");
        assert_eq!(cfg.otlp_endpoint.as_deref(), Some("http://127.0.0.1:4318"));
        assert_eq!(cfg.sampler, TraceSampler::ParentBasedAlwaysOn);
        assert_eq!(
            cfg.resource_attributes.get("env").map(String::as_str),
            Some("staging")
        );

        let spans: Arc<Mutex<Vec<SpanRecord>>> = Arc::new(Mutex::new(Vec::new()));
        let sink_ref = Arc::clone(&spans);
        let client = App::<()>::new()
            .with(opentelemetry_with(cfg).with_sink(move |rec| {
                sink_ref.lock().unwrap().push(rec);
            }))
            .get("/orders/42", |ctx| async move {
                let trace = ctx.trace_context().unwrap();
                format!("{}:{:?}", trace.trace_id, trace.parent_span_id)
            })
            .test_client();

        let incoming_tid = "4bf92f3577b34da6a3ce929d0e0e4736";
        let incoming_pid = "00f067aa0ba902b7";
        let incoming = format!("00-{incoming_tid}-{incoming_pid}-01");

        let res = client
            .get("/orders/42")
            .header("traceparent", &incoming)
            .header("tracestate", "vendor=abc")
            .send()
            .await;
        res.assert_status(StatusCode::OK);
        res.assert_header("tracestate", "vendor=abc");
        let out_tp = res
            .0
            .headers()
            .get("traceparent")
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        let (out_tid, out_sid, out_sampled) = TraceContext::parse_traceparent(&out_tp).unwrap();
        assert_eq!(out_tid, incoming_tid);
        assert_ne!(out_sid, incoming_pid);
        assert!(out_sampled);
        res.assert_text(format!("{incoming_tid}:Some(\"{incoming_pid}\")"))
            .await;

        {
            let recorded = spans.lock().unwrap();
            assert_eq!(recorded.len(), 1);
            assert_eq!(recorded[0].service_name, "frosh-billing");
            assert_eq!(recorded[0].method, "GET");
            assert_eq!(recorded[0].route, "/orders/42");
            assert_eq!(recorded[0].status_code, 200);
            assert_eq!(recorded[0].trace_id, incoming_tid);
            assert_eq!(recorded[0].parent_span_id.as_deref(), Some(incoming_pid));
            assert!(recorded[0].sampled);
        }

        assert!(
            TraceContext::parse_traceparent(
                "ff-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"
            )
            .is_none()
        );
        assert!(
            TraceContext::parse_traceparent(
                "00-00000000000000000000000000000000-00f067aa0ba902b7-01"
            )
            .is_none()
        );

        let disabled =
            OtelConfig::from_lookup(|k| (k == "OTEL_SDK_DISABLED").then(|| "true".to_owned()));
        assert!(disabled.disabled);
        let disabled_spans: Arc<Mutex<Vec<SpanRecord>>> = Arc::new(Mutex::new(Vec::new()));
        let ds = Arc::clone(&disabled_spans);
        let disabled_client = App::<()>::new()
            .with(opentelemetry_with(disabled).with_sink(move |rec| {
                ds.lock().unwrap().push(rec);
            }))
            .get("/ping", |_ctx| async { "ok" })
            .test_client();
        let r2 = disabled_client.get("/ping").send().await;
        r2.assert_status_is_ok();
        r2.assert_header_is_not_exist("traceparent");
        assert!(disabled_spans.lock().unwrap().is_empty());
    }

    #[test]
    fn otel_sampler_handles_non_ascii_trace_ids() -> Result<(), String> {
        struct Report {
            non_ascii_sampled: bool,
            zero_sampled: bool,
            max_sampled: bool,
        }

        fn produce() -> Report {
            let cfg = OtelConfig {
                sampler: TraceSampler::TraceIdRatio(0.5),
                ..OtelConfig::default()
            };
            Report {
                non_ascii_sampled: cfg.should_sample(None, "a🎉🎉🎉🎉🎉"),
                zero_sampled: cfg.should_sample(None, "0000000000000000"),
                max_sampled: cfg.should_sample(None, "ffffffffffffffff"),
            }
        }

        fn assert_report(
            Report {
                non_ascii_sampled,
                zero_sampled,
                max_sampled,
            }: Report,
        ) -> Result<(), String> {
            if !non_ascii_sampled {
                return Err("non-ascii trace id fallback bucket 0 should sample at 0.5".to_owned());
            }
            if !zero_sampled {
                return Err("zero trace id bucket should sample at 0.5".to_owned());
            }
            if max_sampled {
                return Err("max trace id bucket should not sample at 0.5".to_owned());
            }
            Ok(())
        }

        assert_report(produce())
    }

    #[test]
    fn otel_bounds_reflected_tracestate_header() -> Result<(), String> {
        struct Report {
            oversized_len: usize,
            member_count: usize,
            single_huge_dropped: bool,
        }

        fn produce() -> Report {
            let huge_members: String = (0..40)
                .map(|i| format!("k{i}=val{i}"))
                .collect::<Vec<_>>()
                .join(",");
            let bounded_members = super::sanitize_tracestate(&huge_members).unwrap_or_default();
            let member_count = bounded_members.split(',').filter(|s| !s.is_empty()).count();

            let long_state: String = (0..30)
                .map(|i| format!("vendor{i}={}", "x".repeat(25)))
                .collect::<Vec<_>>()
                .join(",");

            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let oversized_len = rt.block_on(async {
                let client = App::<()>::new()
                    .with(opentelemetry_with(OtelConfig::default()))
                    .get("/ok", |_ctx| async { "ok" })
                    .test_client();
                let res = client
                    .get("/ok")
                    .header("tracestate", &long_state)
                    .send()
                    .await;
                res.0
                    .headers()
                    .get("tracestate")
                    .and_then(|v| v.to_str().ok())
                    .map(str::len)
                    .unwrap_or(0)
            });

            let single_huge = format!("k={}", "a".repeat(600));
            let single_huge_dropped = super::sanitize_tracestate(&single_huge).is_none();

            Report {
                oversized_len,
                member_count,
                single_huge_dropped,
            }
        }

        fn assert_report(
            Report {
                oversized_len,
                member_count,
                single_huge_dropped,
            }: Report,
        ) -> Result<(), String> {
            if oversized_len == 0 || oversized_len > 512 {
                return Err(format!(
                    "expected reflected tracestate in 1..=512 bytes, got {oversized_len}"
                ));
            }
            if member_count != 32 {
                return Err(format!("expected 32 capped members, got {member_count}"));
            }
            if !single_huge_dropped {
                return Err("single >512 byte tracestate member must be dropped".to_owned());
            }
            Ok(())
        }

        assert_report(produce())
    }
}
