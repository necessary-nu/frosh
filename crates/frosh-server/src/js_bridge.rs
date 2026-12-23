use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex as AsyncMutex, oneshot};

pub const BRIDGE_WORKER_JS: &str = include_str!("../../../js/bridge_worker.mjs");

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JsRuntime {
    #[default]
    Auto,
    Deno,
    Bun,
    Node,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JsRenderFramework {
    #[default]
    Preact,
    React,
    Vanilla,
}

impl JsRenderFramework {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Preact => "preact",
            Self::React => "react",
            Self::Vanilla => "vanilla",
        }
    }
}

#[derive(Clone, Debug)]
pub struct JsBridgeConfig {
    pub runtime: JsRuntime,
    pub cwd: PathBuf,
    pub deno_config: Option<PathBuf>,
    pub allow_net: Vec<String>,
    pub allow_read: Vec<PathBuf>,
    pub allow_env: Vec<String>,
    pub call_timeout: Duration,
    pub max_restarts: usize,
}

impl Default for JsBridgeConfig {
    fn default() -> Self {
        Self {
            runtime: JsRuntime::Auto,
            cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            deno_config: None,
            allow_net: Vec::new(),
            allow_read: Vec::new(),
            allow_env: vec!["NODE_ENV".to_owned()],
            call_timeout: Duration::from_secs(15),
            max_restarts: 3,
        }
    }
}

impl JsBridgeConfig {
    pub fn for_project(cwd: impl Into<PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            ..Self::default()
        }
    }

    pub fn runtime(mut self, runtime: JsRuntime) -> Self {
        self.runtime = runtime;
        self
    }

    pub fn deno_config(mut self, path: impl Into<PathBuf>) -> Self {
        self.deno_config = Some(path.into());
        self
    }

    pub fn allow_net(mut self, hosts: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.allow_net = hosts.into_iter().map(Into::into).collect();
        self
    }

    pub fn allow_read(mut self, paths: impl IntoIterator<Item = impl Into<PathBuf>>) -> Self {
        self.allow_read = paths.into_iter().map(Into::into).collect();
        self
    }

    pub fn call_timeout(mut self, timeout: Duration) -> Self {
        self.call_timeout = timeout;
        self
    }

    pub fn max_restarts(mut self, max_restarts: usize) -> Self {
        self.max_restarts = max_restarts;
        self
    }
}

#[derive(Debug)]
pub enum JsBridgeError {
    RuntimeUnavailable(String),
    Spawn(io::Error),
    Io(io::Error),
    Timeout(Duration),
    Remote(String),
    Deserialize(serde_json::Error),
    WorkerExited,
}

impl fmt::Display for JsBridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RuntimeUnavailable(msg) => write!(f, "JS runtime unavailable: {msg}"),
            Self::Spawn(err) => write!(f, "failed to spawn JS bridge worker: {err}"),
            Self::Io(err) => write!(f, "JS bridge I/O error: {err}"),
            Self::Timeout(dur) => write!(f, "JS bridge call timed out after {dur:?}"),
            Self::Remote(msg) => write!(f, "JS bridge error: {msg}"),
            Self::Deserialize(err) => write!(f, "JS bridge deserialization error: {err}"),
            Self::WorkerExited => write!(f, "JS bridge worker exited unexpectedly"),
        }
    }
}

impl std::error::Error for JsBridgeError {}

#[derive(Serialize)]
struct BridgeRequest<'a> {
    id: u64,
    op: &'static str,
    module: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    export: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    args: Option<&'a Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    props: Option<&'a Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    framework: Option<&'static str>,
}

#[derive(Deserialize)]
struct BridgeResponse {
    id: u64,
    ok: bool,
    #[serde(default)]
    result: Value,
    #[serde(default)]
    error: Option<String>,
}

type PendingMap = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, JsBridgeError>>>>>;

struct ActiveWorker {
    stdin: Arc<AsyncMutex<ChildStdin>>,
    pending: PendingMap,
    alive: Arc<AtomicBool>,
    _child: AsyncMutex<Child>,
}

