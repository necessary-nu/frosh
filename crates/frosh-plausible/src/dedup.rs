use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use url::Url;

const PRIME1: u32 = 0x9E37_79B1;
const PRIME2: u32 = 0x85EB_CA77;
const PRIME3: u32 = 0xC2B2_AE3D;
const PRIME4: u32 = 0x27D4_EB2F;
const PRIME5: u32 = 0x1656_67B1;

// [spec:frosh:req:plausible.dedup]
pub trait DedupCache: Send + Sync + 'static {
    fn register(&self, fingerprint: &str);
    fn claim(&self, fingerprint: &str) -> bool;
    fn size(&self) -> usize;
}

#[derive(Clone)]
pub struct DedupOptions {
    pub ttl: Duration,
    pub max_entries: usize,
    clock: Option<Arc<dyn Fn() -> Duration + Send + Sync>>,
}

impl std::fmt::Debug for DedupOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DedupOptions")
            .field("ttl", &self.ttl)
            .field("max_entries", &self.max_entries)
            .finish()
    }
}

impl Default for DedupOptions {
    fn default() -> Self {
        Self {
            ttl: Duration::from_secs(10),
            max_entries: 10_000,
            clock: None,
        }
    }
}

impl DedupOptions {
    pub fn with_clock<F>(mut self, clock: F) -> Self
    where
        F: Fn() -> Duration + Send + Sync + 'static,
    {
        self.clock = Some(Arc::new(clock));
        self
    }
}

struct DedupState {
    next_seq: u64,
    entries: HashMap<String, (u64, Duration)>,
    order: VecDeque<(u64, String, Duration)>,
}

impl DedupState {
    fn evict_expired(&mut self, now: Duration) {
        while let Some((seq, fp, expires_at)) = self.order.front() {
            let is_live = self.entries.get(fp).is_some_and(|&(s, _)| s == *seq);
            if !is_live {
                self.order.pop_front();
                continue;
            }
            if *expires_at > now {
                break;
            }
            let (_, fp, _) = self.order.pop_front().expect("checked front");
            self.entries.remove(&fp);
        }
    }
}

// [spec:frosh:req:plausible.dedup]
pub struct InMemoryDedupCache {
    ttl: Duration,
    max_entries: usize,
    clock: Arc<dyn Fn() -> Duration + Send + Sync>,
    state: Mutex<DedupState>,
}

impl Default for InMemoryDedupCache {
    fn default() -> Self {
        Self::new(DedupOptions::default())
    }
}

impl InMemoryDedupCache {
    pub fn new(opts: DedupOptions) -> Self {
        let origin = Instant::now();
        let clock = opts
            .clock
            .unwrap_or_else(|| Arc::new(move || origin.elapsed()));
        Self {
            ttl: opts.ttl,
            max_entries: opts.max_entries,
            clock,
            state: Mutex::new(DedupState {
                next_seq: 0,
                entries: HashMap::new(),
                order: VecDeque::new(),
            }),
        }
    }
}

impl DedupCache for InMemoryDedupCache {
    fn register(&self, fp: &str) {
        let now = (self.clock)();
        let mut state = self.state.lock();
        state.evict_expired(now);
        if self.max_entries == 0 {
            return;
        }
        state.next_seq = state.next_seq.wrapping_add(1);
        let seq = state.next_seq;
        let expires_at = now.saturating_add(self.ttl);
        state.entries.insert(fp.to_owned(), (seq, expires_at));
        state.order.push_back((seq, fp.to_owned(), expires_at));
        while state.entries.len() > self.max_entries {
            let Some((old_seq, old_fp, _)) = state.order.pop_front() else {
                break;
            };
            if state
                .entries
                .get(&old_fp)
                .is_some_and(|&(s, _)| s == old_seq)
            {
                state.entries.remove(&old_fp);
            }
        }
    }

    fn claim(&self, fp: &str) -> bool {
        let now = (self.clock)();
        let mut state = self.state.lock();
        state.evict_expired(now);
        match state.entries.remove(fp) {
            Some((_, expires_at)) => expires_at > now,
            None => false,
        }
    }

    fn size(&self) -> usize {
        let now = (self.clock)();
        let mut state = self.state.lock();
        state.evict_expired(now);
        state.entries.len()
    }
}

fn process_seed() -> u32 {
    static SEED: OnceLock<u32> = OnceLock::new();
    *SEED.get_or_init(|| {
        let mut bytes = [0u8; 4];
        if getrandom::fill(&mut bytes).is_ok() {
            u32::from_le_bytes(bytes)
        } else {
            PRIME1
        }
    })
}

