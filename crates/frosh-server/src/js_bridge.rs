use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use frosh_core::signal_ref::remove_marks;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::process::Command;
use tokio::sync::Mutex as AsyncMutex;
use tokio::time::Instant;

mod process;

use process::WorkerProcess;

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

#[derive(Default, Serialize)]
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

/// How long a worker that let a call time out has to answer a ping.
const PING_GRACE: Duration = Duration::from_secs(2);

struct ActiveWorker {
    process: WorkerProcess,
    is_suspect: AtomicBool,
    files: Arc<WorkerFiles>,
    installs_npm_imports: bool,
    prepared_modules: Mutex<HashMap<String, Arc<AsyncMutex<bool>>>>,
}

struct JsBridgeInner {
    config: JsBridgeConfig,
    restarts: AtomicUsize,
    worker: AsyncMutex<Option<Arc<ActiveWorker>>>,
    worker_files: Mutex<Option<Arc<WorkerFiles>>>,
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
    // The worker runs in `cwd`, where a path relative to it is wrong.
    let cwd = std::path::absolute(&config.cwd).unwrap_or_else(|_| config.cwd.clone());
    for candidate in ["deno.json", "deno.jsonc"] {
        let p = cwd.join(candidate);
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

/// The private directory a worker runs from, deleted with its last user.
struct WorkerFiles {
    root: PathBuf,
    script: PathBuf,
    has_node_modules: bool,
}

impl Drop for WorkerFiles {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl WorkerFiles {
    // [spec:frosh:req:islands.js-bridge-packages+1]
    fn create(project_dir: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::symlink;
        #[cfg(windows)]
        use std::os::windows::fs::symlink_dir as symlink;

        let root = std::env::temp_dir().join(format!(
            "frosh-js-bridge-{}-{}",
            std::process::id(),
            random_hex::<8>()
        ));
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(&root)?;
        }
        #[cfg(not(unix))]
        fs::create_dir(&root)?;
        let mut files = Self {
            script: PathBuf::new(),
            has_node_modules: false,
            root,
        };
        fs::write(files.root.join("deno.json"), "{}")?;

        // Runtimes look for a package in every `node_modules` from the
        // importing file upwards, so the script's parents mirror the project's.
        let project_dir = fs::canonicalize(project_dir)?;
        let mut dir = files.root.join("project");
        fs::create_dir(&dir)?;
        let node_modules: Vec<_> = project_dir
            .ancestors()
            .map(|parent| parent.join("node_modules"))
            .filter(|path| path.is_dir())
            .collect();
        for target in node_modules.iter().rev() {
            dir.push("project");
            fs::create_dir(&dir)?;
            match symlink(target, dir.join("node_modules")) {
                Ok(()) => files.has_node_modules = true,
                Err(err) => tracing::warn!(
                    target: "frosh::js_bridge",
                    "packages in {} will not resolve: {err}",
                    target.display()
                ),
            }
        }
        let manifest = project_dir
            .ancestors()
            .map(|parent| parent.join("package.json"))
            .find(|path| path.is_file());
        if let Some(manifest) = manifest {
            fs::copy(manifest, dir.join("package.json"))?;
        }
        files.script = dir.join("worker.mjs");
        fs::write(&files.script, BRIDGE_WORKER_JS)?;
        Ok(files)
    }

    fn deno_command(&self, subcommand: &str, node_modules_dir: &str) -> Command {
        let mut cmd = Command::new("deno");
        cmd.arg(subcommand)
            .arg("-c")
            .arg(self.root.join("deno.json"))
            .arg(format!("--node-modules-dir={node_modules_dir}"));
        cmd
    }

    /// Runs a Deno command and returns its output. The command finishes even
    /// if the caller stops waiting, so a slow download serves the next call.
    async fn run_deno(self: &Arc<Self>, mut cmd: Command) -> Result<Vec<u8>, JsBridgeError> {
        cmd.env("NO_COLOR", "1").stdin(Stdio::null());
        let files = Arc::clone(self);
        let running = tokio::spawn(async move {
            let output = cmd.output().await;
            drop(files);
            output
        });
        let output = running
            .await
            .map_err(|err| JsBridgeError::Io(io::Error::other(err)))?
            .map_err(JsBridgeError::Spawn)?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(JsBridgeError::Remote(stderr.trim().to_owned()));
        }
        Ok(output.stdout)
    }

    async fn install_packages(
        self: &Arc<Self>,
        specifiers: &BTreeSet<String>,
    ) -> Result<(), JsBridgeError> {
        if !specifiers.is_empty() {
            let mut cmd = self.deno_command("cache", "auto");
            cmd.arg("--quiet").args(specifiers);
            self.run_deno(cmd).await?;
        }
        Ok(())
    }

    async fn missing_npm_imports(self: &Arc<Self>, module_url: String) -> MissingNpmImports {
        let mut missing = MissingNpmImports::default();
        if module_url.starts_with("npm:") {
            missing.required.insert(module_url);
            return missing;
        }
        if module_url.starts_with("node:") {
            return missing;
        }
        let mut cmd = self.deno_command("info", "manual");
        cmd.args(["--json", "--no-lock"]).arg(module_url);
        // Loading the module reports whatever keeps its graph from being read.
        let graph = self.run_deno(cmd).await.unwrap_or_default();
        let graph: ModuleGraph = serde_json::from_slice(&graph).unwrap_or_default();
        for import in graph.modules.into_iter().flat_map(|m| m.dependencies) {
            let unresolved = import.code.is_some_and(|code| code.error.is_some());
            if unresolved && import.specifier.starts_with("npm:") {
                if import.is_dynamic {
                    missing.dynamic.insert(import.specifier);
                } else {
                    missing.required.insert(import.specifier);
                }
            }
        }
        missing
    }
}

/// `npm:` specifiers in a module graph that no installed package satisfies.
#[derive(Default)]
struct MissingNpmImports {
    required: BTreeSet<String>,
    dynamic: BTreeSet<String>,
}

/// The parts of `deno info --json` that tell which imports do not resolve.
#[derive(Default, Deserialize)]
struct ModuleGraph {
    modules: Vec<GraphModule>,
}

#[derive(Deserialize)]
struct GraphModule {
    #[serde(default)]
    dependencies: Vec<GraphImport>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphImport {
    specifier: String,
    code: Option<GraphResolution>,
    #[serde(default)]
    is_dynamic: bool,
}

#[derive(Deserialize)]
struct GraphResolution {
    error: Option<String>,
}

/// Builds a Deno permission flag. Deno ends an entry at a comma and cannot
/// escape one, so an entry that holds a comma would grant something else.
// [spec:frosh:req:islands.js-bridge-isolation]
fn permission_flag(flag: &str, entries: &[String]) -> Result<String, JsBridgeError> {
    match entries.iter().find(|entry| entry.contains(',')) {
        Some(entry) => Err(JsBridgeError::RuntimeUnavailable(format!(
            "`{entry}` holds a comma, which Deno's {flag} cannot take"
        ))),
        None => Ok(format!("{flag}={}", entries.join(","))),
    }
}

fn build_deno_command(
    config: &JsBridgeConfig,
    files: &WorkerFiles,
) -> Result<Command, JsBridgeError> {
    let mut cmd = match detect_deno_config(config) {
        Some(project_config) => {
            let mut cmd = Command::new("deno");
            cmd.args(["run", "-c"]).arg(project_config);
            cmd
        }
        None => {
            let node_modules_dir = if files.has_node_modules {
                "manual"
            } else {
                "none"
            };
            let mut cmd = files.deno_command("run", node_modules_dir);
            cmd.arg("--no-lock");
            cmd
        }
    };
    let mut read_paths = vec![config.cwd.clone(), files.script.clone()];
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
    cmd.arg(permission_flag("--allow-read", &read_list)?);
    if !config.allow_net.is_empty() {
        cmd.arg(permission_flag("--allow-net", &config.allow_net)?);
    }
    if !config.allow_env.is_empty() {
        cmd.arg(permission_flag("--allow-env", &config.allow_env)?);
    }
    Ok(cmd)
}

impl JsBridge {
    pub fn new(config: JsBridgeConfig) -> Self {
        Self {
            inner: Arc::new(JsBridgeInner {
                config,
                restarts: AtomicUsize::new(0),
                worker: AsyncMutex::new(None),
                worker_files: Mutex::new(None),
            }),
        }
    }

