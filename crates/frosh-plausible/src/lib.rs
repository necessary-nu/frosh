// [spec:frosh:def:plausible.crate]
pub mod dedup;
pub mod detect;
pub mod event;
pub mod frosh;
pub mod headers;
pub mod health;
pub mod outbound;
pub mod proxy;
pub mod tracker;
pub mod transport;

pub use dedup::{
    DedupCache, DedupOptions, FingerprintInputs, InMemoryDedupCache, canonicalize_path,
    fingerprint, xxhash32, xxhash32_hex, xxhash32x2_hex,
};
pub use detect::{
    DEFAULT_DOWNLOAD_EXTS, default_download_extensions, is_download, should_pageview,
};
pub use event::{
    DEFAULT_EVENT_ENDPOINT, EventPayload, ForwardHeaders, RetryOptions, Revenue, SendEventOptions,
    send_event, send_with_asset_retry, send_with_preflight_retry,
};
pub use frosh::{
    AppPlausibleExt, DedupSetting, ExcludeFn, PageviewPredicateFn, PlausibleConfig,
    PlausibleConfigError, PlausibleContextExt, PlausibleMiddleware, TrackDownloads, TrackPageviews,
    install_plausible, try_install_plausible,
};
pub use headers::{
    DEFAULT_IP_HEADERS, IpHeaders, extract_client_ip, extract_referrer, extract_url,
    extract_user_agent, is_ip_address,
};
pub use health::{CheckHealthOptions, DEFAULT_HEALTH_ENDPOINT, HealthResult, check_health};
pub use outbound::{OutboundConfig, OutboundHandler, ValidateTargetFn};
pub use proxy::{PlausibleProxy, ProxyConfig};
pub use tracker::{
    DefaultPropsFn, EventOverrides, OnErrorFn, PlausibleTracker, RemoteAddrFn, TrackRequest,
    TrackerConfig,
};
pub use transport::{
    BoxFuture, PlausibleTransport, ReqwestTransport, TransportError, TransportRequest,
    TransportResponse,
};

#[cfg(test)]
mod tests {
    // [spec:frosh:def:plausible.crate/test]
    #[test]
    fn frosh_crate_remains_decoupled_from_plausible() -> Result<(), String> {
        struct Report {
            mentions_plausible: bool,
            has_default_transport: bool,
        }

        fn produce() -> Report {
            let frosh_manifest = include_str!("../../frosh/Cargo.toml");
            let transport = crate::ReqwestTransport::new();
            let trait_obj: std::sync::Arc<dyn crate::PlausibleTransport> =
                std::sync::Arc::new(transport);
            Report {
                mentions_plausible: frosh_manifest.contains("plausible"),
                has_default_transport: std::sync::Arc::strong_count(&trait_obj) == 1,
            }
        }

        fn assert_report(
            Report {
                mentions_plausible,
                has_default_transport,
            }: Report,
        ) -> Result<(), String> {
            if mentions_plausible {
                return Err("frosh/Cargo.toml must not reference plausible".into());
            }
            if !has_default_transport {
                return Err("ReqwestTransport must construct a PlausibleTransport".into());
            }
            Ok(())
        }

        assert_report(produce())
    }
}
