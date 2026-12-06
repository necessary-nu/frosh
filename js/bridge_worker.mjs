import * as path from "node:path";
import * as process from "node:process";
import * as readline from "node:readline";
import { pathToFileURL } from "node:url";

const writeFrame = (obj) => {
  process.stdout.write(`${JSON.stringify(obj)}\n`);
};

const forwardToStderr = (...args) => {
  process.stderr.write(`${args.map((a) => (typeof a === "string" ? a : JSON.stringify(a))).join(" ")}\n`);
};

console.log = forwardToStderr;
console.info = forwardToStderr;
console.debug = forwardToStderr;

const moduleCache = new Map();

function resolveSpecifier(spec) {
  if (
    spec.startsWith("jsr:") ||
    spec.startsWith("npm:") ||
    spec.startsWith("http://") ||
    spec.startsWith("https://") ||
    spec.startsWith("file://") ||
    spec.startsWith("data:") ||
    spec.startsWith("node:")
  ) {
    return spec;
  }
  if (spec.startsWith(".") || spec.startsWith("/") || /^[A-Za-z]:[\\/]/.test(spec)) {
    return pathToFileURL(path.resolve(process.cwd(), spec)).href;
  }
  return spec;
}

async function loadModule(spec) {
  const resolved = resolveSpecifier(spec);
  if (!moduleCache.has(resolved)) {
    moduleCache.set(resolved, import(resolved));
  }
  try {
    return await moduleCache.get(resolved);
  } catch (err) {
    moduleCache.delete(resolved);
    throw err;
  }
}

async function renderComponent(mod, exportName, props, framework) {
  const key = exportName || "default";
  const Comp = mod[key] ?? mod.default;
  if (typeof Comp !== "function") {
    throw new Error(`Export '${key}' is not a function`);
  }
  if (framework === "vanilla") {
    const out = await Comp(props || {});
    return String(out ?? "");
  }
  if (framework === "react") {
    const ReactMod = await loadModule("react");
    const React = ReactMod.default || ReactMod;
    const { renderToString } = await loadModule("react-dom/server");
    return renderToString(React.createElement(Comp, props || {}));
  }
  const { h } = await loadModule("preact");
  const { renderToString } = await loadModule("preact-render-to-string");
  return renderToString(h(Comp, props || {}));
}

async function handleRequest(req) {
  const { id, op } = req;
  try {
    if (op === "call") {
      const mod = await loadModule(req.module);
      const fn = mod[req.export];
      if (typeof fn !== "function") {
        throw new Error(`Export '${req.export}' in '${req.module}' is not a function`);
      }
      const args = Array.isArray(req.args) ? req.args : [req.args];
      const result = await fn(...args);
      writeFrame({ id, ok: true, result: result === undefined ? null : result });
    } else if (op === "get") {
      const mod = await loadModule(req.module);
      if (!(req.export in mod)) {
        throw new Error(`Export '${req.export}' not found in '${req.module}'`);
      }
      const result = mod[req.export];
      writeFrame({ id, ok: true, result: result === undefined ? null : result });
    } else if (op === "render") {
      const mod = await loadModule(req.module);
      const html = await renderComponent(mod, req.export, req.props, req.framework || "preact");
      writeFrame({ id, ok: true, result: html });
    } else {
      throw new Error(`Unknown JsBridge op '${op}'`);
    }
  } catch (err) {
    const message = err && err.stack ? String(err.stack) : String(err);
    writeFrame({ id, ok: false, error: message });
  }
}

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on("line", (line) => {
  const trimmed = line.trim();
  if (!trimmed) return;
  let req;
  try {
    req = JSON.parse(trimmed);
  } catch (err) {
    forwardToStderr(`invalid bridge frame: ${err}`);
    return;
  }
  void handleRequest(req);
});
rl.on("close", () => {
  process.exit(0);
});