// [spec:frosh:req:plausible.dedup]
pub fn xxhash32(buf: &[u8], seed: u32) -> u32 {
    let len = buf.len();
    let mut i = 0usize;
    let mut h: u32;

    if len >= 16 {
        let mut v1 = seed.wrapping_add(PRIME1).wrapping_add(PRIME2);
        let mut v2 = seed.wrapping_add(PRIME2);
        let mut v3 = seed;
        let mut v4 = seed.wrapping_sub(PRIME1);
        let limit = len - 16;
        while i <= limit {
            let k1 = u32::from_le_bytes(buf[i..i + 4].try_into().expect("4 bytes"));
            v1 = v1
                .wrapping_add(k1.wrapping_mul(PRIME2))
                .rotate_left(13)
                .wrapping_mul(PRIME1);
            let k2 = u32::from_le_bytes(buf[i + 4..i + 8].try_into().expect("4 bytes"));
            v2 = v2
                .wrapping_add(k2.wrapping_mul(PRIME2))
                .rotate_left(13)
                .wrapping_mul(PRIME1);
            let k3 = u32::from_le_bytes(buf[i + 8..i + 12].try_into().expect("4 bytes"));
            v3 = v3
                .wrapping_add(k3.wrapping_mul(PRIME2))
                .rotate_left(13)
                .wrapping_mul(PRIME1);
            let k4 = u32::from_le_bytes(buf[i + 12..i + 16].try_into().expect("4 bytes"));
            v4 = v4
                .wrapping_add(k4.wrapping_mul(PRIME2))
                .rotate_left(13)
                .wrapping_mul(PRIME1);
            i += 16;
        }
        h = v1
            .rotate_left(1)
            .wrapping_add(v2.rotate_left(7))
            .wrapping_add(v3.rotate_left(12))
            .wrapping_add(v4.rotate_left(18));
    } else {
        h = seed.wrapping_add(PRIME5);
    }

    h = h.wrapping_add(len as u32);
    while i + 4 <= len {
        let k = u32::from_le_bytes(buf[i..i + 4].try_into().expect("4 bytes"));
        h = h
            .wrapping_add(k.wrapping_mul(PRIME3))
            .rotate_left(17)
            .wrapping_mul(PRIME4);
        i += 4;
    }
    while i < len {
        h = h
            .wrapping_add(u32::from(buf[i]).wrapping_mul(PRIME5))
            .rotate_left(11)
            .wrapping_mul(PRIME1);
        i += 1;
    }
    h ^= h >> 15;
    h = h.wrapping_mul(PRIME2);
    h ^= h >> 13;
    h = h.wrapping_mul(PRIME3);
    h ^= h >> 16;
    h
}

// [spec:frosh:req:plausible.dedup]
pub fn xxhash32_hex(input: &str) -> String {
    format!("{:08x}", xxhash32(input.as_bytes(), process_seed()))
}

/// Salted 64-bit key to avoid 32-bit birthday collisions at 10k live entries.
// [spec:frosh:req:plausible.dedup]
pub fn xxhash32x2_hex(input: &str) -> String {
    let bytes = input.as_bytes();
    let seed = process_seed();
    let a = xxhash32(bytes, seed);
    let b = xxhash32(bytes, seed ^ PRIME1);
    format!("{a:08x}{b:08x}")
}

#[derive(Clone, Copy, Debug)]
pub struct FingerprintInputs<'a> {
    pub user_agent: &'a str,
    pub client_ip: &'a str,
    pub accept_language: Option<&'a str>,
    pub pathname: &'a str,
    pub event_name: &'a str,
}

// [spec:frosh:req:plausible.dedup]
pub fn fingerprint(inp: &FingerprintInputs<'_>) -> String {
    let canonical = canonicalize_path(inp.pathname);
    let lang = inp.accept_language.unwrap_or("");
    let combined = format!(
        "{}|{}|{}|{}|{}",
        inp.user_agent, inp.client_ip, lang, canonical, inp.event_name
    );
    xxhash32x2_hex(&combined)
}

