#![cfg(server)]

use std::path::PathBuf;

use frosh::test::TestAppContext;
use kitchen_sink::app::build_kitchen_sink_app;
use kitchen_sink::build_test_island_registry;

fn static_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("static")
}

fn mount_kitchen_sink(cx: &TestAppContext) -> Result<frosh::test::TestApp, String> {
    let app = build_kitchen_sink_app(&static_dir(), None, None);
    cx.mount_app_with_islands(app, build_test_island_registry())
}

fn assert_eq_str(actual: &str, expected: &str, label: &str) -> Result<(), String> {
    if actual != expected {
        return Err(format!("{label}: expected {expected:?}, got {actual:?}"));
    }
    Ok(())
}

fn assert_contains(haystack: &str, needle: &str, label: &str) -> Result<(), String> {
    if !haystack.contains(needle) {
        return Err(format!("{label}: expected {needle:?} in {haystack:?}"));
    }
    Ok(())
}

fn body_text(page: &frosh::test::TestPage) -> Result<String, String> {
    Ok(page
        .query("body")?
        .map(|b| b.text())
        .unwrap_or_else(|| page.html()))
}

#[frosh::test(seed = 0)]
fn nav_errors_redirects_forms_and_history(cx: &TestAppContext) -> Result<(), String> {
    let app = mount_kitchen_sink(cx)?;

    // 1. Error page with matching region swaps in place; non-swappable pages fall back to full load.
    let mut page = app.open("/nav")?;
    page.click("#to-error")?;
    assert_eq_str(&page.path(), "/nav/error", "error swap path")?;
    assert_contains(&body_text(&page)?, "error", "error swap body")?;
    if !page.last_request().is_some_and(|r| r.is_partial) {
        return Err("error page with matching region should swap via Frosh-Partial".to_owned());
    }

    for (link, expected_path, expected_text) in [
        ("#to-gone", "/nav/gone", "kitchen-sink-404:/nav/gone"),
        ("#to-notes", "/nav/notes.txt", "<h1>notes</h1>"),
        ("#to-bare", "/nav/bare", "bare"),
    ] {
        let mut page = app.open("/nav")?;
        page.click(link)?;
        assert_eq_str(&page.path(), expected_path, link)?;
        assert_contains(&body_text(&page)?, expected_text, link)?;
    }

    // Plain text POST answer does not re-POST.
    let mut page = app.open("/nav")?;
    page.click("#refuse")?;
    assert_eq_str(&page.path(), "/nav/refuse", "refuse path")?;
    assert_contains(&body_text(&page)?, "<refused>", "refuse plain text")?;
    let post_count = page
        .requests()
        .iter()
        .filter(|r| r.method == "POST")
        .count();
    if post_count != 1 {
        return Err(format!("POST should not be resent (count={post_count})"));
    }

    // Unwrapped full HTML receipt document keeps its own head and lang.
    let mut page = app.open("/nav")?;
    page.click("#receipt")?;
    assert_eq_str(&page.path(), "/nav/receipt", "receipt path")?;
    assert_eq_str(
        page.title().as_deref().unwrap_or(""),
        "Receipt",
        "receipt title",
    )?;

    // 308 redirects preserve POST body and f-partial leaves URL alone.
    let mut page = app.open("/nav")?;
    page.click("#refuse-moved")?;
    assert_eq_str(&page.path(), "/nav/refuse", "308 refuse path")?;
    assert_contains(&body_text(&page)?, "<refused>", "308 refuse body")?;

    let mut page = app.open("/nav")?;
    page.click("#greet-moved")?;
    assert_eq_str(&page.path(), "/nav/welcome", "308 f-partial landing URL")?;
    assert_contains(
        &body_text(&page)?,
        r#"greet {"who": "Bo"}"#,
        "308 greet body",
    )?;

    // Forms: urlencoded POST, GET form with f-partial, f-partial on button.
    let mut page = app.open("/nav")?;
    page.click("#greet")?;
    assert_eq_str(&page.path(), "/nav/greet", "greet path")?;
    assert_contains(
        &body_text(&page)?,
        r#"greet {"how": "warmly", "who": "Ada & co"}"#,
        "urlencoded POST body",
    )?;

    let mut page = app.open("/nav")?;
    page.click("#search")?;
    assert_eq_str(
        &page.path(),
        "/nav/search?q=rust+islands",
        "GET form f-partial URL",
    )?;
    assert_contains(
        &body_text(&page)?,
        "results view=list&q=rust+islands",
        "GET form f-partial body",
    )?;

    let mut page = app.open("/nav")?;
    page.click("#load-fast")?;
    assert_eq_str(&page.path(), "/nav", "f-partial button leaves URL alone")?;
    assert_contains(&body_text(&page)?, "fast", "f-partial button swaps content")?;

    // Redirect after POST + reload.
    let mut page = app.open("/nav")?;
    page.click("#save")?;
    assert_eq_str(&page.path(), "/nav/fast", "POST redirect path")?;
    page.reload()?;
    assert_eq_str(&page.path(), "/nav/fast", "reload after POST redirect")?;
    assert_contains(&body_text(&page)?, "fast", "reload body")?;

    // Append region resets on history.back().
    let mut page = app.open("/nav")?;
    page.click("#to-page-2")?;
    assert_eq_str(&page.path(), "/nav/feed?page=2", "feed page 2")?;
    page.click("#to-page-3")?;
    assert_eq_str(&page.path(), "/nav/feed?page=3", "feed page 3")?;
    let items = |p: &frosh::test::TestPage| -> Result<Vec<String>, String> {
        Ok(p.query_all("li")?.into_iter().map(|li| li.text()).collect())
    };
    if items(&page)? != ["item 2", "item 3"] {
        return Err(format!("expected appended items, got {:?}", items(&page)?));
    }
    page.back()?;
    if items(&page)? != ["item 2"] {
        return Err(format!(
            "history.back() should reset append region to [item 2], got {:?}",
            items(&page)?
        ));
    }

    // Form-wrapper island + form fields shadowing DOM names + kept props across nav.
    let mut page = app.open("/nav")?;
    page.click("#to-named")?;
    assert_eq_str(&page.path(), "/nav/named", "named form path")?;
    let signup_btn = r#"[data-frosh-key="signup"] button"#;
    page.click(signup_btn)?;
    assert_eq_str(
        &page.find(signup_btn)?.text(),
        "1 of 5 seats",
        "Signup click",
    )?;
    page.click("#to-named-again")?;
    assert_eq_str(&page.path(), "/nav/named/again", "named again path")?;
    assert_eq_str(
        &page.find(signup_btn)?.text(),
        "1 of 6 seats",
        "kept form-wrapper Signup updated props & kept state",
    )?;
    page.click("#to-part")?;
    assert_eq_str(&page.path(), "/nav/part", "part path")?;
    page.click("#send-named")?;
    assert_contains(&body_text(&page)?, "results action=&", "named form submit")?;

    // Named images shadowing document properties.
    let mut page = app.open("/nav")?;
    page.click("#to-images")?;
    page.click("#greet-named")?;
    assert_eq_str(
        &page.find("h1")?.text(),
        r#"greet {"who": "Bo"}"#,
        "swap past named images",
    )?;

    Ok(())
}