struct JsBridgeInner {
    config: JsBridgeConfig,
    next_id: AtomicU64,
    restarts: AtomicUsize,
    worker: AsyncMutex<Option<Arc<ActiveWorker>>>,
    worker_script: Mutex<Option<PathBuf>>,
}

impl Drop for JsBridgeInner {
    fn drop(&mut self) {
        if let Some(script_path) = lock_unpoisoned(&self.worker_script).take()
            && let Some(parent) = script_path.parent()
        {
            let _ = fs::remove_dir_all(parent);
        }
    }
}

// [spec:frosh:req:islands.js-server-bridge]
#[derive(Clone)]
pub struct JsBridge {
    inner: Arc<JsBridgeInner>,
}

static AUTO_JS_RUNTIME: OnceLock<Option<JsRuntime>> = OnceLock::new();

fn runtime_binary_exists(bin: &str) -> bool {
    std::process::Command::new(bin)
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn probe_auto_runtime() -> Option<JsRuntime> {
    if runtime_binary_exists("deno") {
        Some(JsRuntime::Deno)
    } else if runtime_binary_exists("bun") {
        Some(JsRuntime::Bun)
    } else if runtime_binary_exists("node") {
        Some(JsRuntime::Node)
    } else {
        None
    }
}

pub fn resolve_js_runtime(preferred: JsRuntime) -> Result<JsRuntime, JsBridgeError> {
    match preferred {
        JsRuntime::Auto => AUTO_JS_RUNTIME
            .get_or_init(probe_auto_runtime)
            .ok_or_else(|| {
                JsBridgeError::RuntimeUnavailable(
                    "none of `deno`, `bun`, or `node` found on PATH".to_owned(),
                )
            }),
        other => Ok(other),
    }
}

async fn resolve_js_runtime_async(preferred: JsRuntime) -> Result<JsRuntime, JsBridgeError> {
    match preferred {
        JsRuntime::Auto => {
            if let Some(cached) = AUTO_JS_RUNTIME.get() {
                return cached.ok_or_else(|| {
                    JsBridgeError::RuntimeUnavailable(
                        "none of `deno`, `bun`, or `node` found on PATH".to_owned(),
                    )
                });
            }
            tokio::task::spawn_blocking(|| resolve_js_runtime(JsRuntime::Auto))
                .await
                .map_err(|err| JsBridgeError::Io(io::Error::other(err)))?
        }
        other => Ok(other),
    }
}

fn detect_deno_config(config: &JsBridgeConfig) -> Option<PathBuf> {
    if let Some(ref explicit) = config.deno_config {
        return Some(explicit.clone());
    }
    for candidate in ["deno.json", "deno.jsonc"] {
        let p = config.cwd.join(candidate);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn check_sandbox_runtime(
    config: &JsBridgeConfig,
    resolved: JsRuntime,
) -> Result<JsRuntime, JsBridgeError> {
    let has_sandbox_policy = !config.allow_read.is_empty()
        || !config.allow_net.is_empty()
        || config.deno_config.is_some();
    if config.runtime == JsRuntime::Auto && resolved != JsRuntime::Deno && has_sandbox_policy {
        return Err(JsBridgeError::RuntimeUnavailable(
            "sandboxed JsBridge requires `deno`; select JsRuntime::Bun or JsRuntime::Node explicitly to opt out of sandboxing"
                .to_owned(),
        ));
    }
    Ok(resolved)
}

fn build_deno_command(config: &JsBridgeConfig, worker_script: &Path) -> Command {
    let mut cmd = Command::new("deno");
    cmd.arg("run");
    let mut read_paths = vec![config.cwd.clone(), worker_script.to_path_buf()];
    read_paths.extend(config.allow_read.iter().cloned());
    let mut read_list: Vec<String> = Vec::with_capacity(read_paths.len() * 2);
    for p in &read_paths {
        let raw = p.to_string_lossy().into_owned();
        if !read_list.contains(&raw) {
            read_list.push(raw);
        }
        if let Ok(canon) = fs::canonicalize(p) {
            let canon_str = canon.to_string_lossy().into_owned();
            if !read_list.contains(&canon_str) {
                read_list.push(canon_str);
            }
        }
    }
    cmd.arg(format!("--allow-read={}", read_list.join(",")));
    if !config.allow_net.is_empty() {
        cmd.arg(format!("--allow-net={}", config.allow_net.join(",")));
    }
    if !config.allow_env.is_empty() {
        cmd.arg(format!("--allow-env={}", config.allow_env.join(",")));
    }
    if let Some(cfg) = detect_deno_config(config) {
        cmd.arg("-c").arg(cfg);
    }
    cmd.arg(worker_script);
    cmd
}

/// Makes the project's npm packages resolvable from the worker's directory,
/// which is where Deno looks for the packages the worker itself imports.
fn link_project_packages(project_dir: &Path, worker_dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    #[cfg(windows)]
    use std::os::windows::fs::symlink_dir as symlink;

    let project_dir = fs::canonicalize(project_dir)?;
    for name in ["package.json", "node_modules"] {
        let nearest = project_dir
            .ancestors()
            .map(|dir| dir.join(name))
            .find(|path| path.exists());
        if let Some(target) = nearest {
            symlink(target, worker_dir.join(name))?;
        }
    }
    Ok(())
}

impl JsBridge {
    pub fn new(config: JsBridgeConfig) -> Self {
        Self {
            inner: Arc::new(JsBridgeInner {
                config,
                next_id: AtomicU64::new(1),
                restarts: AtomicUsize::new(0),
                worker: AsyncMutex::new(None),
                worker_script: Mutex::new(None),
            }),
        }
    }

    fn ensure_worker_script(&self) -> Result<PathBuf, JsBridgeError> {
        let mut slot = lock_unpoisoned(&self.inner.worker_script);
        if let Some(ref existing) = *slot
            && existing.is_file()
        {
            return Ok(existing.clone());
        }
        let mut rand_bytes = [0u8; 8];
        let _ = getrandom::fill(&mut rand_bytes);
        let mut suffix = String::with_capacity(16);
        for b in rand_bytes {
            let _ = std::fmt::Write::write_fmt(&mut suffix, format_args!("{b:02x}"));
        }
        let dir =
            std::env::temp_dir().join(format!("frosh-js-bridge-{}-{suffix}", std::process::id()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new()
                .mode(0o700)
                .create(&dir)
                .map_err(JsBridgeError::Io)?;
        }
        #[cfg(not(unix))]
        fs::create_dir(&dir).map_err(JsBridgeError::Io)?;
        let path = dir.join("worker.mjs");
        fs::write(&path, BRIDGE_WORKER_JS).map_err(JsBridgeError::Io)?;
        if let Err(err) = link_project_packages(&self.inner.config.cwd, &dir) {
            tracing::warn!(target: "frosh::js_bridge", "npm packages may not resolve: {err}");
        }
        *slot = Some(path.clone());
        Ok(path)
    }

    // [spec:frosh:req:islands.js-bridge-packages]
    fn worker_command(&self, runtime: JsRuntime) -> Result<Command, JsBridgeError> {
        // Node and Bun resolve the imports of inline code from the working
        // directory. Deno's inline mode would run without its sandbox.
        let (program, inline_flags): (_, &[&str]) = match runtime {
            JsRuntime::Deno | JsRuntime::Auto => {
                let script = self.ensure_worker_script()?;
                return Ok(build_deno_command(&self.inner.config, &script));
            }
            JsRuntime::Bun => ("bun", &["-e"]),
            JsRuntime::Node => ("node", &["--input-type=module", "-e"]),
        };
        let mut cmd = Command::new(program);
        cmd.args(inline_flags).arg(BRIDGE_WORKER_JS);
        Ok(cmd)
    }

    async fn ensure_worker(&self) -> Result<Arc<ActiveWorker>, JsBridgeError> {
        let mut guard = self.inner.worker.lock().await;
        if let Some(ref active) = *guard
            && active.alive.load(Ordering::Acquire)
        {
            return Ok(Arc::clone(active));
        }

        let runtime =
            if self.inner.config.runtime == JsRuntime::Auto && AUTO_JS_RUNTIME.get().is_none() {
                drop(guard);
                let resolved = resolve_js_runtime_async(JsRuntime::Auto).await?;
                guard = self.inner.worker.lock().await;
                if let Some(ref active) = *guard
                    && active.alive.load(Ordering::Acquire)
                {
                    return Ok(Arc::clone(active));
                }
                resolved
            } else {
                resolve_js_runtime_async(self.inner.config.runtime).await?
            };
        let runtime = check_sandbox_runtime(&self.inner.config, runtime)?;

        if guard.is_some() {
            let prev_restarts = self.inner.restarts.fetch_add(1, Ordering::AcqRel);
            if prev_restarts >= self.inner.config.max_restarts {
                return Err(JsBridgeError::WorkerExited);
            }
        }

        let mut cmd = self.worker_command(runtime)?;
        cmd.current_dir(&self.inner.config.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(JsBridgeError::Spawn)?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| JsBridgeError::Io(io::Error::other("missing child stdin")))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| JsBridgeError::Io(io::Error::other("missing child stdout")))?;
        let stderr = child.stderr.take();

        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let alive = Arc::new(AtomicBool::new(true));

        let reader_pending = Arc::clone(&pending);
        let reader_alive = Arc::clone(&alive);
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if line.trim().is_empty() {
                    continue;
                }
                match serde_json::from_str::<BridgeResponse>(&line) {
                    Ok(resp) => {
                        let tx = lock_unpoisoned(&reader_pending).remove(&resp.id);
                        if let Some(tx) = tx {
                            let payload = if resp.ok {
                                Ok(resp.result)
                            } else {
                                Err(JsBridgeError::Remote(
                                    resp.error.unwrap_or_else(|| "unknown JS error".to_owned()),
                                ))
                            };
                            let _ = tx.send(payload);
                        }
                    }
                    Err(err) => {
                        tracing::warn!(target: "frosh::js_bridge", "non-JSON worker stdout: {err}");
                    }
                }
            }
            reader_alive.store(false, Ordering::Release);
            let mut map = lock_unpoisoned(&reader_pending);
            for (_, tx) in map.drain() {
                let _ = tx.send(Err(JsBridgeError::WorkerExited));
            }
        });

        if let Some(stderr) = stderr {
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::debug!(target: "frosh::js_bridge", "{line}");
                }
            });
        }

        let active = Arc::new(ActiveWorker {
            stdin: Arc::new(AsyncMutex::new(stdin)),
            pending,
            alive,
            _child: AsyncMutex::new(child),
        });
        *guard = Some(Arc::clone(&active));
        Ok(active)
    }

    async fn send_request(&self, mut req: BridgeRequest<'_>) -> Result<Value, JsBridgeError> {
        let worker = self.ensure_worker().await?;
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        req.id = id;

        let mut frame = serde_json::to_string(&req).map_err(JsBridgeError::Deserialize)?;
        frame.push('\n');

        let (tx, rx) = oneshot::channel();
        lock_unpoisoned(&worker.pending).insert(id, tx);

        {
            let mut stdin = worker.stdin.lock().await;
            if let Err(err) = stdin.write_all(frame.as_bytes()).await {
                lock_unpoisoned(&worker.pending).remove(&id);
                worker.alive.store(false, Ordering::Release);
                return Err(JsBridgeError::Io(err));
            }
            if let Err(err) = stdin.flush().await {
                lock_unpoisoned(&worker.pending).remove(&id);
                worker.alive.store(false, Ordering::Release);
                return Err(JsBridgeError::Io(err));
            }
        }

        let timeout = self.inner.config.call_timeout;
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(JsBridgeError::WorkerExited),
            Err(_) => {
                lock_unpoisoned(&worker.pending).remove(&id);
                Err(JsBridgeError::Timeout(timeout))
            }
        }
    }

    // [spec:frosh:req:islands.js-server-bridge]
    pub async fn call<T: DeserializeOwned>(
        &self,
        module: &str,
        export: &str,
        args: Value,
    ) -> Result<T, JsBridgeError> {
        let raw = self
            .send_request(BridgeRequest {
                id: 0,
                op: "call",
                module,
                export: Some(export),
                args: Some(&args),
                props: None,
                framework: None,
            })
            .await?;
        serde_json::from_value(raw).map_err(JsBridgeError::Deserialize)
    }

    // [spec:frosh:req:islands.js-server-bridge]
    pub async fn get<T: DeserializeOwned>(
        &self,
        module: &str,
        export: &str,
    ) -> Result<T, JsBridgeError> {
        let raw = self
            .send_request(BridgeRequest {
                id: 0,
                op: "get",
                module,
                export: Some(export),
                args: None,
                props: None,
                framework: None,
            })
            .await?;
        serde_json::from_value(raw).map_err(JsBridgeError::Deserialize)
    }

    // [spec:frosh:req:islands.js-server-bridge]
    pub async fn render_island(
        &self,
        module: &str,
        export: Option<&str>,
        props: &Value,
        framework: JsRenderFramework,
    ) -> Result<String, JsBridgeError> {
        let raw = self
            .send_request(BridgeRequest {
                id: 0,
                op: "render",
                module,
                export,
                args: None,
                props: Some(props),
                framework: Some(framework.as_str()),
            })
            .await?;
        serde_json::from_value(raw).map_err(JsBridgeError::Deserialize)
    }

    pub async fn ping(&self) -> Result<bool, JsBridgeError> {
        let _: Value = self
            .send_request(BridgeRequest {
                id: 0,
                op: "ping",
                module: "",
                export: None,
                args: None,
                props: None,
                framework: None,
            })
            .await?;
        Ok(true)
    }
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use serde_json::json;

    use super::{JsBridge, JsBridgeConfig, JsBridgeError, JsRenderFramework, JsRuntime};

    // [spec:frosh:req:islands.js-server-bridge/test]
    #[tokio::test]
    async fn js_bridge_rpc_render_timeout_and_restart() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("frosh-js-bridge-test-{unique}"));
        fs::create_dir_all(&dir).unwrap();
        let mod_path = dir.join("fixture.mjs");
        fs::write(
            &mod_path,
            r#"
import * as process from "node:process";
export const VERSION = "1.2.3";
export async function add(a, b) {
  console.log("noisy log should go to stderr");
  await new Promise((r) => setTimeout(r, 15));
  return a + b;
}
export function renderBox(props) {
  return `<div class="box">${props.label}</div>`;
}
export async function slow() {
  await new Promise((r) => setTimeout(r, 5000));
  return "late";
}
export function crash() {
  process.exit(1);
}
"#,
        )
        .unwrap();

        let bridge = JsBridge::new(
            JsBridgeConfig::for_project(&dir)
                .call_timeout(Duration::from_millis(800))
                .max_restarts(2),
        );

        let render_props = json!({ "label": "Hello" });
        let (sum_a, sum_b, version, html) = tokio::join!(
            bridge.call::<i32>("./fixture.mjs", "add", json!([20, 22])),
            bridge.call::<i32>("./fixture.mjs", "add", json!([100, 5])),
            bridge.get::<String>("./fixture.mjs", "VERSION"),
            bridge.render_island(
                "./fixture.mjs",
                Some("renderBox"),
                &render_props,
                JsRenderFramework::Vanilla,
            ),
        );

        assert_eq!(sum_a.unwrap(), 42);
        assert_eq!(sum_b.unwrap(), 105);
        assert_eq!(version.unwrap(), "1.2.3");
        assert_eq!(html.unwrap(), "<div class=\"box\">Hello</div>");

        let timed_out = bridge
            .call::<String>("./fixture.mjs", "slow", json!([]))
            .await;
        assert!(matches!(timed_out, Err(JsBridgeError::Timeout(_))));

        let crashed = bridge
            .call::<String>("./fixture.mjs", "crash", json!([]))
            .await;
        assert!(matches!(crashed, Err(JsBridgeError::WorkerExited)));

        // Worker restarts automatically on the next call.
        let recovered: i32 = bridge
            .call("./fixture.mjs", "add", json!([7, 8]))
            .await
            .unwrap();
        assert_eq!(recovered, 15);

        let _ = fs::remove_dir_all(&dir);
    }

    // [spec:frosh:req:islands.js-bridge-packages/test]
    #[tokio::test]
    async fn js_bridge_resolves_hoisted_project_packages() -> Result<(), String> {
        struct Report {
            rendered: Vec<(JsRuntime, Result<String, String>)>,
            outside_read: Option<Result<String, String>>,
            packages_survive_drop: bool,
        }

        fn write_package(root: &Path, name: &str, esm: &str) {
            let dir = root.join("node_modules").join(name);
            fs::create_dir_all(&dir).unwrap();
            let manifest = json!({
                "name": name,
                "version": "1.0.0",
                "exports": { "import": "./esm.mjs", "require": "./cjs.cjs" },
            });
            fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
            fs::write(dir.join("esm.mjs"), esm).unwrap();
            fs::write(dir.join("cjs.cjs"), "throw new Error('CommonJS copy');").unwrap();
        }

        async fn produce() -> Report {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let root = std::env::temp_dir().join(format!("frosh-js-packages-test-{unique}"));
            let project = root.join("app");
            fs::create_dir_all(&project).unwrap();
            write_package(
                &root,
                "preact",
                "export const shared = {}; export const h = (type, props) => ({ type, props });",
            );
            write_package(
                &root,
                "preact-render-to-string",
                "import { shared } from 'preact'; export const renderToString = (node) => { \
                 shared.renderer = 'one copy'; return node.type(node.props); };",
            );
            let dependencies = json!({ "preact": "1.0.0", "preact-render-to-string": "1.0.0" });
            let manifest = json!({ "type": "module", "dependencies": dependencies });
            fs::write(project.join("package.json"), manifest.to_string()).unwrap();
            fs::write(
                project.join("Card.mjs"),
                "import { shared } from 'preact'; \
                 export default (props) => `${shared.renderer}:${props.n}`;",
            )
            .unwrap();
            fs::write(root.join("secret.txt"), "secret").unwrap();
            fs::write(
                project.join("escape.mjs"),
                "import { readFileSync } from 'node:fs'; \
                 export const read = () => readFileSync('../secret.txt', 'utf8');",
            )
            .unwrap();

            let mut rendered = Vec::new();
            let mut outside_read = None;
            for (runtime, binary) in [
                (JsRuntime::Deno, "deno"),
                (JsRuntime::Bun, "bun"),
                (JsRuntime::Node, "node"),
            ] {
                if !super::runtime_binary_exists(binary) {
                    continue;
                }
                let bridge = JsBridge::new(JsBridgeConfig::for_project(&project).runtime(runtime));
                let html = bridge
                    .render_island(
                        "./Card.mjs",
                        None,
                        &json!({ "n": 7 }),
                        JsRenderFramework::Preact,
                    )
                    .await;
                rendered.push((runtime, html.map_err(|err| err.to_string())));
                if runtime == JsRuntime::Deno {
                    let read = bridge.call("./escape.mjs", "read", json!([])).await;
                    outside_read = Some(read.map_err(|err| err.to_string()));
                }
            }
            let packages_survive_drop = root.join("node_modules/preact/esm.mjs").is_file();
            let _ = fs::remove_dir_all(&root);
            Report {
                rendered,
                outside_read,
                packages_survive_drop,
            }
        }

        fn assert_report(
            Report {
                rendered,
                outside_read,
                packages_survive_drop,
            }: Report,
        ) -> Result<(), String> {
            if rendered.is_empty() {
                return Err("no JS runtime on PATH to test with".to_owned());
            }
            for (runtime, html) in rendered {
                if html.as_deref() != Ok("one copy:7") {
                    return Err(format!("{runtime:?} rendered {html:?}"));
                }
            }
            if let Some(Ok(contents)) = outside_read {
                return Err(format!("the Deno sandbox let a module read {contents:?}"));
            }
            if !packages_survive_drop {
                return Err("dropping the bridge deleted the project's packages".to_owned());
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    #[test]
    fn js_bridge_recovers_poisoned_mutex() -> Result<(), String> {
        struct Report {
            ping_ok: bool,
        }

        fn produce() -> Report {
            let bridge = JsBridge::new(
                JsBridgeConfig::for_project(std::env::temp_dir())
                    .call_timeout(Duration::from_secs(5)),
            );
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _guard = bridge.inner.worker_script.lock().unwrap();
                panic!("poison worker_script mutex");
            }));
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let ping_ok = rt.block_on(async { bridge.ping().await.unwrap_or(false) });
            Report { ping_ok }
        }

        fn assert_report(Report { ping_ok }: Report) -> Result<(), String> {
            if !ping_ok {
                return Err("js bridge ping should succeed after mutex poison".to_owned());
            }
            Ok(())
        }

        assert_report(produce())
    }

    #[test]
    fn js_bridge_hardens_temp_dir_sandbox_and_specifiers() -> Result<(), String> {
        struct Report {
            sandbox_blocks_bun_fallback: bool,
            sandbox_allows_deno: bool,
            private_dir_mode_ok: bool,
            cleaned_on_drop: bool,
            data_url_blocked: bool,
            traversal_blocked: bool,
            proto_export_blocked: bool,
        }

        fn produce() -> Report {
            let sandboxed_cfg =
                JsBridgeConfig::for_project(std::env::temp_dir()).allow_net(["api.example"]);
            let sandbox_blocks_bun_fallback =
                super::check_sandbox_runtime(&sandboxed_cfg, super::JsRuntime::Bun).is_err();
            let sandbox_allows_deno =
                super::check_sandbox_runtime(&sandboxed_cfg, super::JsRuntime::Deno).is_ok();

            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!("frosh-js-sec-test-{unique}"));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("fixture.mjs"), "export const ok = 1;\n").unwrap();

            let bridge = JsBridge::new(
                JsBridgeConfig::for_project(&dir).call_timeout(Duration::from_secs(5)),
            );
            let script_path = bridge.ensure_worker_script().unwrap();
            let script_parent = script_path.parent().unwrap().to_path_buf();
            #[cfg(unix)]
            let private_dir_mode_ok = {
                use std::os::unix::fs::PermissionsExt;
                fs::metadata(&script_parent)
                    .map(|m| (m.permissions().mode() & 0o777) == 0o700)
                    .unwrap_or(false)
            };
            #[cfg(not(unix))]
            let private_dir_mode_ok = script_parent.is_dir();

            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let (data_url_blocked, traversal_blocked, proto_export_blocked) = rt.block_on(async {
                let _ = bridge.ping().await;
                let data_err = bridge
                    .call::<i32>(
                        "data:text/javascript,export function x(){return 1;}",
                        "x",
                        json!([]),
                    )
                    .await;
                let trav_err = bridge.call::<i32>("../escape.mjs", "x", json!([])).await;
                let proto_err = bridge
                    .get::<serde_json::Value>("./fixture.mjs", "constructor")
                    .await;
                (
                    matches!(data_err, Err(JsBridgeError::Remote(_))),
                    matches!(trav_err, Err(JsBridgeError::Remote(_))),
                    matches!(proto_err, Err(JsBridgeError::Remote(_))),
                )
            });

            drop(bridge);
            let cleaned_on_drop = !script_parent.exists();
            let _ = fs::remove_dir_all(&dir);

            Report {
                sandbox_blocks_bun_fallback,
                sandbox_allows_deno,
                private_dir_mode_ok,
                cleaned_on_drop,
                data_url_blocked,
                traversal_blocked,
                proto_export_blocked,
            }
        }

        fn assert_report(
            Report {
                sandbox_blocks_bun_fallback,
                sandbox_allows_deno,
                private_dir_mode_ok,
                cleaned_on_drop,
                data_url_blocked,
                traversal_blocked,
                proto_export_blocked,
            }: Report,
        ) -> Result<(), String> {
            if !sandbox_blocks_bun_fallback || !sandbox_allows_deno {
                return Err("sandbox runtime check did not enforce Deno".to_owned());
            }
            if !private_dir_mode_ok {
                return Err("worker script parent dir must have 0700 permissions".to_owned());
            }
            if !cleaned_on_drop {
                return Err("worker script private dir must be removed on drop".to_owned());
            }
            if !data_url_blocked {
                return Err("data: URL module specifier must be rejected".to_owned());
            }
            if !traversal_blocked {
                return Err("relative traversal outside project root must be rejected".to_owned());
            }
            if !proto_export_blocked {
                return Err("prototype property export lookup must be rejected".to_owned());
            }
            Ok(())
        }

        assert_report(produce())
    }
}
