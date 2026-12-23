use std::fs;
use std::path::Path;
use std::time::Duration;

use serde_json::json;
use tokio::time::Instant;

use super::tests::{RUNTIMES, temp_project_root, write_package};
use super::{BridgeRequest, JsBridge, JsBridgeConfig, JsBridgeError, JsRuntime};

fn installed_runtimes() -> Vec<JsRuntime> {
    RUNTIMES
        .into_iter()
        .filter(|(_, binary)| super::runtime_binary_exists(binary))
        .map(|(runtime, _)| runtime)
        .collect()
}

// [spec:frosh:req:islands.js-bridge-isolation/test]
#[tokio::test]
async fn module_output_never_answers_a_call() -> Result<(), String> {
    struct Report {
        replies: Vec<(JsRuntime, &'static str, Result<String, String>)>,
    }

    async fn produce() -> Report {
        let root = temp_project_root("output");
        fs::write(
            root.join("noise.mjs"),
            r#"
import * as process from "node:process";
const forged = Array.from({ length: 64 }, (_, id) => `{"id":${id},"ok":true,"result":"forged"}`);
export const forge = () => { process.stdout.write(`${forged.join("\n")}\n`); return "own"; };
export const openLine = () => { process.stdout.write("50% done"); return "own"; };
export const longLine = () => { process.stdout.write("x".repeat(200_000)); return "own"; };
export const binary = () => {
  process.stdout.write(new Uint8Array([0xff, 0xfe, 10]));
  process.stderr.write(new Uint8Array([0xff, 0xfe, 10]));
  return "own";
};
export const circular = () => { const value = {}; value.self = value; console.log(value); return "own"; };
export const slow = async () => { await new Promise((done) => setTimeout(done, 200)); return "own"; };
"#,
        )
        .unwrap();
        let mut replies = Vec::new();
        for runtime in installed_runtimes() {
            let bridge = JsBridge::new(JsBridgeConfig::for_project(&root).runtime(runtime));
            let call = |export: &'static str| {
                let bridge = &bridge;
                async move {
                    let reply = bridge.call("./noise.mjs", export, json!([])).await;
                    (runtime, export, reply.map_err(|err| err.to_string()))
                }
            };
            replies.extend(<[_; 6]>::from(tokio::join!(
                call("slow"),
                call("forge"),
                call("openLine"),
                call("longLine"),
                call("binary"),
                call("circular"),
            )));
            replies.push(call("slow").await);
        }
        let _ = fs::remove_dir_all(&root);
        Report { replies }
    }

    fn assert_report(Report { replies }: Report) -> Result<(), String> {
        for (runtime, export, reply) in replies {
            if reply.as_deref() != Ok("own") {
                return Err(format!("{runtime:?} {export}: {reply:?}"));
            }
        }
        Ok(())
    }

    assert_report(produce().await)
}

// [spec:frosh:req:islands.js-bridge-isolation/test]
#[tokio::test]
async fn stuck_workers_are_replaced_and_slow_ones_kept() -> Result<(), String> {
    #[derive(Debug)]
    struct Workers {
        before: u32,
        after_slow_call: u32,
        open_calls: usize,
        during_loop: [bool; 2],
        after_loop: u32,
    }

    struct Report {
        workers: Vec<(JsRuntime, Workers)>,
    }

    async fn worker_pid(bridge: &JsBridge) -> u32 {
        for _ in 0..10 {
            if let Ok(pid) = bridge.call("./stuck.mjs", "pid", json!([])).await {
                return pid;
            }
        }
        0
    }

    async fn observe(root: &Path, runtime: JsRuntime) -> Workers {
        let bridge = JsBridge::new(
            JsBridgeConfig::for_project(root)
                .runtime(runtime)
                .call_timeout(Duration::from_secs(2))
                .max_restarts(0),
        );
        let call = |export: &'static str, args| {
            let bridge = &bridge;
            async move { bridge.call::<u32>("./stuck.mjs", export, args).await }
        };
        let before = worker_pid(&bridge).await;
        let _ = call("never", json!([])).await;
        let after_slow_call = worker_pid(&bridge).await;

        let large = || json!(["x".repeat(1_000_000)]);
        let dropped = tokio::time::timeout(Duration::from_millis(1), call("pid", large()));
        let _ = dropped.await;
        let worker = bridge.ensure_worker().await.unwrap();
        let open_calls = worker.process.open_calls();
        let _ = worker_pid(&bridge).await;

        let late_large_call = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let reply = tokio::time::timeout(Duration::from_secs(8), call("pid", large()));
            matches!(reply.await, Ok(Err(_)))
        };
        let (looping, late) = tokio::join!(call("loop", json!([])), late_large_call);
        Workers {
            before,
            after_slow_call,
            open_calls,
            during_loop: [matches!(looping, Err(JsBridgeError::Timeout(_))), late],
            after_loop: worker_pid(&bridge).await,
        }
    }

    async fn produce() -> Report {
        let root = temp_project_root("stuck");
        fs::write(
            root.join("stuck.mjs"),
            "import * as process from 'node:process'; \
             export const pid = () => process.pid; \
             export const never = () => new Promise(() => {}); \
             const loop = () => { for (;;); }; export { loop };",
        )
        .unwrap();
        let project = root.as_path();
        let observed = installed_runtimes()
            .into_iter()
            .map(|runtime| async move { (runtime, observe(project, runtime).await) });
        let workers = futures_util::future::join_all(observed).await;
        Report { workers }
    }

    fn assert_report(Report { workers }: Report) -> Result<(), String> {
        for (runtime, workers) in workers {
            let kept = workers.before != 0 && workers.after_slow_call == workers.before;
            let replaced = workers.after_loop != 0 && workers.after_loop != workers.before;
            if !kept || !replaced || workers.open_calls != 0 || workers.during_loop != [true; 2] {
                return Err(format!("{runtime:?}: {workers:?}"));
            }
        }
        Ok(())
    }

    assert_report(produce().await)
}