#[frosh::test(seed = 0)]
fn browser_streaming_slots_and_late_nav(cx: &TestAppContext) -> Result<(), String> {
    let app = mount_kitchen_sink(cx)?;

    // 1. Streamed page with boundaries in shell slots, shell slots in boundaries,
    //    reused boundaries, and nested boundaries (/stream-slots).
    let mut page = app.open("/stream-slots")?;
    if page.query("#early-fallback")?.is_some() {
        return Err("#early-fallback should be replaced once stream finishes".to_owned());
    }
    let early_btn = r#"[data-frosh-island="SlotShell"] [data-frosh-key="early-counter"] button"#;
    page.click(early_btn)?;
    assert_eq_str(
        &page.find(early_btn)?.text(),
        "Count: 21",
        "early boundary counter in slot",
    )?;

    let shell_slot_btn = r#"[data-frosh-key="shell-slot-counter"] button"#;
    page.click(shell_slot_btn)?;
    assert_eq_str(
        &page.find(shell_slot_btn)?.text(),
        "Count: 91",
        "shell slot counter inside late boundary",
    )?;

    let early_again = "#early-again [data-frosh-hydrated] button";
    assert_eq_str(
        &page.find(early_again)?.text(),
        "Count: 20",
        "reused boundary outside island",
    )?;
    page.click(early_again)?;
    assert_eq_str(
        &page.find(early_again)?.text(),
        "Count: 21",
        "reused boundary increments",
    )?;

    if page.query("#nested-fallback")?.is_some() {
        return Err("#nested-fallback should be replaced".to_owned());
    }
    let nested_btn = r#"[data-frosh-key="nested-counter"] button"#;
    page.click(nested_btn)?;
    assert_eq_str(
        &page.find(nested_btn)?.text(),
        "Count: 61",
        "nested boundary counter",
    )?;

    // 2. Late boundary enables f-client-nav and hydrates next page's partial island (/stream-nav).
    let mut page = app.open("/stream-nav")?;
    page.click("#late-nav")?;
    let inside = r#"[data-frosh-key="inside-partial"] button"#;
    assert_eq_str(
        &page.find(inside)?.text(),
        "Count: 2",
        "late-nav partial island hydrated",
    )?;
    page.click(inside)?;
    assert_eq_str(
        &page.find(inside)?.text(),
        "Count: 3",
        "late-nav partial island increments",
    )?;

    Ok(())
}

