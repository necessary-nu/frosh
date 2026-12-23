import * as path from "node:path";
import * as process from "node:process";
import * as readline from "node:readline";
import { pathToFileURL } from "node:url";

// Modules share stdout with the replies, so these are taken before any loads.
const { stringify } = JSON;
const write = process.stdout.write.bind(process.stdout);
let mark;

// The leading newline ends a line that a module left open.
const reply = (id, body) => {
  write(`\n${mark} ${id} ${stringify(body)}\n`);
};

console.log = console.info = console.debug = console.error.bind(console);

const moduleCache = new Map();

const DISALLOWED_SCHEMES = new Set(["blob:", "data:", "file:", "http:", "https:"]);

function resolveSpecifier(spec) {
  if (typeof spec !== "string" || !spec) {
    throw new Error("Empty module specifier");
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
  // Runtimes read the rest as URLs, which lose spaces around them and line
  // breaks and tabs within them, and in which `%2e` is a dot.
  if (URL.canParse(spec) && DISALLOWED_SCHEMES.has(new URL(spec).protocol)) {
    throw new Error(`Disallowed module scheme in JsBridge specifier '${spec}'`);
  }
  if (/(?:^|[\\/])(?:\.|%2e){2}(?:[\\/]|$)/i.test(spec.replace(/[\t\n\r]/g, ""))) {
    throw new Error(`Module specifier '${spec}' escapes its package`);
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

function describeError(err, op) {
  let error = "unknown error";
  let stack;
  try {
    error = String(err);
    stack = err?.stack;
  } catch {
    // A module can throw a value that has no string form.
  }
  // The call that follows a failed `resolve` reports the same error.
  return { error, stack: typeof stack === "string" && op !== "resolve" ? stack : undefined };
}

async function handleRequest(req) {
  const { id, op } = req;
  try {
    if (op === "ping") {
      reply(id, { result: true });
    } else if (op === "resolve") {
      reply(id, { result: import.meta.resolve(resolveSpecifier(req.module)) });
    } else if (op === "call") {
      const mod = await loadModule(req.module);
      const fn = getOwnExport(mod, req.export);
      if (typeof fn !== "function") {
        throw new Error(`Export '${req.export}' in '${req.module}' is not a function`);
      }
      const args = Array.isArray(req.args) ? req.args : [req.args];
      const result = await fn(...args);
      reply(id, { result });
    } else if (op === "get") {
      const mod = await loadModule(req.module);
      if (!mod || typeof req.export !== "string" || !Object.hasOwn(mod, req.export)) {
        throw new Error(`Export '${req.export}' not found in '${req.module}'`);
      }
      const result = mod[req.export];
      reply(id, { result });
    } else if (op === "render") {
      const mod = await loadModule(req.module);
      const html = await renderComponent(mod, req.export, req.props, req.framework || "preact");
      reply(id, { result: html });
    } else {
      throw new Error(`Unknown JsBridge op '${op}'`);
    }
  } catch (err) {
    reply(id, describeError(err, op));
  }
}

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on("line", (line) => {
  const trimmed = line.trim();
  if (!trimmed) return;
  if (mark === undefined) {
    mark = trimmed;
    return;
  }
  let req;
  try {
    req = JSON.parse(trimmed);
  } catch (err) {
    console.error(`invalid bridge frame: ${err}`);
    return;
  }
  void handleRequest(req);
});
rl.on("close", () => {
  process.exit(0);
});
