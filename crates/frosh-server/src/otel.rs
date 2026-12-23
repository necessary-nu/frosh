use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll};
use std::time::Instant;

use poem::http::{HeaderValue, Method};

use crate::context::{BoxFuture, Context, Middleware, RouteResult};
use crate::route_name::RouteName;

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
    // [spec:frosh:req:runtime-net.opentelemetry+2]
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
    // [spec:frosh:req:runtime-net.opentelemetry+2]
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

type FillRandom = fn(&mut [u8]) -> Result<(), getrandom::Error>;

fn random_id<const N: usize>(fill: FillRandom) -> Result<String, getrandom::Error> {
    let mut buf = [0u8; N];
    // An id of zeros alone is invalid.
    while buf.iter().all(|&b| b == 0) {
        fill(&mut buf)?;
    }
    let mut out = String::with_capacity(N * 2);
    for byte in buf {
        out.push(HEX_DIGITS[(byte >> 4) as usize] as char);
        out.push(HEX_DIGITS[(byte & 0x0f) as usize] as char);
    }
    Ok(out)
}

const UNMATCHED_ROUTE: &str = "unmatched";

/// The method to record and the one to put into the span's name. A client may
/// send any word for a method, so OpenTelemetry has those it does not know
/// recorded as these two.
fn method_names(method: &Method) -> (&'static str, &'static str) {
    const KNOWN: [&str; 9] = [
        "GET", "HEAD", "POST", "PUT", "DELETE", "CONNECT", "OPTIONS", "TRACE", "PATCH",
    ];
    match KNOWN.into_iter().find(|known| *known == method.as_str()) {
        Some(known) => (known, known),
        None => ("_OTHER", "HTTP"),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpanRecord {
    pub service_name: String,
    pub method: String,
    /// The pattern of the matched route, or `unmatched`. Never the path
    /// itself, which can hold secrets and never runs out of new values.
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
    fill_random: FillRandom,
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

// [spec:frosh:req:runtime-net.opentelemetry+2]
pub fn opentelemetry() -> OtelMiddleware {
    opentelemetry_with(OtelConfig::from_env())
}

pub fn opentelemetry_with(config: OtelConfig) -> OtelMiddleware {
    OtelMiddleware {
        config: Arc::new(config),
        sink: None,
        fill_random: getrandom::fill,
    }
}

impl<S: Clone + Send + Sync + 'static> Middleware<S> for OtelMiddleware {
    // [spec:frosh:req:runtime-net.opentelemetry+2]
    fn call(&self, mut ctx: Context<S>) -> BoxFuture<'static, RouteResult> {
        let config = Arc::clone(&self.config);
        let sink = self.sink.clone();
        let fill_random = self.fill_random;

        Box::pin(async move {
            if config.disabled {
                return ctx.next().await;
            }

            let (trace_id, span_id) =
                match (random_id::<16>(fill_random), random_id::<8>(fill_random)) {
                    (Ok(trace_id), Ok(span_id)) => (trace_id, span_id),
                    (Err(err), _) | (_, Err(err)) => {
                        tracing::error!("a request goes untraced for want of a random id: {err}");
                        return ctx.next().await;
                    }
                };
            let incoming_tp = ctx
                .req()
                .headers()
                .get("traceparent")
                .and_then(|v| v.to_str().ok())
                .and_then(TraceContext::parse_traceparent);
            // It extends a traceparent, and means nothing without one.
            let tracestate = incoming_tp.as_ref().and_then(|_| {
                let headers = ctx.req().headers().get_all("tracestate").iter();
                valid_tracestate(headers.filter_map(|value| value.to_str().ok()))
            });

            let (trace_id, parent_span_id, parent_sampled) = match incoming_tp {
                Some((tid, pid, sampled)) => (tid, Some(pid), Some(sampled)),
                None => (trace_id, None, None),
            };
            let sampled = config.should_sample(parent_sampled, &trace_id);

            let (method, method_in_name) = method_names(ctx.req().method());
            let span = tracing::info_span!(
                "http.request",
                otel.name = tracing::field::Empty,
                service.name = %config.service_name,
                http.request.method = method,
                http.route = tracing::field::Empty,
                http.response.status_code = tracing::field::Empty,
                trace_id = %trace_id,
                span_id = %span_id,
                parent_span_id = parent_span_id.as_deref().unwrap_or(""),
            );
            // A traced app around this one waits for the same name.
            let route_name = ctx.req().extensions().get::<RouteName>();
            let route_name = route_name.cloned().unwrap_or_default();
            route_name.name_when_known(span.clone(), method_in_name);
            ctx.req_mut().extensions_mut().insert(route_name.clone());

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
            let route = route_name.pattern();
            if route.is_none() {
                span.record("otel.name", method_in_name);
            }

            if let (Some(sink_fn), Some((trace_id, span_id, parent_span_id))) = (sink, sink_ids) {
                sink_fn(SpanRecord {
                    service_name: config.service_name.clone(),
                    method: method.to_owned(),
                    route: route.unwrap_or_else(|| UNMATCHED_ROUTE.to_owned()),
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

/// The valid members of all `tracestate` headers, up to the size and number
/// that the W3C asks everyone to pass on.
fn valid_tracestate<'a>(headers: impl Iterator<Item = &'a str>) -> Option<String> {
    let mut out = String::new();
    let mut keys = Vec::new();
    for member in headers.flat_map(|header| header.split(',')) {
        let member = member.trim_matches([' ', '\t']);
        let Some(key) = tracestate_key(member) else {
            continue;
        };
        // The first of a key is the newest, and there may be only one.
        if keys.contains(&key) {
            continue;
        }
        let separator = usize::from(!out.is_empty());
        if keys.len() == MAX_TRACESTATE_MEMBERS
            || out.len() + separator + member.len() > MAX_TRACESTATE_BYTES
        {
            break;
        }
        if !out.is_empty() {
            out.push(',');
        }
        out.push_str(member);
        keys.push(key);
    }
    (!out.is_empty()).then_some(out)
}

/// The key of a `tracestate` member, `None` when key or value are not what the
/// W3C allows.
fn tracestate_key(member: &str) -> Option<&str> {
    let (key, value) = member.split_once('=')?;
    let is_key_byte =
        |b: u8| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-' | b'*' | b'/' | b'@');
    let is_valid_key = key.len() <= 256
        && key.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && key.bytes().all(is_key_byte)
        && key.bytes().filter(|&b| b == b'@').count() <= 1;
    let is_valid_value = (1..=256).contains(&value.len())
        && value.bytes().all(|b| matches!(b, b' '..=b'~') && b != b'=');
    (is_valid_key && is_valid_value).then_some(key)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use poem::endpoint::BoxEndpoint;
    use poem::test::TestClient;

    use super::{
        OtelConfig, SpanRecord, TraceContext, TraceSampler, opentelemetry, opentelemetry_with,
    };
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

    // [spec:frosh:req:runtime-net.opentelemetry+2/test]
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

    // [spec:frosh:req:runtime-net.opentelemetry+2/test]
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

    // [spec:frosh:req:runtime-net.opentelemetry+2/test]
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

    // [spec:frosh:req:runtime-net.opentelemetry+2/test]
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

    // [spec:frosh:req:runtime-net.opentelemetry+2/test]
    #[tokio::test]
    async fn only_valid_tracestate_members_are_passed_on() -> Result<(), String> {
        const TRACEPARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

        struct Report {
            mixed: Option<String>,
            two_headers: Option<String>,
            too_many: Option<String>,
            too_long: Option<String>,
            without_a_parent: Option<String>,
        }

        async fn tracestate(headers: &[(&str, &str)]) -> Option<String> {
            let (client, _) = traced_app(OtelConfig::default());
            let request = headers
                .iter()
                .fold(client.get("/orders/42"), |request, (name, value)| {
                    request.header(*name, *value)
                });
            let response = request.send().await.0;
            response.header("tracestate").map(str::to_owned)
        }

        async fn produce() -> Report {
            let parent = ("traceparent", TRACEPARENT);
            let mixed = "a=1, B=2,=3,c,d=,e=x=y,\tt@v=ok , t@v@w=4, a=5,g=two words,,h/*-_=~";
            let mixed = format!("{mixed},k={},b=2", "v".repeat(257));
            let numbered = |count: usize, value: &str| {
                let members: Vec<_> = (0..count).map(|i| format!("k{i}={value}")).collect();
                members.join(",")
            };
            Report {
                mixed: tracestate(&[parent, ("tracestate", &mixed)]).await,
                two_headers: tracestate(&[parent, ("tracestate", "a=1"), ("tracestate", "b=2")])
                    .await,
                too_many: tracestate(&[parent, ("tracestate", &numbered(40, "v"))]).await,
                too_long: tracestate(&[parent, ("tracestate", &numbered(9, &"v".repeat(100)))])
                    .await,
                without_a_parent: tracestate(&[("tracestate", "a=1")]).await,
            }
        }

        fn assert_report(
            Report {
                mixed,
                two_headers,
                too_many,
                too_long,
                without_a_parent,
            }: Report,
        ) -> Result<(), String> {
            if mixed.as_deref() != Some("a=1,t@v=ok,g=two words,h/*-_=~,b=2") {
                return Err(format!("passed on invalid members: {mixed:?}"));
            }
            if two_headers.as_deref() != Some("a=1,b=2") {
                return Err(format!("lost a header: {two_headers:?}"));
            }
            let members = too_many.unwrap_or_default().split(',').count();
            if members != 32 {
                return Err(format!("expected 32 of 40 members, got {members}"));
            }
            let len = too_long.unwrap_or_default().len();
            if !(300..=512).contains(&len) {
                return Err(format!("expected what fits 512 bytes, got {len}"));
            }
            if without_a_parent.is_some() {
                return Err("a tracestate needs a traceparent".to_owned());
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    #[tokio::test]
    async fn no_random_ids_means_no_trace() -> Result<(), String> {
        struct Report {
            status: u16,
            traceparent: Option<String>,
            spans: Vec<SpanRecord>,
        }

        async fn produce() -> Report {
            let spans = Spans::default();
            let sink = Arc::clone(&spans);
            let mut otel = opentelemetry().with_sink(move |record| {
                sink.lock().unwrap().push(record);
            });
            otel.fill_random = |_| Err(getrandom::Error::UNSUPPORTED);
            let app = App::<()>::new().with(otel).get("/", |_ctx| async { "ok" });
            let response = app.test_client().get("/").send().await.0;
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
            if status != 200 {
                return Err(format!("the request failed with its trace: {status}"));
            }
            if traceparent.is_some() || !spans.is_empty() {
                return Err(format!(
                    "traced under a made up id: {traceparent:?} {spans:?}"
                ));
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
