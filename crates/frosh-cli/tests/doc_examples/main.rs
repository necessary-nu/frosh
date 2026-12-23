//! Compiles the examples in README.md and docs/ as a reader would use them.
//!
//! Every Rust block is a file of an app made by `frosh init`, whose name is in
//! the block's first line (`// src/routes/about.rs`), or it says in its fence
//! that it is a part of one: ```` ```rust,fragment ```` for statements in a
//! function that has `ctx`, ```` ```rust,rsx ```` for markup inside `rsx!`.
//! There is no mark that leaves a block out.

mod app;
mod markdown;
mod other_languages;

#[test]
fn every_example_compiles() -> Result<(), String> {
    struct Report {
        problems: Vec<String>,
    }

    fn produce() -> Result<Report, String> {
        let pages = markdown::pages()?;
        let mut problems = other_languages::problems(&pages);
        problems.extend(app::Examples::write(&pages, "doc-examples")?.check()?);
        Ok(Report { problems })
    }

    fn assert_report(Report { problems }: Report) -> Result<(), String> {
        if !problems.is_empty() {
            return Err(format!(
                "{} problems in the documentation:\n\n{}",
                problems.len(),
                problems.join("\n")
            ));
        }
        Ok(())
    }

    assert_report(produce()?)
}

/// Mistakes that a page could have, each on a line of its own.
const WRONG: &str = r#"
```rust
// src/routes/typo.rs
use frosh::prelude::*;
use crate::state::AppState;
pub async fn page(ctx: Context<AppState>) -> Element {
    ctx.no_such_method();
    rsx! {}
}
```

```rust
let app = App::<()>::new();
```

```rust,ignore
let app = App::<()>::new();
```

```rust
// src/routes/helper.rs
use crate::helpers::greet;
pub async fn get() -> String { greet() }
```

```rust
// src/helpers.rs
pub fn greet() -> String { String::new() }
```

```rust,fragment
let request = reqwest::Client::new();
```

```rust
// src/islands/server_only.rs
use frosh::prelude::*;
#[island]
pub fn Wrong() -> Element {
    let _ = JsRuntime::Deno;
    rsx! {}
}
```

```toml
[dependencies]
serde = {
```

```bash
frosh build --relase
```

```ts
// js_islands/Broken.ts
export function mount(el {
```
"#;

#[test]
fn mistakes_are_reported_with_their_line() -> Result<(), String> {
    struct Report {
        problems: Vec<String>,
    }

    fn produce() -> Result<Report, String> {
        // With the dependencies of the other pages, Cargo compiles none again,
        // and one of them has the crate that this page fails to mention.
        let mut pages = markdown::pages()?;
        for page in &mut pages {
            page.blocks.retain(|block| block.language == "toml");
        }
        pages.push(markdown::parse("wrong.md".to_owned(), WRONG)?);
        let mut problems = other_languages::problems(&pages);
        problems.extend(app::Examples::write(&pages, "doc-examples-wrong")?.check()?);
        Ok(Report { problems })
    }

    fn assert_report(Report { problems }: Report) -> Result<(), String> {
        for (place, reason) in [
            ("wrong.md:7:9", "no_such_method"),
            ("wrong.md:12:", "starts with the name of its file"),
            ("wrong.md:16:", "starts with the name of its file"),
            ("wrong.md:26:", "how to declare this module"),
            ("wrong.md:31:", "has `reqwest` in Cargo.toml"),
            ("wrong.md:40:13", "JsRuntime"),
            ("wrong.md:45:", "invalid TOML"),
            ("wrong.md:50:", "--relase"),
            ("wrong.md:54:", "mount(el {"),
        ] {
            let reported = problems
                .iter()
                .any(|problem| problem.contains(place) && problem.contains(reason));
            if !reported {
                return Err(format!(
                    "{place} ({reason}) is not among the problems:\n{}",
                    problems.join("\n")
                ));
            }
        }
        Ok(())
    }

    assert_report(produce()?)
}

#[test]
fn every_internal_link_leads_somewhere() -> Result<(), String> {
    struct Report {
        broken: Vec<String>,
    }

    fn produce() -> Result<Report, String> {
        let pages = markdown::pages()?;
        Ok(Report {
            broken: markdown::broken_links(&pages),
        })
    }

    fn assert_report(Report { broken }: Report) -> Result<(), String> {
        if !broken.is_empty() {
            return Err(format!("broken links:\n{}", broken.join("\n")));
        }
        Ok(())
    }

    assert_report(produce()?)
}
