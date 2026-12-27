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

#[frosh::test(seed = 0)]
fn lab_slots_toggling_nesting_and_events(cx: &TestAppContext) -> Result<(), String> {
    let app = mount_kitchen_sink(cx)?;
    let mut page = app.open("/lab/slots")?;

    // Slot toggling + live signal sync across close/reopen.
    let toggle = "#opened .disclosure > button";
    page.click("#opened [data-frosh-island=\"Counter\"] button")?;
    assert_eq_str(
        &page.find("#opened [data-frosh-island=\"Counter\"]")?.text(),
        "Count: 2",
        "island in an open slot",
    )?;
    page.click(toggle)?;
    assert_eq_str(&page.find(toggle)?.text(), "Show", "closed disclosure")?;
    if page.query("#opened p")?.is_some() {
        return Err("closed disclosure did not clear slot content".to_owned());
    }
    page.click("#opened > [data-frosh-island=\"SignalTrigger\"] button")?;
    assert_eq_str(
        &page
            .find("#opened > [data-frosh-island=\"SignalTrigger\"]")?
            .text(),
        "Bump (2)",
        "signal while closed",
    )?;
    page.click(toggle)?;
    assert_eq_str(
        &page.find("#opened p")?.text(),
        "opened text",
        "reopened slot",
    )?;
    page.click("#opened [data-frosh-island=\"Counter\"] button")?;
    assert_eq_str(
        &page.find("#opened [data-frosh-island=\"Counter\"]")?.text(),
        "Count: 2",
        "island in a reopened slot resets local state",
    )?;
    let inner = "#opened .disclosure [data-frosh-island=\"SignalTrigger\"]";
    assert_eq_str(
        &page.find(inner)?.text(),
        "Bump (2)",
        "live signal in reopened slot",
    )?;
    page.click(&format!("{inner} button"))?;
    assert_eq_str(
        &page
            .find("#opened > [data-frosh-island=\"SignalTrigger\"]")?
            .text(),
        "Bump (3)",
        "signal out of a slot",
    )?;

    // Slot closed at first render.
    page.click("#closed button")?;
    assert_eq_str(
        &page.find("#closed p")?.text(),
        "closed text",
        "slot closed at first render",
    )?;
    page.click("#closed [data-frosh-island=\"Counter\"] button")?;
    assert_eq_str(
        &page.find("#closed [data-frosh-island=\"Counter\"]")?.text(),
        "Count: 21",
        "island in a late slot",
    )?;

    // Switching between two slots in one SlotView + omitted slot stays empty.
    page.click("#tabs button")?;
    assert_eq_str(
        &page.find("#tabs p")?.text(),
        "second tab",
        "second tab slot",
    )?;
    page.click("#tabs [data-frosh-island=\"Counter\"] button")?;
    assert_eq_str(
        &page.find("#tabs [data-frosh-island=\"Counter\"]")?.text(),
        "Count: 41",
        "island in second tab",
    )?;
    if page.query_all("#tabs p")?.len() != 1 {
        return Err("tabs should render exactly one paragraph".to_owned());
    }
    assert_eq_str(
        &page.find("#tabs footer")?.text(),
        "",
        "omitted slot stays empty",
    )?;

    // Propless island.
    page.click("#propless button")?;
    assert_eq_str(&page.find("#propless")?.text(), "Dark", "propless island")?;

    // Nested slots.
    for name in ["one", "two"] {
        assert_eq_str(
            &page.find(&format!("#nested-{name} .inner"))?.text(),
            &format!("inner body {name}"),
            "nested inner slot",
        )?;
        page.click(&format!("#nested-{name} .disclosure button"))?;
        assert_eq_str(
            &page.find(&format!("#nested-{name} .deep"))?.text(),
            &format!("deep body {name}"),
            "nested deep slot",
        )?;
    }
    if page.query_all("#nested-one p")?.len() != 3 {
        return Err("expected 3 paragraphs in #nested-one".to_owned());
    }

    // Slot event bubbling & stopPropagation.
    page.press_key("#events input", "x")?;
    assert_eq_str(
        &page
            .find("#events [data-frosh-island=\"SearchBox\"] output")?
            .text(),
        "keys=1",
        "key in nested island",
    )?;
    assert_eq_str(
        &page.find("#events output")?.text(),
        "clicks=0 removals=0",
        "outer island unaffected by stopped key",
    )?;
    page.press_key("#events button", "x")?;
    assert_eq_str(
        &page.find("#events output")?.text(),
        "clicks=0 removals=1",
        "key in outer island",
    )?;
    page.click("#events p")?;
    assert_eq_str(
        &page.find("#events output")?.text(),
        "clicks=1 removals=1",
        "click on slot content",
    )?;
    page.click("#events input")?;
    assert_eq_str(
        &page.find("#events output")?.text(),
        "clicks=2 removals=1",
        "click in island inside slot",
    )?;
    page.click("#events [data-frosh-island=\"SearchBox\"] button")?;
    assert_eq_str(
        &page
            .find("#events [data-frosh-island=\"SearchBox\"] output")?
            .text(),
        "keys=0",
        "handler that stops click propagation",
    )?;
    page.click("#events p")?;
    assert_eq_str(
        &page.find("#events output")?.text(),
        "clicks=3 removals=1",
        "outer only saw click after stopped one",
    )?;

    Ok(())
}

