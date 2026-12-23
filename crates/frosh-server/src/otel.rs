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
    ParentBasedTraceIdRatio(f64),
}

impl TraceSampler {
    fn from_env_value(name: &str, arg: Option<&str>) -> Self {
        let ratio = arg
            .and_then(|s| s.trim().parse::<f64>().ok())
            .unwrap_or(1.0)
            .clamp(0.0, 1.0);
        match name.trim().to_ascii_lowercase().as_str() {
            "always_on" => Self::AlwaysOn,
            "always_off" => Self::AlwaysOff,
            "traceidratio" => Self::TraceIdRatio(ratio),
            "parentbased_always_off" => Self::ParentBasedAlwaysOff,
            "parentbased_traceidratio" => Self::ParentBasedTraceIdRatio(ratio),
            "" | "parentbased_always_on" => Self::ParentBasedAlwaysOn,
            unknown => {
                tracing::warn!(
                    "unknown OTEL_TRACES_SAMPLER {unknown:?}: every new trace is sampled"
                );
                Self::ParentBasedAlwaysOn
            }
        }
    }
}

/// Decides from the trailing half of the trace id, as most OpenTelemetry SDKs
/// do: the leading half may hold a timestamp, and services that share a trace
/// have to agree on it.
fn ratio_samples(ratio: f64, trace_id: &str) -> bool {
    if ratio <= 0.0 {
        return false;
    }
    if ratio >= 1.0 {
        return true;
    }
    let tail = trace_id
        .len()
        .checked_sub(16)
        .and_then(|start| trace_id.get(start..))
        .unwrap_or(trace_id);
    let bucket = u64::from_str_radix(tail, 16).unwrap_or(0);
    (bucket as f64 / u64::MAX as f64) < ratio
}

#[derive(Clone, Debug, PartialEq)]
pub struct OtelConfig {
    pub disabled: bool,
    pub service_name: String,
    pub sampler: TraceSampler,
    pub resource_attributes: BTreeMap<String, String>,
}

impl Default for OtelConfig {
    fn default() -> Self {
        Self {
            disabled: false,
            service_name: "frosh-app".to_owned(),
            sampler: TraceSampler::ParentBasedAlwaysOn,
            resource_attributes: BTreeMap::new(),
        }
    }
}

