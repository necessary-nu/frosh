//! What the client of an app is made of.

use std::fs;
use std::path::Path;
use std::process::Command;

use frosh_cli::{InitConfig, run_init};

/// Props and signals of enough kinds to need all of the client's own JSON code.
const ISLAND: &str = r#"
#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Order {
    pub price: f64,
    pub parts: std::collections::HashMap<u64, Option<String>>,
}

#[island]
pub fn Orders(orders: IslandSignal<Vec<Order>>) -> Element {
    let mut orders = orders.bind_signal();
    rsx! { button { onclick: move |_| orders.clear(), "{orders.len()}" } }
}
"#;

// [spec:frosh:req:islands.client-json/test]
#[test]
fn clients_leave_json_to_the_browser() -> Result<(), String> {
    struct Report {
        is_named: bool,
        linked: Vec<String>,
    }

    /// The module path of each function of `serde_json` begins so in its name.
    /// One of another crate can end in that of the crate it was compiled in.
    fn of_serde_json(names: &str) -> impl Iterator<Item = String> {
        let found = names
            .match_indices("10serde_json")
            .map(|(at, _)| &names[at..]);
        found
            .map(|name| name.chars().take(40).collect::<String>())
            .filter(|name| name[12..].starts_with(|next: char| next.is_ascii_digit()))
    }

    fn produce() -> Report {
        let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let repository = crate_dir.ancestors().nth(2).unwrap_or(crate_dir);
        let tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
        let target = tmp.parent().unwrap_or(tmp);
        let dir = tmp.join("plain-client");
        let _ = fs::remove_dir_all(&dir);
        let mut config = InitConfig::for_dir(&dir);
        config.name = Some("plain-client".to_owned());
        config.frosh_path = Some(repository.to_path_buf());
        run_init(&config).unwrap();
        let manifest = fs::read_to_string(dir.join("Cargo.toml")).unwrap() + "\n[workspace]\n";
        fs::write(dir.join("Cargo.toml"), manifest).unwrap();
        fs::copy(repository.join("Cargo.lock"), dir.join("Cargo.lock")).unwrap();
        let island = dir.join("src/islands/counter.rs");
        fs::write(&island, fs::read_to_string(&island).unwrap() + ISLAND).unwrap();
        let status = Command::new(env!("CARGO"))
            .args(["build", "--lib", "--target", "wasm32-unknown-unknown"])
            .env("FROSH_CLI", "1")
            // Debug information names types that the client has no code for.
            .env("CARGO_PROFILE_DEV_STRIP", "debuginfo")
            .env("CARGO_TARGET_DIR", target)
            .env("CARGO_BUILD_BUILD_DIR", target)
            .current_dir(&dir)
            .status()
            .unwrap();
        assert!(status.success(), "the client must compile");
        let client = target.join("wasm32-unknown-unknown/debug/plain_client.wasm");
        let client = fs::read(client).unwrap();
        let names = String::from_utf8_lossy(&client);
        let mut linked: Vec<_> = of_serde_json(&names).collect();
        for floats in ["flt2dec", "dec2flt"] {
            linked.extend(names.matches(floats).map(ToOwned::to_owned));
        }
        linked.dedup();
        Report {
            is_named: names.contains("10frosh_core4json"),
            linked,
        }
    }

    fn assert_report(Report { is_named, linked }: Report) -> Result<(), String> {
        if !is_named {
            return Err("the client does not name its functions any more".to_owned());
        }
        if !linked.is_empty() {
            return Err(format!("the client has {}", linked.join("\n")));
        }
        Ok(())
    }

    assert_report(produce())
}