#[frosh::test(seed = 0)]
fn lab_slots_and_signals_across_navigation(cx: &TestAppContext) -> Result<(), String> {
    let app = mount_kitchen_sink(cx)?;
    let mut page = app.open("/lab/pages/one")?;

    // Open aside slot, mutate signal, close it before navigation.
    let trigger = "aside [data-frosh-island=\"SignalTrigger\"]";
    page.click("aside button")?;
    page.click(&format!("{trigger} button"))?;
    assert_eq_str(
        &page.find(trigger)?.text(),
        "Bump (2)",
        "signal write in aside slot",
    )?;
    page.click("aside button")?;
    if page.query("aside p")?.is_some() {
        return Err("aside slot did not close".to_owned());
    }

    // Navigate to /lab/pages/two via f-client-nav.
    page.click("#to-two")?;
    assert_eq_str(&page.find("#region h1")?.text(), "two", "navigated to two")?;

    let shell = "#region [data-frosh-island=\"SlotShell\"]";
    assert_eq_str(
        &page.find(&format!("{shell} p"))?.text(),
        "open two",
        "open slot on page two",
    )?;
    page.click(&format!("{shell} button"))?;
    assert_eq_str(
        &page.find(&format!("{shell} button"))?.text(),
        "Count: 201",
        "island in new page slot",
    )?;

    let disclosure = "#region [data-frosh-island=\"Disclosure\"]";
    page.click(&format!("{disclosure} button"))?;
    assert_eq_str(
        &page.find(&format!("{disclosure} p"))?.text(),
        "closed two",
        "closed slot on page two",
    )?;
    page.click(&format!(
        "{disclosure} [data-frosh-island=\"Counter\"] button"
    ))?;
    assert_eq_str(
        &page
            .find(&format!("{disclosure} [data-frosh-island=\"Counter\"]"))?
            .text(),
        "Count: 251",
        "island in closed slot on page two",
    )?;

    // Reopen aside slot after navigation: active links and closed-slot signal must survive!
    page.click("aside button")?;
    assert_eq_str(
        &page.find("aside p")?.text(),
        "aside one",
        "aside slot outlived page",
    )?;
    assert_eq_str(
        &page.find(trigger)?.text(),
        "Bump (2)",
        "signal in slot closed during navigation",
    )?;
    let marks = |p: &frosh::test::TestPage| -> Result<Vec<String>, String> {
        Ok(p.query_all("aside a")?
            .into_iter()
            .map(|a| {
                format!(
                    "{}:{}",
                    a.text(),
                    a.attr("aria-current").unwrap_or_else(|| "null".to_owned())
                )
            })
            .collect())
    };
    let initial_marks = marks(&page)?;
    if initial_marks != ["One:null", "Two:page"] {
        return Err(format!(
            "links in slot opened after navigation had wrong aria-current: {initial_marks:?}"
        ));
    }
    page.click("aside .disclosure .disclosure button")?;
    let nested_marks = marks(&page)?;
    if nested_marks.len() != 4 || nested_marks[2..] != ["One:null", "Two:page"] {
        return Err(format!(
            "links in nested slot opened after navigation had wrong aria-current: {nested_marks:?}"
        ));
    }

    Ok(())
}

