use url::Url;

use crate::clock::TestClock;

/// A stored HTTP cookie managed by [`CookieJar`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cookie {
    pub name: String,
    pub value: String,
    pub path: String,
    pub domain: Option<String>,
    pub expires_unix: Option<i64>,
    pub secure: bool,
    pub http_only: bool,
}

/// RFC 6265 cookie jar whose expirations follow [`TestClock`].
#[derive(Clone, Debug, Default)]
pub struct CookieJar {
    cookies: Vec<Cookie>,
}

impl CookieJar {
    pub fn new() -> Self {
        Self {
            cookies: Vec::new(),
        }
    }

    pub fn set_simple(&mut self, name: impl Into<String>, value: impl Into<String>) {
        let name = name.into();
        let value = value.into();
        self.cookies.retain(|c| !(c.name == name && c.path == "/"));
        self.cookies.push(Cookie {
            name,
            value,
            path: "/".to_owned(),
            domain: None,
            expires_unix: None,
            secure: false,
            http_only: false,
        });
    }

    /// Parses a `Set-Cookie` header value and updates the jar against `clock`.
    pub fn apply_set_cookie(&mut self, header: &str, request_url: &Url, clock: &TestClock) {
        let mut parts = header.split(';');
        let Some(name_val) = parts.next() else {
            return;
        };
        let Some((raw_name, raw_val)) = name_val.split_once('=') else {
            return;
        };
        let name = raw_name.trim().to_owned();
        if name.is_empty() {
            return;
        }
        let value = raw_val.trim().to_owned();

        let mut path = default_cookie_path(request_url.path());
        let mut domain = None;
        let mut max_age: Option<i64> = None;
        let mut expires: Option<i64> = None;
        let mut secure = false;
        let mut http_only = false;

        for attr in parts {
            let trimmed = attr.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some((k, v)) = trimmed.split_once('=') {
                let k = k.trim();
                let v = v.trim();
                if k.eq_ignore_ascii_case("path") && v.starts_with('/') {
                    path = v.to_owned();
                } else if k.eq_ignore_ascii_case("domain") && !v.is_empty() {
                    domain = Some(v.trim_start_matches('.').to_ascii_lowercase());
                } else if k.eq_ignore_ascii_case("max-age")
                    && let Ok(secs) = v.parse::<i64>()
                {
                    max_age = Some(secs);
                } else if k.eq_ignore_ascii_case("expires") {
                    expires = parse_http_date_unix(v);
                }
            } else if trimmed.eq_ignore_ascii_case("secure") {
                secure = true;
            } else if trimmed.eq_ignore_ascii_case("httponly") {
                http_only = true;
            }
        }

        let now = clock.unix_secs();
        let expires_unix = if let Some(secs) = max_age {
            if secs <= 0 {
                self.cookies
                    .retain(|c| !(c.name == name && c.path == path && c.domain == domain));
                return;
            }
            Some(now.saturating_add(secs))
        } else {
            if let Some(exp) = expires
                && exp <= now
            {
                self.cookies
                    .retain(|c| !(c.name == name && c.path == path && c.domain == domain));
                return;
            }
            expires
        };

        self.cookies
            .retain(|c| !(c.name == name && c.path == path && c.domain == domain));
        self.cookies.push(Cookie {
            name,
            value,
            path,
            domain,
            expires_unix,
            secure,
            http_only,
        });
    }

    pub fn purge_expired(&mut self, clock: &TestClock) {
        let now = clock.unix_secs();
        self.cookies
            .retain(|c| c.expires_unix.is_none_or(|exp| exp > now));
    }

    /// Formats the `Cookie` request header for `url`, purging expired entries.
    pub fn header_for(&mut self, url: &Url, clock: &TestClock) -> Option<String> {
        self.purge_expired(clock);
        let is_https = url.scheme() == "https";
        let req_path = url.path();
        let req_host = url.host_str().unwrap_or("localhost").to_ascii_lowercase();

        let pairs: Vec<String> = self
            .cookies
            .iter()
            .filter(|c| {
                if c.secure && !is_https {
                    return false;
                }
                if let Some(ref dom) = c.domain
                    && !(req_host == *dom || req_host.ends_with(&format!(".{dom}")))
                {
                    return false;
                }
                path_matches(req_path, &c.path)
            })
            .map(|c| format!("{}={}", c.name, c.value))
            .collect();

        (!pairs.is_empty()).then(|| pairs.join("; "))
    }

    pub fn get(&self, name: &str, clock: &TestClock) -> Option<&str> {
        let now = clock.unix_secs();
        self.cookies
            .iter()
            .find(|c| c.name == name && c.expires_unix.is_none_or(|exp| exp > now))
            .map(|c| c.value.as_str())
    }

    pub fn all(&self, clock: &TestClock) -> Vec<Cookie> {
        let now = clock.unix_secs();
        self.cookies
            .iter()
            .filter(|c| c.expires_unix.is_none_or(|exp| exp > now))
            .cloned()
            .collect()
    }
}

fn default_cookie_path(req_path: &str) -> String {
    if !req_path.starts_with('/') {
        return "/".to_owned();
    }
    match req_path.rfind('/') {
        Some(0) | None => "/".to_owned(),
        Some(idx) => req_path[..idx].to_owned(),
    }
}

fn path_matches(req_path: &str, cookie_path: &str) -> bool {
    if req_path == cookie_path {
        return true;
    }
    if req_path.starts_with(cookie_path) {
        return cookie_path.ends_with('/')
            || req_path.as_bytes().get(cookie_path.len()) == Some(&b'/');
    }
    false
}

/// Parses RFC 7231 IMF-fixdate (`Thu, 01 Jan 1970 00:00:00 GMT`) into Unix seconds.
fn parse_http_date_unix(raw: &str) -> Option<i64> {
    let tokens: Vec<&str> = raw.split_whitespace().collect();
    if tokens.len() < 5 {
        return None;
    }
    let day: i64 = tokens[1].parse().ok()?;
    let month: i64 = match tokens[2].to_ascii_lowercase().as_str() {
        "jan" => 1,
        "feb" => 2,
        "mar" => 3,
        "apr" => 4,
        "may" => 5,
        "jun" => 6,
        "jul" => 7,
        "aug" => 8,
        "sep" => 9,
        "oct" => 10,
        "nov" => 11,
        "dec" => 12,
        _ => return None,
    };
    let year: i64 = tokens[3].parse().ok()?;
    let mut hms = tokens[4].split(':');
    let hour: i64 = hms.next()?.parse().ok()?;
    let min: i64 = hms.next()?.parse().ok()?;
    let sec: i64 = hms.next()?.parse().ok()?;
    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + hour * 3_600 + min * 60 + sec)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}
