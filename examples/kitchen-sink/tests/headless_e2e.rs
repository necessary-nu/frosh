#![cfg(server)]

use std::path::PathBuf;

use frosh::test::TestAppContext;
use kitchen_sink::app::build_kitchen_sink_app;
use kitchen_sink::build_test_island_registry;

fn static_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("static")
}

#[frosh::test(iterations = 2)]
fn kitchen_sink_islands_slots_signals_and_partials(cx: &mut TestAppContext) -> Result<(), String> {
    let app = build_kitchen_sink_app(&static_dir(), None, None);
    let test_app = cx.mount_app_with_islands(app, build_test_island_registry())?;
    let mut page = test_app.open("/")?;

    if page.title().as_deref() != Some("Frosh Kitchen Sink") {
        return Err(format!("unexpected page title: {:?}", page.title()));
    }

    // Hero Counter hydrates and increments on click.
    let hero_sel = r#"[data-frosh-key="hero-counter"] button"#;
    if page.find(hero_sel)?.text() != "Count: 3" {
        return Err(format!(
            "unexpected hero counter: {}",
            page.find(hero_sel)?.text()
        ));
    }
    page.click(hero_sel)?;
    if page.find(hero_sel)?.text() != "Count: 4" {
        return Err(format!(
            "hero counter did not increment: {}",
            page.find(hero_sel)?.text()
        ));
    }

    // Custom tbody wrapper island renders table rows.
    if page.find("tbody td")?.text() != "row-alpha" {
        return Err("TableRows tbody wrapper island missing".to_owned());
    }

    // OuterCard renders nested Counter as ordinary child inside one island.
    let outer_btn = ".outer-card button";
    if page.find(outer_btn)?.text() != "Count: 5" {
        return Err("OuterCard nested Counter mismatch".to_owned());
    }
    page.click(outer_btn)?;
    if page.find(outer_btn)?.text() != "Count: 6" {
        return Err("OuterCard nested Counter did not increment".to_owned());
    }

    // SlotShell revives server slot body and hydrates nested Counter inside it.
    let slot_btn = ".slot-shell button";
    if page.find(slot_btn)?.text() != "Count: 11" {
        return Err("SlotShell nested Counter did not hydrate".to_owned());
    }
    page.click(slot_btn)?;
    if page.find(slot_btn)?.text() != "Count: 12" {
        return Err("SlotShell nested Counter did not increment".to_owned());
    }

    // Cross-island IslandSignal reactivity: SignalTrigger updates SignalDisplay.
    if page.find(".signal-display span")?.text() != "Shared: 10" {
        return Err("unexpected initial SignalDisplay".to_owned());
    }
    page.click(r#"[data-frosh-island="SignalTrigger"] button"#)?;
    if page.find(".signal-display span")?.text() != "Shared: 11" {
        return Err(format!(
            "SignalTrigger did not update SignalDisplay: {}",
            page.find(".signal-display span")?.text()
        ));
    }

    // f-client-nav + f-partial appends a hydrated Counter to the feed region
    // and updates Head title while preserving hero Counter state.
    page.click("#load-partial")?;
    if page.title().as_deref() != Some("Partials View") {
        return Err(format!(
            "f-partial did not update title: {:?}",
            page.title()
        ));
    }
    let partial_btn = r#"#feed-box [data-frosh-key="inside-partial"] button"#;
    if page.find(partial_btn)?.text() != "Count: 2" {
        return Err(format!(
            "partial island did not hydrate: {}",
            page.find(partial_btn)?.text()
        ));
    }
    page.click(partial_btn)?;
    if page.find(partial_btn)?.text() != "Count: 3" {
        return Err("partial island did not increment on click".to_owned());
    }
    if page.find(hero_sel)?.text() != "Count: 4" {
        return Err("hero counter lost state during partial append".to_owned());
    }

    Ok(())
}

#[frosh::test(seed = 0)]
fn kitchen_sink_admin_csrf_form_and_counter(cx: &TestAppContext) -> Result<(), String> {
    let app = build_kitchen_sink_app(&static_dir(), None, None);
    let test_app = cx.mount_app_with_islands(app, build_test_island_registry())?;
    let mut page = test_app.open("/admin/settings")?;

    // Hydrated Counter inside mounted sub-app works.
    let counter_btn = r#"[data-frosh-key="admin-counter"] button"#;
    if page.find(counter_btn)?.text() != "Count: 7" {
        return Err("admin Counter initial mismatch".to_owned());
    }
    page.click(counter_btn)?;
    if page.find(counter_btn)?.text() != "Count: 8" {
        return Err("admin Counter did not increment".to_owned());
    }

    // CSRF cookie + hidden CsrfInput token submits cleanly.
    page.fill("input[name=\"title\"]", "Headless")?;
    page.click("form button[type=\"submit\"]")?;
    if page.status() != 200 || !page.html().contains("title=Headless") {
        return Err(format!(
            "admin CSRF form submission failed (status={}): {}",
            page.status(),
            page.html()
        ));
    }
    Ok(())
}
