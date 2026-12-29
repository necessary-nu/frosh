use std::fmt::Write;

use regex::Regex;
use url::Url;

use crate::context::encode_uri;

/// What `/robots.txt` asks of crawlers, for [`App::robots`](crate::App::robots).
/// Well-behaved crawlers follow it. It keeps nobody out.
///
/// The rules added here are for every crawler that [`agents`](Self::agents) does
/// not name.
#[derive(Clone, Debug)]
pub struct Robots {
    everyone: RobotsRules,
    named: Vec<(Vec<String>, RobotsRules)>,
    sitemaps: Vec<String>,
}

/// What a group of crawlers may fetch. Of the rules that match a path the longest
/// one counts, whatever their order.
#[derive(Clone, Debug, Default)]
pub struct RobotsRules {
    rules: Vec<Rule>,
}

#[derive(Clone, Debug)]
enum Rule {
    Allow(String),
    Disallow(String),
}

/// Whether `c` would end a value in the file or start a comment.
fn ends_value(c: char) -> bool {
    c.is_whitespace() || c.is_control() || c == '#'
}

#[track_caller]
fn checked_path(path: impl Into<String>) -> String {
    let path = path.into();
    assert!(
        path.starts_with('/') && !path.contains(ends_value),
        "robots: {path:?} is not a path: it has to start with `/`, and spaces, `#` and control \
         characters have to be percent-encoded"
    );
    path
}

impl RobotsRules {
    /// `*` stands for any text, and `$` at the end for the end of the path.
    ///
    /// # Panics
    ///
    /// If `path` does not start with `/` or holds a space, a `#` or a control
    /// character.
    #[track_caller]
    pub fn allow(mut self, path: impl Into<String>) -> Self {
        self.rules.push(Rule::Allow(checked_path(path)));
        self
    }

    /// Covers every path that starts with `path`, which is written as in
    /// [`allow`](Self::allow).
    ///
    /// # Panics
    ///
    /// As [`allow`](Self::allow) does.
    #[track_caller]
    pub fn disallow(mut self, path: impl Into<String>) -> Self {
        self.rules.push(Rule::Disallow(checked_path(path)));
        self
    }

    fn write_to(&self, text: &mut String) {
        if self.rules.is_empty() {
            text.push_str("Allow: /\n");
        }
        for rule in &self.rules {
            let _ = match rule {
                Rule::Allow(path) => writeln!(text, "Allow: {path}"),
                Rule::Disallow(path) => writeln!(text, "Disallow: {path}"),
            };
        }
    }
}

// [spec:frosh:req:app.robots]
impl Robots {
    pub fn allow_all() -> Self {
        Self {
            everyone: RobotsRules::default(),
            named: Vec::new(),
            sitemaps: Vec::new(),
        }
    }

    pub fn disallow_all() -> Self {
        Self::allow_all().disallow("/")
    }

    /// See [`RobotsRules::allow`], which panics for the same paths.
    #[track_caller]
    pub fn allow(mut self, path: impl Into<String>) -> Self {
        self.everyone = self.everyone.allow(path);
        self
    }

    /// See [`RobotsRules::disallow`], which panics for the same paths.
    #[track_caller]
    pub fn disallow(mut self, path: impl Into<String>) -> Self {
        self.everyone = self.everyone.disallow(path);
        self
    }

    /// Gives the crawlers with these names rules of their own. They follow only
    /// those, so a rule for every crawler has to be repeated if it is to hold for
    /// them too.
    ///
    /// ```
    /// use frosh_server::Robots;
    ///
    /// let robots = Robots::allow_all()
    ///     .disallow("/admin")
    ///     .agents(["GPTBot", "CCBot"], |bots| bots.disallow("/"));
    /// ```
    ///
    /// # Panics
    ///
    /// If there are no names, or one of them is empty, `*`, or holds a space, a `:`,
    /// a `#` or a control character.
    #[track_caller]
    pub fn agents<I, N>(mut self, names: I, rules: impl FnOnce(RobotsRules) -> RobotsRules) -> Self
    where
        I: IntoIterator<Item = N>,
        N: Into<String>,
    {
        let names: Vec<String> = names.into_iter().map(Into::into).collect();
        assert!(!names.is_empty(), "robots: `agents` names no crawler");
        for name in &names {
            assert!(
                name != "*",
                "robots: `*` is every crawler, whose rules are set outside of `agents`"
            );
            assert!(
                !name.is_empty() && !name.contains(|c| c == ':' || ends_value(c)),
                "robots: {name:?} is not the name of a crawler"
            );
        }
        self.named.push((names, rules(RobotsRules::default())));
        self
    }

