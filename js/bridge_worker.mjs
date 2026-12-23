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
  if (typeof spec !== "string" || !spec) {
    throw new Error("Empty module specifier");
  }
  const lower = spec.toLowerCase();
  if (
    lower.startsWith("data:") ||
    lower.startsWith("file:") ||
    lower.startsWith("http://") ||
    lower.startsWith("https://")
  ) {
    throw new Error(`Disallowed module scheme in JsBridge specifier '${spec}'`);
  }
  if (lower.startsWith("jsr:") || lower.startsWith("npm:") || lower.startsWith("node:")) {
    return spec;
  }
  if (spec.startsWith(".") || spec.startsWith("/") || /^[A-Za-z]:[\\/]/.test(spec)) {
    const root = path.resolve(process.cwd());
    const resolved = path.resolve(root, spec);
    const rel = path.relative(root, resolved);
    if (rel.startsWith("..") || path.isAbsolute(rel)) {
      throw new Error(`Module specifier '${spec}' escapes project root`);
    }
    return pathToFileURL(resolved).href;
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

function getOwnExport(mod, key) {
  return mod && typeof key === "string" && Object.hasOwn(mod, key) ? mod[key] : undefined;
}

async function renderComponent(mod, exportName, props, framework) {
  const key = exportName || "default";
  const Comp = getOwnExport(mod, key) ?? getOwnExport(mod, "default");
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
    if (op === "ping") {
      writeFrame({ id, ok: true, result: true });
    } else if (op === "resolve") {
      writeFrame({ id, ok: true, result: import.meta.resolve(resolveSpecifier(req.module)) });
    } else if (op === "call") {
      const mod = await loadModule(req.module);
      const fn = getOwnExport(mod, req.export);
      if (typeof fn !== "function") {
        throw new Error(`Export '${req.export}' in '${req.module}' is not a function`);
      }
      const args = Array.isArray(req.args) ? req.args : [req.args];
      const result = await fn(...args);
      writeFrame({ id, ok: true, result: result === undefined ? null : result });
    } else if (op === "get") {
      const mod = await loadModule(req.module);
      if (!mod || typeof req.export !== "string" || !Object.hasOwn(mod, req.export)) {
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