    fn ensure_worker_files(&self) -> Result<Arc<WorkerFiles>, JsBridgeError> {
        let mut slot = lock_unpoisoned(&self.inner.worker_files);
        if let Some(ref existing) = *slot
            && existing.script.is_file()
        {
            return Ok(Arc::clone(existing));
        }
        let files =
            Arc::new(WorkerFiles::create(&self.inner.config.cwd).map_err(JsBridgeError::Io)?);
        *slot = Some(Arc::clone(&files));
        Ok(files)
    }

    async fn ensure_worker(&self) -> Result<Arc<ActiveWorker>, JsBridgeError> {
        let mut guard = self.inner.worker.lock().await;
        self.replace_stuck_worker(&mut guard).await;
        if let Some(ref active) = *guard
            && !active.process.is_gone()
        {
            return Ok(Arc::clone(active));
        }

        let runtime =
            if self.inner.config.runtime == JsRuntime::Auto && AUTO_JS_RUNTIME.get().is_none() {
                drop(guard);
                let resolved = resolve_js_runtime_async(JsRuntime::Auto).await?;
                guard = self.inner.worker.lock().await;
                if let Some(ref active) = *guard
                    && !active.process.is_gone()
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

        let files = self.ensure_worker_files()?;
        let mut cmd = match runtime {
            JsRuntime::Deno | JsRuntime::Auto => build_deno_command(&self.inner.config, &files)?,
            JsRuntime::Bun => Command::new("bun"),
            JsRuntime::Node => Command::new("node"),
        };
        cmd.arg(&files.script).current_dir(&self.inner.config.cwd);

        let active = Arc::new(ActiveWorker {
            process: WorkerProcess::spawn(cmd)?,
            is_suspect: AtomicBool::new(false),
            installs_npm_imports: runtime == JsRuntime::Deno
                && files.has_node_modules
                && detect_deno_config(&self.inner.config).is_none(),
            files,
            prepared_modules: Mutex::default(),
        });
        *guard = Some(Arc::clone(&active));
        Ok(active)
    }

    /// Replaces a worker that let a call time out, unless it answers a ping. A
    /// call may be slow in a healthy worker, whose other calls carry on.
    // [spec:frosh:req:islands.js-bridge-isolation]
    async fn replace_stuck_worker(&self, slot: &mut Option<Arc<ActiveWorker>>) {
        let Some(worker) = slot.clone() else { return };
        if !worker.is_suspect.load(Ordering::Acquire) {
            return;
        }
        let ping = BridgeRequest {
            op: "ping",
            ..BridgeRequest::default()
        };
        let deadline = Instant::now() + PING_GRACE;
        let answer = worker.process.exchange(ping, deadline, PING_GRACE).await;
        if matches!(answer, Err(JsBridgeError::Timeout(_))) {
            tracing::warn!(target: "frosh::js_bridge", "the JS worker is stuck and is replaced");
            worker.process.stop();
            *slot = None;
        } else {
            worker.is_suspect.store(false, Ordering::Release);
        }
    }

    async fn send_request(&self, req: BridgeRequest<'_>) -> Result<Value, JsBridgeError> {
        let worker = self.ensure_worker().await?;
        let deadline = Instant::now() + self.inner.config.call_timeout;
        let reply = self.deliver(&worker, req, deadline).await;
        match reply {
            Err(JsBridgeError::Timeout(_)) => {
                worker.is_suspect.store(true, Ordering::Release);
                // A stuck worker keeps a core busy, whether or not another
                // call comes to replace it.
                let bridge = self.clone();
                tokio::spawn(async move {
                    let mut slot = bridge.inner.worker.lock().await;
                    bridge.replace_stuck_worker(&mut slot).await;
                });
            }
            Err(JsBridgeError::WorkerExited) => {}
            _ => self.inner.restarts.store(0, Ordering::Release),
        }
        reply
    }

    async fn deliver(
        &self,
        worker: &ActiveWorker,
        req: BridgeRequest<'_>,
        deadline: Instant,
    ) -> Result<Value, JsBridgeError> {
        if worker.installs_npm_imports && !req.module.is_empty() {
            self.install_npm_imports(worker, req.module, deadline)
                .await?;
        }
        let timeout = self.inner.config.call_timeout;
        worker.process.exchange(req, deadline, timeout).await
    }

    /// Installs the `npm:` specifiers a module imports that the project lacks.
    ///
    /// Deno takes npm packages either from the project's `node_modules` or from
    /// its own cache, never from both, so the packages only a specifier names go
    /// beside the worker. They have to be there before the module first loads:
    /// a failed load is final until the worker restarts.
    async fn install_npm_imports(
        &self,
        worker: &ActiveWorker,
        module: &str,
        deadline: Instant,
    ) -> Result<(), JsBridgeError> {
        let timeout = self.inner.config.call_timeout;
        let prepared = Arc::clone(
            lock_unpoisoned(&worker.prepared_modules)
                .entry(module.to_owned())
                .or_default(),
        );
        let install = async {
            let mut prepared = prepared.lock().await;
            if *prepared {
                return Ok(());
            }
            let resolve = BridgeRequest {
                op: "resolve",
                module,
                ..BridgeRequest::default()
            };
            let resolved = worker.process.exchange(resolve, deadline, timeout).await;
            let Ok(Value::String(url)) = resolved else {
                return Ok(());
            };
            let missing = worker.files.missing_npm_imports(url).await;
            worker.files.install_packages(&missing.required).await?;
            // The code that imports these may never run, so neither a failure
            // nor a slow registry may cost the caller its whole call.
            let installing = worker.files.install_packages(&missing.dynamic);
            match tokio::time::timeout_at(deadline - timeout / 2, installing).await {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    tracing::warn!(target: "frosh::js_bridge", "dynamic imports of {module}: {err}");
                }
                Err(_) => {
                    tracing::warn!(target: "frosh::js_bridge", "dynamic imports of {module}: still installing");
                }
            }
            *prepared = true;
            Ok(())
        };
        tokio::time::timeout_at(deadline, install)
            .await
            .unwrap_or(Err(JsBridgeError::Timeout(timeout)))
    }