    /// Names a sitemap by its full URL.
    ///
    /// # Panics
    ///
    /// If `url` is not an absolute `http` or `https` URL.
    #[track_caller]
    pub fn sitemap(mut self, url: &str) -> Self {
        let parsed = Url::parse(url).ok();
        let Some(parsed) = parsed.filter(|url| matches!(url.scheme(), "http" | "https")) else {
            panic!(
                "robots: a sitemap needs a full URL, such as `https://example.com/sitemap.xml`, and not {url:?}"
            );
        };
        self.sitemaps.push(parsed.into());
        self
    }

    pub(crate) fn admission(&self) -> Admission {
        Admission(self.everyone.rules.iter().map(RuleMatcher::new).collect())
    }

    /// The file, with the sitemap that the app makes itself.
    pub(crate) fn text(&self, own_sitemap: Option<String>) -> String {
        let mut text = "User-agent: *\n".to_owned();
        self.everyone.write_to(&mut text);
        for (names, rules) in &self.named {
            text.push('\n');
            for name in names {
                let _ = writeln!(text, "User-agent: {name}");
            }
            rules.write_to(&mut text);
        }
        let own_sitemap = own_sitemap.filter(|own| !self.sitemaps.contains(own));
        let mut sitemaps = own_sitemap.iter().chain(&self.sitemaps).peekable();
        if sitemaps.peek().is_some() {
            text.push('\n');
        }
        for sitemap in sitemaps {
            let _ = writeln!(text, "Sitemap: {sitemap}");
        }
        text
    }
}

struct RuleMatcher {
    pattern: Regex,
    length: usize,
    allows: bool,
}

impl RuleMatcher {
    fn new(rule: &Rule) -> Self {
        let (path, allows) = match rule {
            Rule::Allow(path) => (path, true),
            Rule::Disallow(path) => (path, false),
        };
        let path = encode_uri(path);
        let (start, end) = match path.strip_suffix('$') {
            Some(start) => (start, "$"),
            None => (path.as_ref(), ""),
        };
        let text: Vec<String> = start.split('*').map(regex::escape).collect();
        let pattern = Regex::new(&format!("^{}{end}", text.join(".*")));
        Self {
            pattern: pattern.expect("escaped text is a regular expression"),
            length: path.len(),
            allows,
        }
    }
}

/// What the rules for every crawler let them fetch.
#[derive(Default)]
pub(crate) struct Admission(Vec<RuleMatcher>);

impl Admission {
    pub(crate) fn admits(&self, path: &str) -> bool {
        let matching = self.0.iter().filter(|rule| rule.pattern.is_match(path));
        // Of two rules of the same length, RFC 9309 prefers the one that allows.
        let decisive = matching.max_by_key(|rule| (rule.length, rule.allows));
        decisive.is_none_or(|rule| rule.allows)
    }
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use poem::http::{Method, header};

    use crate::{App, Robots};

    fn refusal<T>(build: impl FnOnce() -> T) -> Option<String> {
        let panic = catch_unwind(AssertUnwindSafe(build)).err()?;
        let text = panic.downcast_ref::<&str>().map(|text| (*text).to_owned());
        text.or_else(|| panic.downcast::<String>().ok().map(|text| *text))
    }