#[frosh::test(seed = 0)]
fn lab_kept_islands_slots_and_prop_errors(cx: &TestAppContext) -> Result<(), String> {
    let app = mount_kitchen_sink(cx)?;
    let mut page = app.open("/lab/kept/1")?;

    let cart = r#"[data-frosh-key="open-cart"]"#;
    let closed = r#"[data-frosh-key="closed-cart"]"#;
    let counters = format!("{cart} [data-frosh-slot-target] [data-frosh-island=\"Counter\"]");

    page.click(&format!("{cart} .add"))?;
    page.click(&format!("{cart} .pay"))?;
    page.click(&format!("{counters}[data-frosh-key] button"))?;
    page.click(&format!("{counters}:not([data-frosh-key]) button"))?;
    page.click(r#"[data-frosh-key="title"] button"#)?;
    assert_eq_str(
        page.title().as_deref().unwrap_or(""),
        "(1) NOK",
        "title of island on page 1",
    )?;
    assert_eq_str(
        &page.find(&format!("{closed} .pay"))?.text(),
        "101 NOK",
        "signal page 1",
    )?;

    // Navigate to /lab/kept/2: keyed islands keep state, update props & slots.
    page.click("#kept-2")?;
    assert_eq_str(&page.find("#kept h1")?.text(), "page 2", "kept page 2")?;
    assert_eq_str(
        &page.find(&format!("{cart} .pay"))?.text(),
        "200 SEK",
        "kept island new props + signal",
    )?;
    assert_eq_str(
        &page.find(&format!("{cart} .add"))?.text(),
        "2 items",
        "kept island state",
    )?;
    assert_eq_str(
        &page.find(&format!("{cart} p"))?.text(),
        "details 2",
        "new open slot",
    )?;
    assert_eq_str(
        page.title().as_deref().unwrap_or(""),
        "(1) SEK",
        "title of kept island",
    )?;

    let slotted: Vec<String> = page
        .query_all(&format!("{counters} button"))?
        .into_iter()
        .map(|b| b.text())
        .collect();
    if slotted != ["Count: 11", "Count: 2000"] {
        return Err(format!(
            "islands in slot should be kept by key: expected [Count: 11, Count: 2000], got {slotted:?}"
        ));
    }

    page.click(&format!("{closed} .toggle"))?;
    assert_eq_str(
        &page.find(&format!("{closed} p"))?.text(),
        "details 2",
        "closed slot updated",
    )?;
    page.click(r#"#kept > [data-frosh-island="SignalTrigger"] button"#)?;
    assert_eq_str(
        &page.find(&format!("{cart} .pay"))?.text(),
        "201 SEK",
        "kept island follows new page signal",
    )?;
    page.click(&format!("{cart} .pay"))?;
    assert_eq_str(
        &page
            .find(r#"#kept > [data-frosh-island="SignalTrigger"] button"#)?
            .text(),
        "Bump (202)",
        "kept island writes new page signal",
    )?;
    assert_eq_str(
        &page.find(r#"[data-frosh-key="progress"] button"#)?.text(),
        "2% 0",
        "progress island page 2",
    )?;

    // Fragile island works on page 2, then breaks on page 3 while Progress rejects bad props.
    page.focus(r#"[data-frosh-key="fragile"] button"#)?;
    page.click(r#"[data-frosh-key="fragile"] button"#)?;
    assert_eq_str(
        &page.find(r#"[data-frosh-key="fragile"]"#)?.text(),
        "level 22 events",
        "fragile before breaking",
    )?;

    page.click("#kept-3")?;
    assert_eq_str(
        &page.find(&format!("{cart} .pay"))?.text(),
        "300 EUR",
        "page 3 props",
    )?;
    assert_eq_str(
        &page.find(&format!("{cart} p"))?.text(),
        "details 3",
        "page 3 slot",
    )?;
    if !page
        .errors()
        .iter()
        .any(|e| e.contains("Progress") && e.contains("keeps its old props"))
    {
        return Err(format!(
            "expected Progress decode error, got {:?}",
            page.errors()
        ));
    }
    page.click(r#"[data-frosh-key="progress"] button"#)?;
    assert_eq_str(
        &page.find(r#"[data-frosh-key="progress"] button"#)?.text(),
        "2% 1",
        "progress keeps old props on decode error",
    )?;
    page.click(&format!("{closed} .add"))?;
    assert_eq_str(
        &page.find(&format!("{closed} .add"))?.text(),
        "2 items",
        "sibling kept island still works",
    )?;

    // Navigate back to page 1: Progress decodes valid props again while keeping local presses.
    page.click("#kept-1")?;
    assert_eq_str(
        &page.find(&format!("{cart} .pay"))?.text(),
        "100 NOK",
        "back to page 1",
    )?;
    assert_eq_str(
        &page.find(r#"[data-frosh-key="progress"] button"#)?.text(),
        "1% 1",
        "progress decodes props again",
    )?;

    Ok(())
}

#[frosh::test(seed = 0)]
fn lab_failing_islands_and_later_panics(cx: &TestAppContext) -> Result<(), String> {
    let app = mount_kitchen_sink(cx)?;

    // 1. Failing islands on initial mount leave sound islands working.
    // On native (`IS_BROWSER == false`), Gauge with Infinity fails prop decode while
    // BrowserOnly renders its native branch; sound Gauge and SignalTrigger stay live.
    let mut page = app.open("/lab/failures")?;
    let gauge = r#"#sound [data-frosh-island="Gauge"]"#;
    let trigger = r#"#sound [data-frosh-island="SignalTrigger"]"#;
    page.click(&format!("{gauge} button"))?;
    assert_eq_str(
        &page.find(gauge)?.text(),
        "level=1.5 presses=1",
        "sound gauge",
    )?;
    for bumped in [2, 3] {
        page.click(&format!("{trigger} button"))?;
        assert_eq_str(
            &page.find(trigger)?.text(),
            &format!("Bump ({bumped})"),
            "shared signal beside failed island",
        )?;
    }
    if page.query(r#"[data-frosh-hydrated="failed"]"#)?.is_none() {
        return Err("failing Gauge with Infinity props should be marked failed".to_owned());
    }

    // 2. Later panics: render/task/effect panics restart up to 3 times while preserving
    //    slotted islands, and Shortcuts recovers from a panicking window keydown.
    let mut page = app.open("/lab/fuses")?;
    let fuse = |place: &str, btn: &str| format!(r#"[data-frosh-key="{place}"] .{btn}"#);
    let trigger = r#"[data-frosh-island="SignalTrigger"] button"#;

    // Bump shared signal once so load is 2.
    page.click(trigger)?;
    assert_eq_str(
        &page.find(trigger)?.text(),
        "Bump (2)",
        "initial shared load",
    )?;

    for (place, button) in [("render", "render"), ("task", "task"), ("effect", "effect")] {
        page.click(&fuse(place, "press"))?;
        assert_eq_str(
            &page.find(&fuse(place, "press"))?.text(),
            "1 presses",
            place,
        )?;
        let counter = format!(r#"[data-frosh-key="{place}"] [data-frosh-island="Counter"] button"#);
        page.click(&counter)?;
        assert_eq_str(
            &page.find(&counter)?.text(),
            "Count: 6",
            "slotted counter before restart",
        )?;
        page.click(&fuse(place, button))?;
        assert_eq_str(
            &page.find(&fuse(place, "press"))?.text(),
            "0 presses",
            &format!("island restarted: {place}"),
        )?;
        assert_eq_str(
            &page.find(&fuse(place, "load"))?.text(),
            "load 2",
            "live shared signal after restart",
        )?;
        assert_eq_str(
            &page.find(&counter)?.text(),
            "Count: 6",
            &format!("slotted counter preserved across restart: {place}"),
        )?;
        page.click(&counter)?;
        assert_eq_str(
            &page.find(&counter)?.text(),
            "Count: 7",
            "slotted counter works after restart",
        )?;
        page.click(&fuse(place, "press"))?;
        assert_eq_str(
            &page.find(&fuse(place, "press"))?.text(),
            "1 presses",
            "restarted island works",
        )?;
    }

    // 2nd, 3rd, and 4th break on `render` -> stops restarting and marks failed.
    for _ in 0..2 {
        page.click(&fuse("render", "render"))?;
        page.click(&fuse("render", "press"))?;
    }
    page.click(&fuse("render", "render"))?;
    assert_eq_str(
        page.find(r#"[data-frosh-key="render"]"#)?
            .attr("data-frosh-hydrated")
            .as_deref()
            .unwrap_or(""),
        "failed",
        "island gives up after 3 restarts",
    )?;
    page.click(&fuse("render", "press"))?;
    assert_eq_str(
        &page.find(&fuse("render", "press"))?.text(),
        "1 presses",
        "failed island ignores clicks",
    )?;
    page.click(r#"[data-frosh-key="render"] [data-frosh-island="Counter"] button"#)?;
    assert_eq_str(
        &page
            .find(r#"[data-frosh-key="render"] [data-frosh-island="Counter"] button"#)?
            .text(),
        "Count: 8",
        "slotted counter still works inside failed island",
    )?;

    // Window & document events in Shortcuts island (including Escape panic while writing load).
    let keys = r#"[data-frosh-island="Shortcuts"] b"#;
    if page.window_keydown("a") {
        return Err("plain 'a' key should not prevent default".to_owned());
    }
    assert_eq_str(
        &page.find(keys)?.text(),
        "keys: a, load 2",
        "window keydown 'a'",
    )?;
    if !page.window_keydown("F1") {
        return Err("F1 handler should prevent default".to_owned());
    }
    let _ = page.window_keydown("Escape");
    assert_eq_str(
        &page.find(keys)?.text(),
        "keys: aF1, load 2",
        "panicking keydown recovered",
    )?;
    let _ = page.window_keydown("b");
    assert_eq_str(
        &page.find(keys)?.text(),
        "keys: aF1b, load 2",
        "subsequent keydown works",
    )?;
    page.click(trigger)?;
    assert_eq_str(
        &page.find(keys)?.text(),
        "keys: aF1b, load 3",
        "shared signal recovered after window panic",
    )?;
    let resizes = r#"[data-frosh-island="Shortcuts"] i"#;
    page.window_event("resize");
    assert_eq_str(
        &page.find(resizes)?.text(),
        "1 resizes",
        "window resize event",
    )?;
    page.document_event("visibilitychange");
    if page.query(resizes)?.is_some() {
        return Err("visibilitychange should hide Resizes component".to_owned());
    }
    page.window_event("resize");
    page.document_event("visibilitychange");
    assert_eq_str(
        &page.find(resizes)?.text(),
        "0 resizes",
        "Resizes remounts clean on second visibilitychange",
    )?;
    page.window_event("resize");
    assert_eq_str(
        &page.find(resizes)?.text(),
        "1 resizes",
        "single resize listener",
    )?;

    Ok(())
}

#[frosh::test(seed = 0)]
fn lab_error_boundaries_and_head_errors(cx: &TestAppContext) -> Result<(), String> {
    let app = mount_kitchen_sink(cx)?;
    let mut page = app.open("/lab/boundaries")?;

    for (section, initial) in [("on-page", 10), ("streamed", 20)] {
        assert_eq_str(
            &page.find(&format!("#{section} p"))?.text(),
            "Not in stock",
            section,
        )?;
        let buttons: Vec<_> = page
            .query_all(&format!(
                "#{section} [data-frosh-island=\"Counter\"] button"
            ))?
            .into_iter()
            .map(|h| h.id())
            .collect();
        for id in buttons {
            page.click_node(id)?;
        }
        let texts: Vec<String> = page
            .query_all(&format!(
                "#{section} [data-frosh-island=\"Counter\"] button"
            ))?
            .into_iter()
            .map(|h| h.text())
            .collect();
        let wanted = vec![
            format!("Count: {}", initial + 1),
            format!("Count: {}", initial + 2),
        ];
        if texts != wanted {
            return Err(format!(
                "counters in {section}: expected {wanted:?}, got {texts:?}"
            ));
        }
    }

    page.click("#in-slot button")?;
    for (section, item) in [
        ("in-island", "Shoes"),
        ("in-slot", "Hats"),
        ("streamed", "Coats"),
    ] {
        let stock = format!("#{section} [data-frosh-island=\"Stock\"]");
        assert_eq_str(
            &page.find(&stock)?.text(),
            &format!("{item}: unknown Ask again today"),
            "error boundary fallback",
        )?;
        page.click(&format!("{stock} button"))?;
        assert_eq_str(
            &page.find(&stock)?.text(),
            &format!("{item}: 3 today"),
            "error boundary reset",
        )?;
    }

    // On native with unwind, Dioxus ErrorBoundary catches Panics {} inside Unsound
    // and renders its fallback including the slotted Counter.
    page.click(r#"#unsound [data-frosh-island="Counter"] button"#)?;
    assert_eq_str(
        &page
            .find(r#"#unsound [data-frosh-island="Counter"] button"#)?
            .text(),
        "Count: 31",
        "island in ErrorBoundary fallback of Unsound",
    )?;

    // ErrorBoundary inside <Head>.
    let mut page = app.open("/lab/stock-title")?;
    assert_eq_str(
        page.title().as_deref().unwrap_or(""),
        "Shoes: unknown",
        "fallback title in Head",
    )?;
    assert_eq_str(
        page.find(r#"head meta[name="robots"]"#)?
            .attr("content")
            .as_deref()
            .unwrap_or(""),
        "noindex",
        "fallback meta in Head",
    )?;
    page.click(r#"[data-frosh-island="StockTitle"] button"#)?;
    assert_eq_str(
        page.title().as_deref().unwrap_or(""),
        "Shoes: 3",
        "reset title in Head",
    )?;
    if page.query(r#"head meta[name="robots"]"#)?.is_some() {
        return Err("robots meta should be removed after StockTitle reset".to_owned());
    }

    Ok(())
}

#[frosh::test(seed = 0)]
fn lab_markup_in_notes_late_slots_and_form(cx: &TestAppContext) -> Result<(), String> {
    let app = mount_kitchen_sink(cx)?;

    // 1. Markup in notes: user-inserted fake islands/partials/slots must not hijack swaps.
    let mut page = app.open("/lab/notes/one")?;
    let note_buttons: Vec<_> = page
        .query_all(".note")?
        .into_iter()
        .map(|h| h.id())
        .collect();
    for id in note_buttons {
        page.click_node(id)?;
    }
    let counter_sel = r#"#notes [data-frosh-island="Counter"][data-frosh-key="count"]"#;
    let real_counter_text = |p: &frosh::test::TestPage| -> Result<String, String> {
        p.query_all(&format!("{counter_sel} button"))?
            .into_iter()
            .map(|b| b.text())
            .find(|t| t != "copied")
            .ok_or_else(|| "real counter button missing".to_owned())
    };
    let real_btn = page
        .query_all(&format!("{counter_sel} button"))?
        .into_iter()
        .find(|b| b.text() != "copied")
        .ok_or("real counter button missing")?
        .id();
    page.click_node(real_btn)?;
    assert_eq_str(
        &real_counter_text(&page)?,
        "Count: 2",
        "real counter beside copy",
    )?;

    page.click("#to-two")?;
    assert_eq_str(
        &page.find("#notes h1")?.text(),
        "two",
        "swapped real region",
    )?;
    assert_eq_str(
        &real_counter_text(&page)?,
        "Count: 2",
        "real kept island stayed",
    )?;
    assert_eq_str(
        &page.find("aside p")?.text(),
        "copied",
        "fake region untouched",
    )?;
    if page.query("#copied")?.is_some() {
        return Err("copied markup must not inject into head".to_owned());
    }
    page.click("#notes .disclosure button")?;
    assert_eq_str(
        &page.find("#notes .disclosure p")?.text(),
        "slot two",
        "real slot two",
    )?;

    // 2. Late slots: streamed boundary arrives into a closed slot.
    let mut page = app.open("/lab/late-slots")?;
    let disclosure = r#"#late-slot > [data-frosh-island="Disclosure"]"#;
    page.click(&format!("{disclosure} button"))?;
    let counter =
        format!(r#"{disclosure} [data-frosh-slot-target] > [data-frosh-island="Counter"]"#);
    assert_eq_str(
        &page.find(&counter)?.text(),
        "Count: 300",
        "late boundary in closed slot",
    )?;
    page.click(&format!("{counter} button"))?;
    assert_eq_str(
        &page.find(&counter)?.text(),
        "Count: 301",
        "island in late slot clicks",
    )?;
    page.click(&format!(
        r#"{disclosure} [data-frosh-island="Disclosure"] button"#
    ))?;
    assert_eq_str(
        &page.find("#late-slot .deep")?.text(),
        "deep",
        "slot brought by boundary",
    )?;

    // 3. Form island in fallback replaced when streamed boundary resolves.
    let mut page = app.open_streaming("/lab/late-form")?;
    page.click("#early button")?;
    assert_eq_str(
        &page.find("#early button")?.text(),
        "1 of 2 seats",
        "fallback form island",
    )?;
    let trigger_page = app.open("/lab/late-form/send")?;
    if trigger_page.status() != 200 {
        return Err(format!(
            "failed to trigger /lab/late-form/send: {}",
            trigger_page.status()
        ));
    }
    page.finish_stream()?;
    page.click("#late button")?;
    assert_eq_str(
        &page.find("#late button")?.text(),
        "1 of 3 seats",
        "boundary form island",
    )?;

    Ok(())
}

#[frosh::test(seed = 0)]
fn lab_head_in_islands_theme_and_navigation(cx: &TestAppContext) -> Result<(), String> {
    let app = mount_kitchen_sink(cx)?;

    // 1. Dynamic <Head> in islands + escaping + stacked <title> restore.
    let mut page = app.open("/lab/head")?;
    assert_eq_str(
        page.title().as_deref().unwrap_or(""),
        "(0) Inbox",
        "initial inbox title",
    )?;
    page.click("#unread button")?;
    assert_eq_str(
        page.title().as_deref().unwrap_or(""),
        "(1) Inbox",
        "1 unread",
    )?;
    if page.query(r#"head meta[name="many-unread"]"#)?.is_some() {
        return Err("many-unread meta should not exist at 1".to_owned());
    }
    page.click("#unread button")?;
    assert_eq_str(
        page.title().as_deref().unwrap_or(""),
        "(2) Inbox",
        "2 unread",
    )?;
    assert_eq_str(
        page.find(r#"head meta[name="unread"]"#)?
            .attr("content")
            .as_deref()
            .unwrap_or(""),
        r#"2 > "><img class='injected'>"#,
        "escaped meta content",
    )?;
    if page.query(".injected")?.is_some() {
        return Err("meta value leaked into DOM as markup".to_owned());
    }
    assert_eq_str(
        page.find(r#"head meta[name="many-unread"]"#)?
            .attr("content")
            .as_deref()
            .unwrap_or(""),
        "yes",
        "many-unread meta at 2",
    )?;
    page.click("#panel button")?;
    assert_eq_str(
        page.title().as_deref().unwrap_or(""),
        "Panel",
        "panel title override",
    )?;
    page.click("#panel button")?;
    assert_eq_str(
        page.title().as_deref().unwrap_or(""),
        "(2) Inbox",
        "title restored",
    )?;
    page.click("#beside button")?;
    assert_eq_str(
        &page.find("#beside")?.text(),
        "Count: 2",
        "island beside Head islands",
    )?;

    // Late streamed Head island.
    let mut page = app.open("/lab/late-head")?;
    assert_eq_str(
        page.title().as_deref().unwrap_or(""),
        "(0) Late",
        "late head initial",
    )?;
    page.click("#late button")?;
    assert_eq_str(
        page.title().as_deref().unwrap_or(""),
        "(1) Late",
        "late head updated",
    )?;

    // 2. Shared unkeyed <style> across two islands (/lab/theme).
    let mut page = app.open("/lab/theme")?;
    let styles = |p: &frosh::test::TestPage| -> Result<Vec<String>, String> {
        Ok(p.query_all("head style")?
            .into_iter()
            .map(|s| s.text())
            .collect())
    };
    let dark = vec![":root { color-scheme: dark }".to_owned()];
    if styles(&page)? != dark {
        return Err(format!(
            "expected one shared style, got {:?}",
            styles(&page)?
        ));
    }
    page.click("#first button")?;
    page.click("#second button")?;
    if !styles(&page)?.is_empty() {
        return Err(format!(
            "expected no styles when both off, got {:?}",
            styles(&page)?
        ));
    }
    page.click("#first button")?;
    page.click("#second button")?;
    if styles(&page)? != dark {
        return Err(format!(
            "expected one style again, got {:?}",
            styles(&page)?
        ));
    }
    page.click("#first button")?;
    if styles(&page)? != dark {
        return Err(format!(
            "expected kept style from second island, got {:?}",
            styles(&page)?
        ));
    }

    // 3. <Head> across f-client-nav navigations (including shell restoration on /lab/heads/bare).
    let mut page = app.open("/lab/heads/one")?;
    for target in ["also", "two", "bare", "two", "one"] {
        page.click(&format!("#to-{target}"))?;
        assert_eq_str(&page.find("h1")?.text(), target, "heads nav target")?;
        if target == "bare" {
            assert_eq_str(
                page.title().as_deref().unwrap_or(""),
                "Frosh Default",
                "bare page restores shell title",
            )?;
            assert_eq_str(
                page.find(r#"head meta[name="description"]"#)?
                    .attr("content")
                    .as_deref()
                    .unwrap_or(""),
                "Default",
                "bare page restores shell description",
            )?;
        }
    }

    // 4. Head restoration when f-client-nav arrives in a late streamed boundary (/lab/late-nav).
    let mut page = app.open("/lab/late-nav")?;
    assert_eq_str(
        page.title().as_deref().unwrap_or(""),
        "Late",
        "late-nav initial title",
    )?;
    page.click("#to-bare")?;
    assert_eq_str(
        &page.find("h1")?.text(),
        "bare",
        "navigated from late boundary link",
    )?;
    assert_eq_str(
        page.title().as_deref().unwrap_or(""),
        "Frosh Default",
        "late-nav restored shell title",
    )?;
    assert_eq_str(
        page.find(r#"head meta[name="description"]"#)?
            .attr("content")
            .as_deref()
            .unwrap_or(""),
        "Default",
        "late-nav restored shell description",
    )?;

    Ok(())
}