// [spec:frosh:req:plausible.dedup]
pub fn canonicalize_path(input: &str) -> String {
    let mut pathname = match Url::parse(input) {
        Ok(url) => url.path().to_owned(),
        Err(_) => {
            let without_query = input.split('?').next().unwrap_or(input);
            without_query
                .split('#')
                .next()
                .unwrap_or(without_query)
                .to_owned()
        }
    };
    if pathname.len() > 1 && pathname.ends_with('/') {
        pathname.pop();
    }
    if pathname.is_empty() {
        "/".to_owned()
    } else {
        pathname
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use super::{
        DedupCache, DedupOptions, FingerprintInputs, InMemoryDedupCache, canonicalize_path,
        fingerprint, xxhash32, xxhash32_hex,
    };

    // [spec:frosh:req:plausible.dedup/test]
    #[test]
    fn dedup_register_claim_expiry_and_eviction() -> Result<(), String> {
        struct Report {
            missing: bool,
            first_claim: bool,
            second_claim: bool,
            expired_claim: bool,
            capped_size: usize,
            refreshed_a: bool,
            evicted_b: bool,
            newest_d: bool,
        }

        fn produce() -> Report {
            let now_ms = Arc::new(AtomicU64::new(0));
            let clock = Arc::clone(&now_ms);
            let cache = InMemoryDedupCache::new(
                DedupOptions {
                    ttl: Duration::from_millis(100),
                    max_entries: 3,
                    ..DedupOptions::default()
                }
                .with_clock(move || Duration::from_millis(clock.load(Ordering::SeqCst))),
            );
            let missing = cache.claim("missing");
            cache.register("abc");
            now_ms.store(99, Ordering::SeqCst);
            let first_claim = cache.claim("abc");
            let second_claim = cache.claim("abc");

            cache.register("expired");
            now_ms.store(250, Ordering::SeqCst);
            let expired_claim = cache.claim("expired");

            cache.register("a");
            cache.register("b");
            cache.register("a");
            cache.register("c");
            cache.register("d");
            Report {
                missing,
                first_claim,
                second_claim,
                expired_claim,
                capped_size: cache.size(),
                refreshed_a: cache.claim("a"),
                evicted_b: cache.claim("b"),
                newest_d: cache.claim("d"),
            }
        }

        fn assert_report(
            Report {
                missing,
                first_claim,
                second_claim,
                expired_claim,
                capped_size,
                refreshed_a,
                evicted_b,
                newest_d,
            }: Report,
        ) -> Result<(), String> {
            if missing || !first_claim || second_claim || expired_claim {
                return Err(format!(
                    "claim semantics failed: missing={missing} first={first_claim} second={second_claim} expired={expired_claim}"
                ));
            }
            if capped_size != 3 || !refreshed_a || evicted_b || !newest_d {
                return Err(format!(
                    "eviction failed: size={capped_size} a={refreshed_a} b={evicted_b} d={newest_d}"
                ));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:plausible.dedup/test]
    #[test]
    fn xxhash32_vectors_and_fingerprinting() -> Result<(), String> {
        struct Report {
            empty_hash: u32,
            a_hash: u32,
            hex_hello: String,
            hex_world: String,
            fp_variants: [String; 4],
            fp_other: String,
            canonical_cases: [String; 3],
        }

        fn produce() -> Report {
            let fp = |pathname| {
                fingerprint(&FingerprintInputs {
                    user_agent: "M/1",
                    client_ip: "1.1.1.1",
                    accept_language: Some("en-US"),
                    pathname,
                    event_name: "pageview",
                })
            };
            Report {
                empty_hash: xxhash32(b"", 0),
                a_hash: xxhash32(b"a", 0),
                hex_hello: xxhash32_hex("hello"),
                hex_world: xxhash32_hex("world"),
                fp_variants: [
                    fp("/blog"),
                    fp("/blog/"),
                    fp("/blog?utm_source=x"),
                    fp("https://example.com/blog#top"),
                ],
                fp_other: fp("/other"),
                canonical_cases: [
                    canonicalize_path("/"),
                    canonicalize_path(""),
                    canonicalize_path("https://e.com/blog?x=1#t"),
                ],
            }
        }

        fn assert_report(
            Report {
                empty_hash,
                a_hash,
                hex_hello,
                hex_world,
                fp_variants,
                fp_other,
                canonical_cases,
            }: Report,
        ) -> Result<(), String> {
            if empty_hash != 0x02CC_5D05 || a_hash != 0x550D_7456 {
                return Err(format!("xxhash32 mismatch: {empty_hash:#x} {a_hash:#x}"));
            }
            if hex_hello.len() != 8 || hex_hello == hex_world {
                return Err(format!("xxhash32_hex mismatch: {hex_hello} vs {hex_world}"));
            }
            let [a, b, c, d] = fp_variants;
            if a.len() != 16 || !a.chars().all(|ch| ch.is_ascii_hexdigit()) {
                return Err(format!("invalid fingerprint format: {a}"));
            }
            if a != b || a != c || a != d || a == fp_other {
                return Err(format!(
                    "fingerprint mismatch: {a} {b} {c} {d} other={fp_other}"
                ));
            }
            if canonical_cases != ["/", "/", "/blog"] {
                return Err(format!("canonical path mismatch: {canonical_cases:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