    // [spec:frosh:req:app.robots/test]
    #[tokio::test]
    async fn the_file_says_what_was_built() -> Result<(), String> {
        struct Report {
            open: String,
            closed: String,
            detailed: String,
            head: String,
        }

        async fn fetch(robots: Robots, method: Method) -> String {
            let client = App::<()>::new().robots(robots).test_client();
            let response = client.request(method, "/robots.txt").send().await.0;
            let status = response.status().as_u16();
            let content_type = response.header(header::CONTENT_TYPE).unwrap_or_default();
            let start = format!("{status} {content_type}\n");
            start + &response.into_body().into_string().await.unwrap()
        }

        async fn produce() -> Report {
            let detailed = Robots::allow_all()
                .disallow("/admin")
                .allow("/admin/help$")
                .agents(["GPTBot", "CCBot"], |bots| bots.disallow("/"))
                .agents(["Googlebot"], |bots| bots)
                .sitemap("https://example.com/news.xml");
            Report {
                open: fetch(Robots::allow_all(), Method::GET).await,
                closed: fetch(Robots::disallow_all(), Method::GET).await,
                detailed: fetch(detailed.clone(), Method::GET).await,
                head: fetch(detailed, Method::HEAD).await,
            }
        }

        fn assert_report(
            Report {
                open,
                closed,
                detailed,
                head,
            }: Report,
        ) -> Result<(), String> {
            let rules = "User-agent: *\nDisallow: /admin\nAllow: /admin/help$\n\n\
                         User-agent: GPTBot\nUser-agent: CCBot\nDisallow: /\n\n\
                         User-agent: Googlebot\nAllow: /\n\n\
                         Sitemap: https://example.com/news.xml\n";
            for (found, body) in [
                (open, "User-agent: *\nAllow: /\n"),
                (closed, "User-agent: *\nDisallow: /\n"),
                (detailed, rules),
                (head, ""),
            ] {
                let expected = format!("200 text/plain; charset=utf-8\n{body}");
                if found != expected {
                    return Err(format!("expected {expected:?}, got {found:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:app.robots/test]
    #[test]
    fn what_no_crawler_understands_is_refused() -> Result<(), String> {
        struct Report {
            refusals: Vec<(&'static str, Option<String>)>,
        }

        fn produce() -> Report {
            let robots = Robots::allow_all;
            let agent = |name: &'static str| refusal(|| robots().agents([name], |bots| bots));
            let no_names: [&str; 0] = [];
            Report {
                refusals: vec![
                    ("a relative path", refusal(|| robots().disallow("admin"))),
                    (
                        "a second line",
                        refusal(|| robots().allow("/a\nDisallow: /")),
                    ),
                    ("a comment", refusal(|| robots().disallow("/a#b"))),
                    ("a space", refusal(|| robots().disallow("/a b"))),
                    ("an empty name", agent("")),
                    ("everyone's name", agent("*")),
                    ("a name on two lines", agent("GPTBot\nAllow: /")),
                    ("a name with a colon", agent("GPT:Bot")),
                    (
                        "no names",
                        refusal(|| robots().agents(no_names, |bots| bots)),
                    ),
                    (
                        "a sitemap's path",
                        refusal(|| robots().sitemap("/sitemap.xml")),
                    ),
                    (
                        "ftp",
                        refusal(|| robots().sitemap("ftp://example.com/s.xml")),
                    ),
                ],
            }
        }

        fn assert_report(Report { refusals }: Report) -> Result<(), String> {
            for (case, refusal) in refusals {
                if !refusal.is_some_and(|message| message.starts_with("robots: ")) {
                    return Err(format!("{case} was accepted, or refused without a reason"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:app.robots/test]
    #[test]
    fn an_app_no_crawler_asks_is_refused() -> Result<(), String> {
        struct Report {
            at_the_root: Option<String>,
            refusals: Vec<(&'static str, Option<String>)>,
        }

        fn produce() -> Report {
            let app = || App::<()>::new().robots(Robots::allow_all());
            let start = |app: App<()>| refusal(|| app.into_endpoint());
            let taken = app().get("/robots.txt", |_ctx| async { "mine" });
            Report {
                at_the_root: start(app().base_path("/")),
                refusals: vec![
                    ("a base path", start(app().base_path("/app"))),
                    ("a mount", start(App::new().mount_app("/shop", app()))),
                    ("a second route", start(taken)),
                ],
            }
        }

        fn assert_report(
            Report {
                at_the_root,
                refusals,
            }: Report,
        ) -> Result<(), String> {
            if let Some(message) = at_the_root {
                return Err(format!("an app at the root was refused: {message}"));
            }
            for (case, refusal) in refusals {
                if !refusal.is_some_and(|message| message.contains("/robots.txt")) {
                    return Err(format!("{case} was accepted, or refused without a reason"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }
}