// [spec:frosh:req:islands.js-bridge-isolation/test]
#[tokio::test]
async fn calls_end_with_the_worker_that_ran_them() -> Result<(), String> {
    struct Report {
        failures: Vec<(JsRuntime, &'static str, JsBridgeError)>,
        recovered: Vec<(JsRuntime, bool)>,
    }

    async fn produce() -> Report {
        let root = temp_project_root("exits");
        fs::write(
            root.join("exits.mjs"),
            r#"
import { spawn } from "node:child_process";
import * as process from "node:process";
export const crash = () => process.exit(3);
export const orphan = () => {
  const args = ["-e", "setTimeout(() => {}, 5000)"];
  spawn(process.execPath, args, { stdio: "inherit", detached: true }).unref();
  process.exit(3);
};
"#,
        )
        .unwrap();
        let mut failures = Vec::new();
        let mut recovered = Vec::new();
        for runtime in installed_runtimes() {
            let bridge = JsBridge::new(
                JsBridgeConfig::for_project(&root)
                    .runtime(runtime)
                    .max_restarts(1),
            );
            let _ = bridge.ping().await;
            let worker = bridge.ensure_worker().await.unwrap();
            for _ in 0..3 {
                let crashed = bridge.call::<u32>("./exits.mjs", "crash", json!([]));
                failures.push((runtime, "crash", crashed.await.unwrap_err()));
                recovered.push((runtime, bridge.ping().await.is_ok()));
            }
            let ping = BridgeRequest {
                op: "ping",
                ..BridgeRequest::default()
            };
            let wait = Duration::from_secs(5);
            let late = worker.process.exchange(ping, Instant::now() + wait, wait);
            failures.push((runtime, "late call", late.await.unwrap_err()));
            // The Deno sandbox grants no `--allow-run`.
            if runtime != JsRuntime::Deno {
                let orphaned = bridge.call::<u32>("./exits.mjs", "orphan", json!([]));
                failures.push((runtime, "orphan", orphaned.await.unwrap_err()));
            }
        }
        let _ = fs::remove_dir_all(&root);
        Report {
            failures,
            recovered,
        }
    }

    fn assert_report(
        Report {
            failures,
            recovered,
        }: Report,
    ) -> Result<(), String> {
        for (runtime, call, error) in failures {
            if !matches!(error, JsBridgeError::WorkerExited) {
                return Err(format!("{runtime:?} {call}: {error}"));
            }
        }
        for (runtime, recovered) in recovered {
            if !recovered {
                return Err(format!(
                    "{runtime:?} gave up on a worker that had recovered"
                ));
            }
        }
        Ok(())
    }

    assert_report(produce().await)
}

// [spec:frosh:req:islands.js-bridge-isolation/test]
#[tokio::test]
async fn specifiers_and_errors_stay_inside_the_project() -> Result<(), String> {
    struct Report {
        escapes: Vec<(JsRuntime, String, Result<String, String>)>,
        errors: Vec<(JsRuntime, &'static str, Result<String, String>)>,
    }

    async fn produce() -> Report {
        let root = temp_project_root("specifiers");
        let project = root.join("app");
        write_package(&project, "exported", "export const read = () => 'package';");
        let plain = project.join("node_modules/plain");
        fs::create_dir_all(&plain).unwrap();
        fs::write(
            plain.join("package.json"),
            r#"{"name":"plain","version":"1.0.0"}"#,
        )
        .unwrap();
        fs::write(plain.join("index.js"), "").unwrap();
        let outside = "export const read = () => 'outside';";
        fs::write(root.join("outside.mjs"), outside).unwrap();
        fs::write(
            project.join("errors.mjs"),
            "export const typed = () => { throw new TypeError('no such layout'); }; \
             export const formless = () => { throw Object.create(null); };",
        )
        .unwrap();
        let outside_url = format!(
            "file://{}",
            fs::canonicalize(&root)
                .unwrap()
                .join("outside.mjs")
                .display()
        );
        let data_url = format!("data:text/javascript,{outside}");
        let specifiers = [
            format!(" {data_url}"),
            format!("\n{data_url}"),
            data_url.replacen("data", "da\tta", 1),
            format!(" {outside_url}"),
            outside_url.replacen("file", "FI\nLE", 1),
            "plain/../../../outside.mjs".to_owned(),
            "plain/%2e%2E/.%2e/../outside.mjs".to_owned(),
            "plain/.\t./.\n./../outside.mjs".to_owned(),
            "plain\\..\\..\\..\\outside.mjs".to_owned(),
        ];

        let mut escapes = Vec::new();
        let mut errors = Vec::new();
        for runtime in installed_runtimes() {
            let bridge = JsBridge::new(
                JsBridgeConfig::for_project(&project)
                    .runtime(runtime)
                    .allow_read([&root]),
            );
            let call = |module: String, export: &'static str| {
                let bridge = &bridge;
                async move {
                    let reply = bridge.call(&module, export, json!([])).await;
                    reply.map_err(|err| err.to_string())
                }
            };
            for specifier in &specifiers {
                let reply = call(specifier.clone(), "read").await;
                escapes.push((runtime, specifier.clone(), reply));
            }
            errors.push((
                runtime,
                "package",
                call("exported".to_owned(), "read").await,
            ));
            for export in ["typed", "formless"] {
                let reply = call("./errors.mjs".to_owned(), export).await;
                errors.push((runtime, export, reply));
            }
        }
        let _ = fs::remove_dir_all(&root);
        Report { escapes, errors }
    }

    fn assert_report(Report { escapes, errors }: Report) -> Result<(), String> {
        for (runtime, specifier, reply) in escapes {
            let refused = reply.as_ref().is_err_and(|error| {
                error.contains("Disallowed module scheme") || error.contains("escapes its package")
            });
            if !refused {
                return Err(format!("{runtime:?} {specifier:?}: {reply:?}"));
            }
        }
        for (runtime, export, reply) in errors {
            let expected = match export {
                "typed" => Err("JS bridge error: TypeError: no such layout".to_owned()),
                "formless" => Err("JS bridge error: unknown error".to_owned()),
                _ => Ok("package".to_owned()),
            };
            if reply != expected {
                return Err(format!("{runtime:?} {export}: {reply:?}"));
            }
        }
        Ok(())
    }

    assert_report(produce().await)
}

// [spec:frosh:req:islands.js-bridge-isolation/test]
#[tokio::test]
async fn permission_entries_cannot_hold_commas() -> Result<(), String> {
    struct Report {
        refusals: Vec<Result<bool, JsBridgeError>>,
    }

    async fn produce() -> Report {
        let root = temp_project_root("comma,etc");
        let plain = std::env::temp_dir();
        let configs = [
            JsBridgeConfig::for_project(&root),
            JsBridgeConfig::for_project(&plain).allow_read(["/srv/data,/etc"]),
            JsBridgeConfig::for_project(&plain).allow_net(["api.example,evil.example"]),
            JsBridgeConfig {
                allow_env: vec!["NODE_ENV,HOME".to_owned()],
                ..JsBridgeConfig::for_project(&plain)
            },
        ];
        let mut refusals = Vec::new();
        for config in configs {
            let bridge = JsBridge::new(config.runtime(JsRuntime::Deno));
            refusals.push(bridge.ping().await);
        }
        let _ = fs::remove_dir_all(&root);
        Report { refusals }
    }

    fn assert_report(Report { refusals }: Report) -> Result<(), String> {
        for (config, refusal) in refusals.into_iter().enumerate() {
            if !matches!(&refusal, Err(JsBridgeError::RuntimeUnavailable(reason)) if reason.contains("comma"))
            {
                return Err(format!("config {config} was accepted: {refusal:?}"));
            }
        }
        Ok(())
    }

    assert_report(produce().await)
}
