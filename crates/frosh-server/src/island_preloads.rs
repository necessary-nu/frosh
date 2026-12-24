//! The files with the code of islands that a page needs.

use std::collections::HashSet;

use frosh_core::html_scan::{Token, Tokens};

use crate::boot::{ClientBootConfig, escape_html_attr};

/// The island whose code is at `url_path`, where the client loads it from. What a
/// few islands share is there too, under a name that no island can have.
// [spec:frosh:req:islands.load-on-use]
pub(crate) fn island_part_name<'a>(url_path: &'a str, hash: &str) -> Option<&'a str> {
    let name = url_path
        .strip_prefix("/_frosh/islands/")?
        .strip_suffix(".wasm")?;
    let name = name.strip_suffix(hash)?.strip_suffix('.')?;
    (!name.contains('-')).then_some(name)
}

pub(crate) fn preload_fetch_link(url: &str) -> String {
    let url = escape_html_attr(url);
    format!("<link rel=\"preload\" href=\"{url}\" as=\"fetch\" crossorigin>")
}

impl ClientBootConfig {
    /// For the code of the islands that `html` shows. One in a slot that is still
    /// closed may never be needed.
    // [spec:frosh:req:islands.load-on-use]
    pub(crate) fn render_island_preloads(&self, html: &str) -> String {
        let mut links = String::new();
        if self.islands.is_empty() {
            return links;
        }
        let mut seen = HashSet::new();
        let mut tokens = Tokens::new(html);
        while let Some(token) = tokens.next() {
            let Token::Open(tag) = token else {
                continue;
            };
            if tag.is("template") {
                tokens.close_of(tag);
            } else if let Some(name) = tag.attr("data-frosh-island")
                && let Some(url) = self.islands.get(name.value)
                && seen.insert(url)
            {
                links.push_str(&preload_fetch_link(url));
            }
        }
        links
    }
}

#[cfg(test)]
mod tests {
    use crate::base_path::BasePath;
    use crate::boot::ClientBootConfig;
    use crate::fingerprint::AssetManifest;

    // [spec:frosh:req:islands.load-on-use/test]
    #[test]
    fn pages_preload_the_islands_that_they_show() -> Result<(), String> {
        struct Report {
            links: String,
            without_parts: String,
        }

        fn produce() -> Report {
            let html = "<frosh-island data-frosh-island=\"Tabs\"></frosh-island>\
                        <tbody data-frosh-island=\"Rows\"></tbody>\
                        <frosh-island data-frosh-island=\"Tabs\"></frosh-island>\
                        <frosh-island data-frosh-island=\"InMain\"></frosh-island>\
                        <template data-frosh-slot=\"0\"><template></template>\
                        <frosh-island data-frosh-island=\"Closed\"></frosh-island></template>";
            let mut assets = AssetManifest::default();
            assets.insert("/_frosh/client.js", "js1");
            let links = |assets: &AssetManifest| {
                let config = ClientBootConfig::from_manifest(assets).unwrap();
                let base_path = BasePath::new("/app");
                config.served_below(&base_path).render_island_preloads(html)
            };
            let without_parts = links(&assets);
            for name in ["Closed", "Rows", "Tabs", "Unused"] {
                assets.insert(format!("/_frosh/islands/{name}.h1.wasm"), "h1");
            }
            Report {
                links: links(&assets),
                without_parts,
            }
        }

        fn assert_report(
            Report {
                links,
                without_parts,
            }: Report,
        ) -> Result<(), String> {
            let link = |name| {
                format!(
                    "<link rel=\"preload\" href=\"/app/_frosh/islands/{name}.h1.wasm\" \
                     as=\"fetch\" crossorigin>"
                )
            };
            if links != link("Tabs") + &link("Rows") || !without_parts.is_empty() {
                return Err(format!("the page preloads {links}, or {without_parts}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
