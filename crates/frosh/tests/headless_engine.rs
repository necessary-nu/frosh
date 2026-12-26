#![cfg(all(not(target_arch = "wasm32"), feature = "test-support"))]

use std::time::Duration;

use frosh::prelude::*;
use frosh::test::{StdRng, TestAppContext, TestExecutor, TestIslandRegistry};

#[island]
pub fn ClickBox(initial: i32) -> Element {
    let mut count = use_signal(|| initial);
    rsx! {
        div { class: "click-box",
            span { class: "n", "{count}" }
            button {
                class: "inc",
                onclick: move |_| count += 1,
                "Increment"
            }
        }
    }
}

#[frosh::test(iterations = 3)]
async fn macro_async_with_context_rng_and_executor(
    cx: &mut TestAppContext,
    rng: StdRng,
    exec: TestExecutor,
) -> Result<(), String> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let fired = Arc::new(AtomicBool::new(false));
    let fired_clone = Arc::clone(&fired);
    let timer_exec = exec.clone();
    cx.background_spawn(async move {
        timer_exec.timer(Duration::from_secs(5)).await;
        fired_clone.store(true, Ordering::SeqCst);
    })
    .detach();

    cx.run_until_parked();
    if fired.load(Ordering::SeqCst) {
        return Err("timer fired before clock advanced".to_owned());
    }
    cx.advance_clock(Duration::from_secs(5));
    if !fired.load(Ordering::SeqCst) {
        return Err("timer did not fire after advance_clock".to_owned());
    }

    let _ = rng;
    let islands = TestIslandRegistry::new();
    islands.register("ClickBox", __frosh_hydrate_ClickBox, __frosh_inner_ClickBox);

    let app = App::<()>::new().get("/", |ctx| async move {
        ctx.render(rsx! {
            Document {
                Head { title { "Macro Test" } }
                ClickBox { initial: 4 }
            }
        })
    });
    let test_app = cx.mount_app_with_islands(app, islands)?;
    let mut page = test_app.open("/")?;
    if page.find(".click-box .n")?.text() != "4" {
        return Err("initial island render mismatch".to_owned());
    }
    page.click(".click-box button.inc")?;
    if page.find(".click-box .n")?.text() != "5" {
        return Err("island click did not increment".to_owned());
    }
    Ok(())
}

#[frosh::test(seed = 7)]
fn macro_sync_test_with_context(cx: &TestAppContext) -> Result<(), String> {
    if cx.seed() != 7 {
        return Err(format!("expected seed 7, got {}", cx.seed()));
    }
    let app = App::<()>::new().get("/hi", |ctx| async move {
        ctx.render(rsx! {
            Document { p { id: "msg", "hello" } }
        })
    });
    let test_app = cx.mount_app(app)?;
    let page = test_app.open("/hi")?;
    if page.find("#msg")?.text() != "hello" {
        return Err("unexpected /hi body".to_owned());
    }
    Ok(())
}