    // [spec:frosh:req:islands.js-server-bridge]
    pub async fn call<T: DeserializeOwned>(
        &self,
        module: &str,
        export: &str,
        mut args: Value,
    ) -> Result<T, JsBridgeError> {
        remove_marks(&mut args);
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
        let mut props = props.clone();
        remove_marks(&mut props);
        let raw = self
            .send_request(BridgeRequest {
                id: 0,
                op: "render",
                module,
                export,
                args: None,
                props: Some(&props),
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

fn random_hex<const BYTES: usize>() -> String {
    let mut bytes = [0u8; BYTES];
    let _ = getrandom::fill(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod isolation_tests;

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write;
    use std::path::{Component, Path, PathBuf};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use serde_json::json;

    use super::{JsBridge, JsBridgeConfig, JsBridgeError, JsRenderFramework, JsRuntime};

    pub(super) const RUNTIMES: [(JsRuntime, &str); 3] = [
        (JsRuntime::Deno, "deno"),
        (JsRuntime::Bun, "bun"),
        (JsRuntime::Node, "node"),
    ];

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

    pub(super) fn write_package(root: &Path, name: &str, esm: &str) {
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

    pub(super) fn temp_project_root(label: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("frosh-js-{label}-test-{unique}"));
        fs::create_dir_all(&root).unwrap();
        root
    }

    // [spec:frosh:req:islands.signal-references+1/test]
    #[tokio::test]
    async fn the_js_worker_never_sees_signal_marks() -> Result<(), String> {
        struct Report {
            called: String,
            rendered: String,
        }

        async fn produce() -> Report {
            let dir = temp_project_root("marks");
            fs::write(
                dir.join("fixture.mjs"),
                "export const show = (props) => JSON.stringify(props);",
            )
            .unwrap();
            let bridge = JsBridge::new(JsBridgeConfig::for_project(&dir));
            let props =
                json!({ "user": frosh_core::IslandSignal::named("user", "ada".to_owned()) });
            let called = bridge
                .call("./fixture.mjs", "show", json!([props]))
                .await
                .unwrap();
            let vanilla = JsRenderFramework::Vanilla;
            let rendered = bridge
                .render_island("./fixture.mjs", Some("show"), &props, vanilla)
                .await
                .unwrap();
            let _ = fs::remove_dir_all(&dir);
            Report { called, rendered }
        }

        fn assert_report(Report { called, rendered }: Report) -> Result<(), String> {
            let expected = r#"{"user":{"$frosh_signal":"user","initial":"ada"}}"#;
            for output in [called, rendered] {
                if output != expected {
                    return Err(format!("expected {expected}, got {output}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:islands.js-bridge-packages+1/test]
    #[tokio::test]
    async fn js_bridge_resolves_hoisted_project_packages() -> Result<(), String> {
        struct Report {
            rendered: Vec<(JsRuntime, Result<String, String>)>,
            outside_read: Option<Result<String, String>>,
            packages_survive_drop: bool,
        }

        async fn produce() -> Report {
            let root = temp_project_root("packages");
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
            write_package(&project, "badge", "export const badge = 'nested';");
            let dependencies =
                json!({ "badge": "1.0.0", "preact": "1.0.0", "preact-render-to-string": "1.0.0" });
            let manifest = json!({ "type": "module", "dependencies": dependencies });
            fs::write(project.join("package.json"), manifest.to_string()).unwrap();
            fs::write(
                project.join("Card.mjs"),
                "import { badge } from 'badge'; import { shared } from 'preact'; \
                 export default (props) => `${shared.renderer}:${badge}:${props.n}`;",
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
            for (runtime, binary) in RUNTIMES {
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
            let packages_survive_drop = root.join("node_modules/preact/esm.mjs").is_file()
                && project.join("node_modules/badge/esm.mjs").is_file();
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
                if html.as_deref() != Ok("one copy:nested:7") {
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

    #[tokio::test]
    async fn js_bridge_finds_deno_config_through_relative_path() -> Result<(), String> {
        struct Report {
            mapped: Option<Result<String, String>>,
        }

        async fn produce() -> Report {
            if !super::runtime_binary_exists("deno") {
                return Report { mapped: None };
            }
            let root = temp_project_root("relative");
            let import_map = json!({ "imports": { "mapped": "./mapped.mjs" } });
            fs::write(root.join("deno.json"), import_map.to_string()).unwrap();
            fs::write(root.join("mapped.mjs"), "export const value = 'mapped';").unwrap();
            fs::write(root.join("entry.mjs"), "export { value } from 'mapped';").unwrap();

            let names = |path: PathBuf| -> Vec<_> {
                path.components()
                    .filter(|part| matches!(part, Component::Normal(_)))
                    .map(|part| part.as_os_str().to_owned())
                    .collect()
            };
            let mut relative = PathBuf::new();
            for _ in names(std::env::current_dir().unwrap()) {
                relative.push("..");
            }
            relative.extend(names(fs::canonicalize(&root).unwrap()));

            let bridge =
                JsBridge::new(JsBridgeConfig::for_project(relative).runtime(JsRuntime::Deno));
            let mapped = bridge.get("./entry.mjs", "value").await;
            let _ = fs::remove_dir_all(&root);
            Report {
                mapped: Some(mapped.map_err(|err| err.to_string())),
            }
        }

        fn assert_report(Report { mapped }: Report) -> Result<(), String> {
            match mapped {
                None => Ok(()),
                Some(Ok(value)) if value == "mapped" => Ok(()),
                Some(other) => Err(format!("the import map did not apply: {other:?}")),
            }
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:islands.js-bridge-packages+1/test]
    #[tokio::test]
    async fn js_bridge_modules_start_threads_and_processes() -> Result<(), String> {
        struct Report {
            started: Vec<(JsRuntime, &'static str, Result<String, String>)>,
        }

        async fn produce() -> Report {
            let root = temp_project_root("children");
            fs::write(
                root.join("child.mjs"),
                "import { parentPort } from 'node:worker_threads'; \
                 if (parentPort) parentPort.postMessage('started'); \
                 else process.send('started', () => process.exit(0));",
            )
            .unwrap();
            fs::write(
                root.join("spawn.mjs"),
                r#"
import { fork } from "node:child_process";
import { fileURLToPath } from "node:url";
import { Worker } from "node:worker_threads";
const child = fileURLToPath(new URL("./child.mjs", import.meta.url));
const started = (handle) => new Promise((resolve, reject) => {
  handle.on("message", resolve);
  handle.on("error", reject);
  handle.on("exit", (code) => reject(new Error(`exited with ${code}`)));
});
export const thread = () => started(new Worker(child));
export const process = () => started(fork(child, { silent: true }));
"#,
            )
            .unwrap();

            let mut started = Vec::new();
            for (runtime, binary) in RUNTIMES {
                if !super::runtime_binary_exists(binary) {
                    continue;
                }
                let bridge = JsBridge::new(JsBridgeConfig::for_project(&root).runtime(runtime));
                // The Deno sandbox grants no `--allow-run`.
                let kinds: &[_] = match runtime {
                    JsRuntime::Deno => &["thread"],
                    _ => &["thread", "process"],
                };
                for kind in kinds {
                    let result = bridge.call("./spawn.mjs", kind, json!([])).await;
                    started.push((runtime, *kind, result.map_err(|err| err.to_string())));
                }
            }
            let _ = fs::remove_dir_all(&root);
            Report { started }
        }

        fn assert_report(Report { started }: Report) -> Result<(), String> {
            for (runtime, kind, result) in started {
                if result.as_deref() != Ok("started") {
                    return Err(format!("{runtime:?} {kind}: {result:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    const REGISTRY_RESULTS: &str = "FROSH_TEST_REGISTRY_RESULTS";

    /// Serves the npm package `frosh-unlisted` until the test process ends.
    fn serve_npm_registry(root: &Path) -> String {
        let package = root.join("package");
        fs::create_dir_all(&package).unwrap();
        let manifest = json!({ "name": "frosh-unlisted", "version": "1.0.0", "main": "i.mjs" });
        fs::write(package.join("package.json"), manifest.to_string()).unwrap();
        fs::write(package.join("i.mjs"), "export default 'registry';").unwrap();
        let tarball = root.join("package.tgz");
        let packed = std::process::Command::new("tar")
            .arg("-czf")
            .arg(&tarball)
            .arg("-C")
            .arg(root)
            .arg("package")
            .status()
            .unwrap();
        assert!(packed.success());
        let tarball = fs::read(&tarball).unwrap();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let packument = json!({
            "name": "frosh-unlisted",
            "dist-tags": { "latest": "1.0.0" },
            "versions": { "1.0.0": {
                "name": "frosh-unlisted",
                "version": "1.0.0",
                "dist": { "tarball": format!("{url}package.tgz") },
            } },
        })
        .to_string()
        .into_bytes();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut request = String::new();
                let _ = std::io::BufRead::read_line(
                    &mut std::io::BufReader::new(&stream),
                    &mut request,
                );
                let (status, body): (_, &[u8]) = match request.split(' ').nth(1) {
                    Some("/frosh-unlisted") => ("200 OK", &packument),
                    Some("/package.tgz") => ("200 OK", &tarball),
                    _ => ("404 Not Found", b""),
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body);
            }
        });
        url
    }

    // [spec:frosh:req:islands.js-bridge-packages+1/test]
    #[tokio::test]
    async fn js_bridge_installs_npm_specifiers_projects_omit() -> Result<(), String> {
        type Values = Vec<(String, Result<String, String>)>;

        struct Report {
            values: Option<Values>,
        }

        // Deno takes its registry and its cache from the environment, so the
        // bridge runs in a second copy of this test that has its own.
        async fn produce() -> Report {
            if !super::runtime_binary_exists("deno") {
                return Report { values: None };
            }
            if let Some(results) = std::env::var_os(REGISTRY_RESULTS) {
                let results = PathBuf::from(results);
                let values = call_modules(results.parent().unwrap()).await;
                fs::write(&results, serde_json::to_vec(&values).unwrap()).unwrap();
                return Report {
                    values: Some(values),
                };
            }
            let root = temp_project_root("npm-specifiers");
            let results = root.join("results.json");
            let output = tokio::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "--test-threads=1"])
                .arg("js_bridge::tests::js_bridge_installs_npm_specifiers_projects_omit")
                .env(REGISTRY_RESULTS, &results)
                .env("NPM_CONFIG_REGISTRY", serve_npm_registry(&root))
                .env("DENO_DIR", root.join("deno-dir"))
                .output()
                .await
                .unwrap();
            let values = fs::read(&results)
                .ok()
                .and_then(|json| serde_json::from_slice(&json).ok())
                .unwrap_or_else(|| {
                    let output = String::from_utf8_lossy(&output.stdout).into_owned();
                    vec![("the second copy of this test".to_owned(), Err(output))]
                });
            let _ = fs::remove_dir_all(&root);
            Report {
                values: Some(values),
            }
        }

        async fn call_modules(root: &Path) -> Values {
            let installed = root.join("installed");
            let bare = root.join("bare");
            write_package(&installed, "greeter", "export const greet = 'project';");
            for project in [&installed, &bare] {
                fs::create_dir_all(project).unwrap();
                let manifest = json!({ "dependencies": { "greeter": "1.0.0" } });
                fs::write(project.join("package.json"), manifest.to_string()).unwrap();
                fs::write(
                    project.join("static.mjs"),
                    "import origin from 'npm:frosh-unlisted@1'; export const load = () => origin;",
                )
                .unwrap();
                fs::write(
                    project.join("dynamic.mjs"),
                    "export const load = async () => (await import('npm:frosh-unlisted@1')).default; \
                     export const unused = () => import('npm:frosh-absent@1');",
                )
                .unwrap();
            }
            fs::write(
                installed.join("mixed.mjs"),
                "import { greet } from 'greeter'; import origin from 'npm:frosh-unlisted@^1.0.0'; \
                 export const load = () => `${greet} and ${origin}`;",
            )
            .unwrap();
            fs::write(
                installed.join("absent.mjs"),
                "import 'npm:frosh-absent@1'; export const load = () => 'loaded';",
            )
            .unwrap();

            let mut values = Vec::new();
            for (label, project, modules) in [
                (
                    "installed",
                    &installed,
                    &[
                        "static.mjs",
                        "dynamic.mjs",
                        "mixed.mjs",
                        "absent.mjs",
                        "npm:frosh-unlisted",
                    ][..],
                ),
                ("bare", &bare, &["static.mjs", "dynamic.mjs"][..]),
            ] {
                let bridge =
                    JsBridge::new(JsBridgeConfig::for_project(project).runtime(JsRuntime::Deno));
                for module in modules {
                    let result = match module.strip_prefix("npm:") {
                        Some(_) => bridge.get(module, "default").await,
                        None => bridge.call(&format!("./{module}"), "load", json!([])).await,
                    };
                    values.push((
                        format!("{label} {module}"),
                        result.map_err(|err: JsBridgeError| err.to_string()),
                    ));
                }
            }
            values
        }

        fn assert_report(Report { values }: Report) -> Result<(), String> {
            let Some(values) = values else {
                return Ok(());
            };
            for (module, value) in values {
                let correct = match (module.as_str(), &value) {
                    ("installed mixed.mjs", Ok(value)) => value == "project and registry",
                    ("installed absent.mjs", Err(error)) => {
                        error.contains("'frosh-absent' does not exist")
                    }
                    (_, Ok(value)) => value == "registry",
                    _ => false,
                };
                if !correct {
                    return Err(format!("{module}: {value:?}"));
                }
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
                let _guard = bridge.inner.worker_files.lock().unwrap();
                panic!("poison worker_files mutex");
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
            let private_dir = bridge.ensure_worker_files().unwrap().root.clone();
            #[cfg(unix)]
            let private_dir_mode_ok = {
                use std::os::unix::fs::PermissionsExt;
                fs::metadata(&private_dir)
                    .map(|m| (m.permissions().mode() & 0o777) == 0o700)
                    .unwrap_or(false)
            };
            #[cfg(not(unix))]
            let private_dir_mode_ok = private_dir.is_dir();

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
            let cleaned_on_drop = !private_dir.exists();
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