impl OtelConfig {
    // [spec:frosh:req:runtime-net.opentelemetry+1]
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
        if let Some(val) = lookup("OTEL_TRACES_SAMPLER") {
            let arg = lookup("OTEL_TRACES_SAMPLER_ARG");
            cfg.sampler = TraceSampler::from_env_value(&val, arg.as_deref());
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
        let names = [
            lookup("OTEL_SERVICE_NAME"),
            cfg.resource_attributes.get("service.name").cloned(),
        ];
        if let Some(name) = names.iter().flatten().find(|n| !n.trim().is_empty()) {
            cfg.service_name = name.trim().to_owned();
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
            TraceSampler::TraceIdRatio(ratio) => ratio_samples(ratio, trace_id),
            TraceSampler::ParentBasedTraceIdRatio(ratio) => {
                parent_sampled.unwrap_or_else(|| ratio_samples(ratio, trace_id))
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
    // [spec:frosh:req:runtime-net.opentelemetry+1]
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
    pub resource_attributes: BTreeMap<String, String>,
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

// [spec:frosh:req:runtime-net.opentelemetry+1]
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
    // [spec:frosh:req:runtime-net.opentelemetry+1]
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
                    resource_attributes: config.resource_attributes.clone(),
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
    use std::sync::{Arc, Mutex};

    use poem::endpoint::BoxEndpoint;
    use poem::test::TestClient;

    use super::{OtelConfig, SpanRecord, TraceContext, TraceSampler, opentelemetry_with};
    use crate::App;

    type Spans = Arc<Mutex<Vec<SpanRecord>>>;

    fn config_from(env: &[(&str, &str)]) -> OtelConfig {
        OtelConfig::from_lookup(|key| {
            let (_, value) = env.iter().find(|(name, _)| *name == key)?;
            Some((*value).to_owned())
        })
    }

    fn traced_app(config: OtelConfig) -> (TestClient<BoxEndpoint<'static>>, Spans) {
        let spans = Spans::default();
        let sink = Arc::clone(&spans);
        let client = App::<()>::new()
            .with(opentelemetry_with(config).with_sink(move |record| {
                sink.lock().unwrap().push(record);
            }))
            .get("/orders/42", |ctx| async move {
                ctx.trace_context()
                    .map(|t| t.trace_id.clone())
                    .unwrap_or_default()
            })
            .test_client();
        (client, spans)
    }

    // [spec:frosh:req:runtime-net.opentelemetry+1/test]
    #[tokio::test]
    async fn requests_become_spans_in_the_callers_trace() -> Result<(), String> {
        const TRACE_ID: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
        const CALLER_SPAN: &str = "00f067aa0ba902b7";

        struct Report {
            seen_by_handler: String,
            traceparent: Option<(String, String, bool)>,
            tracestate: String,
            spans: Vec<SpanRecord>,
        }

        async fn produce() -> Report {
            let (client, spans) = traced_app(config_from(&[("OTEL_SERVICE_NAME", "billing")]));
            let request = client
                .get("/orders/42")
                .header("traceparent", format!("00-{TRACE_ID}-{CALLER_SPAN}-01"))
                .header("tracestate", "vendor=abc");
            let response = request.send().await.0;
            let traceparent = response.header("traceparent").unwrap_or_default();
            Report {
                traceparent: TraceContext::parse_traceparent(traceparent),
                tracestate: response.header("tracestate").unwrap_or_default().to_owned(),
                seen_by_handler: response.into_body().into_string().await.unwrap(),
                spans: std::mem::take(&mut *spans.lock().unwrap()),
            }
        }

        fn assert_report(
            Report {
                seen_by_handler,
                traceparent,
                tracestate,
                spans,
            }: Report,
        ) -> Result<(), String> {
            let ([span], Some((trace_id, span_id, sampled))) = (spans.as_slice(), traceparent)
            else {
                return Err(format!("expected one span and a traceparent: {spans:?}"));
            };
            if seen_by_handler != TRACE_ID || trace_id != TRACE_ID || span.trace_id != TRACE_ID {
                return Err(format!("the request left its trace: {trace_id}, {span:?}"));
            }
            if span_id != span.span_id || span.parent_span_id.as_deref() != Some(CALLER_SPAN) {
                return Err(format!("the span is not the caller's child: {span:?}"));
            }
            if !sampled || !span.sampled || tracestate != "vendor=abc" {
                return Err(format!("the trace state was lost: {tracestate}, {span:?}"));
            }
            let request = (span.method.as_str(), span.route.as_str(), span.status_code);
            if span.service_name != "billing" || request != ("GET", "/orders/42", 200) {
                return Err(format!("the span describes another request: {span:?}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:runtime-net.opentelemetry+1/test]
    #[tokio::test]
    async fn a_disabled_sdk_leaves_no_trace() -> Result<(), String> {
        struct Report {
            status: u16,
            traceparent: Option<String>,
            spans: Vec<SpanRecord>,
        }

        async fn produce() -> Report {
            let (client, spans) = traced_app(config_from(&[("OTEL_SDK_DISABLED", "true")]));
            let response = client.get("/orders/42").send().await.0;
            Report {
                status: response.status().as_u16(),
                traceparent: response.header("traceparent").map(str::to_owned),
                spans: std::mem::take(&mut *spans.lock().unwrap()),
            }
        }

        fn assert_report(
            Report {
                status,
                traceparent,
                spans,
            }: Report,
        ) -> Result<(), String> {
            if status != 200 || traceparent.is_some() || !spans.is_empty() {
                return Err(format!("still tracing: {status} {traceparent:?} {spans:?}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    #[test]
    fn invalid_traceparents_are_ignored() -> Result<(), String> {
        struct Report {
            accepted: Vec<&'static str>,
        }

        fn produce() -> Report {
            let invalid = [
                "ff-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
                "00-00000000000000000000000000000000-00f067aa0ba902b7-01",
                "00-4bf92f3577b34da6a3ce929d0e0e4736-0000000000000000-01",
                "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7",
            ];
            Report {
                accepted: invalid
                    .into_iter()
                    .filter(|value| TraceContext::parse_traceparent(value).is_some())
                    .collect(),
            }
        }

        fn assert_report(Report { accepted }: Report) -> Result<(), String> {
            if !accepted.is_empty() {
                return Err(format!("accepted invalid traceparents: {accepted:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:runtime-net.opentelemetry+1/test]
    #[tokio::test]
    async fn parentbased_ratio_samples_only_new_traces() -> Result<(), String> {
        struct Report {
            low_id: bool,
            high_id: bool,
            timestamped_id: bool,
            new_trace: bool,
            sampled_parent: bool,
            unsampled_parent: bool,
        }

        fn config(ratio: &str) -> OtelConfig {
            config_from(&[
                ("OTEL_TRACES_SAMPLER", "parentbased_traceidratio"),
                ("OTEL_TRACES_SAMPLER_ARG", ratio),
            ])
        }

        async fn samples_request(ratio: &str, traceparent: Option<&str>) -> bool {
            let (client, _) = traced_app(config(ratio));
            let mut request = client.get("/orders/42");
            if let Some(parent) = traceparent {
                request = request.header("traceparent", parent);
            }
            let response = request.send().await.0;
            let answered = response.header("traceparent").unwrap();
            TraceContext::parse_traceparent(answered).unwrap().2
        }

        async fn produce() -> Report {
            let tenth = config("0.1");
            Report {
                low_id: tenth.should_sample(None, "ffffffffffffffff0000000000000001"),
                high_id: tenth.should_sample(None, "0000000000000001ffffffffffffffff"),
                timestamped_id: tenth.should_sample(None, "694ab1c2e5f0a1b20c33d44e55f66a77"),
                new_trace: samples_request("0", None).await,
                sampled_parent: samples_request(
                    "0",
                    Some("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"),
                )
                .await,
                unsampled_parent: samples_request(
                    "1",
                    Some("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-00"),
                )
                .await,
            }
        }

        fn assert_report(
            Report {
                low_id,
                high_id,
                timestamped_id,
                new_trace,
                sampled_parent,
                unsampled_parent,
            }: Report,
        ) -> Result<(), String> {
            if new_trace || high_id {
                return Err("a new trace above the ratio must not be sampled".to_owned());
            }
            if !low_id || !timestamped_id {
                return Err("the random tail of the trace id must decide".to_owned());
            }
            if !sampled_parent || unsampled_parent {
                return Err("a parent's decision must win over the ratio".to_owned());
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:runtime-net.opentelemetry+1/test]
    #[tokio::test]
    async fn span_records_carry_the_resource_attributes() -> Result<(), String> {
        struct Report {
            records: Vec<SpanRecord>,
        }

        async fn produce() -> Report {
            let (client, spans) = traced_app(config_from(&[
                ("OTEL_SERVICE_NAME", ""),
                (
                    "OTEL_RESOURCE_ATTRIBUTES",
                    "service.name=billing, region=eu",
                ),
            ]));
            client.get("/orders/42").send().await.assert_status_is_ok();
            let records = std::mem::take(&mut *spans.lock().unwrap());
            Report { records }
        }

        fn assert_report(Report { records }: Report) -> Result<(), String> {
            let [record] = records.as_slice() else {
                return Err(format!("expected one span, got {records:?}"));
            };
            let region = record.resource_attributes.get("region");
            if region.map(String::as_str) != Some("eu") {
                return Err(format!("the span lost its resource: {record:?}"));
            }
            if record.service_name != "billing" {
                return Err(format!("service.name must name the service: {record:?}"));
            }
            Ok(())
        }

        assert_report(produce().await)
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