#[frosh::test(seed = 0)]
fn browser_spoofing_tabs_redirects_and_csrf(cx: &TestAppContext) -> Result<(), String> {
    let app = mount_kitchen_sink(cx)?;

    // 1. User-injected HTML cannot spoof __FROSH_STATE__, slots, or partial regions (/user-html).
    let mut page = app.open("/user-html")?;
    let own1 = r#"[data-frosh-key="own-1"] button"#;
    page.click(own1)?;
    assert_eq_str(
        &page.find(own1)?.text(),
        "Count: 11",
        "own-1 beside user HTML",
    )?;
    assert_contains(
        &page.find(r#"[data-frosh-island="SlotShell"]"#)?.text(),
        "own slot 1",
        "own slot 1 beside user HTML",
    )?;
    page.click("#user-html-2")?;
    assert_eq_str(
        &page.find("#user-text")?.text(),
        "page 2",
        "swapped past user HTML",
    )?;
    let own2 = r#"[data-frosh-key="own-2"] button"#;
    page.click(own2)?;
    assert_eq_str(&page.find(own2)?.text(), "Count: 21", "own-2 after swap")?;
    assert_contains(
        &page.find(r#"[data-frosh-island="SlotShell"]"#)?.text(),
        "own slot 2",
        "own slot 2 after swap",
    )?;
    if page.query(".forged")?.is_some() {
        return Err("forged user HTML should not appear".to_owned());
    }
    assert_eq_str(
        page.title().as_deref().unwrap_or(""),
        "Frosh Default",
        "user HTML did not hijack title",
    )?;

    // 2. Layout-level <Partial> tabs preserve layout nav, update title & aria-current, deduplicate stylesheet.
    let mut page = app.open("/tabs/one")?;
    assert_eq_str(&page.find("#tab")?.text(), "First tab", "initial tab")?;
    for (tab, text, title) in [
        ("two", "Second tab", "Tabs"),
        ("one", "First tab", "Tab one"),
    ] {
        page.click(&format!("#tab-{tab}"))?;
        assert_eq_str(&page.path(), &format!("/tabs/{tab}"), "tab path")?;
        assert_eq_str(&page.find("#tab")?.text(), text, "tab text")?;
        assert_eq_str(page.title().as_deref().unwrap_or(""), title, "tab title")?;
        let active: Vec<String> = page
            .query_all(r#"nav [aria-current="page"]"#)?
            .into_iter()
            .filter_map(|el| el.attr("id"))
            .collect();
        if active != [format!("tab-{tab}")] {
            return Err(format!("unexpected active tab link: {active:?}"));
        }
    }
    if page.query_all(r#"head link[rel="stylesheet"]"#)?.len() != 1 {
        return Err("layout stylesheet was duplicated in head".to_owned());
    }

    // 3. Non-ASCII redirect target (/to-search -> /søk?q=blåbær).
    let page = app.open("/to-search")?;
    assert_contains(&page.html(), "blåbær", "non-ASCII redirect body")?;

    // 4. CSRF form submits cleanly under both urlencoded and multipart/form-data.
    for enctype in ["application/x-www-form-urlencoded", "multipart/form-data"] {
        let mut page = app.open("/admin/settings")?;
        let form = page.find("form")?.id();
        page.document().set_attr(form, "enctype", enctype);
        page.click(r#"button[type="submit"]"#)?;
        if page.status() != 200 || !page.html().contains("saved ") || !page.html().contains("Frosh")
        {
            return Err(format!(
                "CSRF submit failed for {enctype} (status={}): {}",
                page.status(),
                page.html()
            ));
        }
    }

    // 5. Mounted below a base path (/sub/app).
    let bp_app = build_kitchen_sink_app(&static_dir(), None, None).base_path("/sub/app");
    let bp_test = cx.mount_app_with_islands(bp_app, build_test_island_registry())?;
    let mut bp_page = bp_test.open("/sub/app/")?;
    let hero = r#"[data-frosh-key="hero-counter"] button"#;
    bp_page.click(hero)?;
    assert_eq_str(
        &bp_page.find(hero)?.text(),
        "Count: 4",
        "hero counter under base path",
    )?;

    Ok(())
}
