const PARTIAL_OPEN_RE = /<!--frosh-partial:([^:>]+):(replace|append|prepend)-->/g;
const PARTIAL_CLOSE = "<!--/frosh-partial-->";

function createIndicator() {
  let active = false;
  const listeners = new Set();
  return {
    get value() {
      return active;
    },
    set value(next) {
      const boolVal = Boolean(next);
      if (active === boolVal) return;
      active = boolVal;
      for (const fn of listeners) fn(active);
    },
    subscribe(fn) {
      listeners.add(fn);
      return () => listeners.delete(fn);
    },
  };
}

// [spec:frosh:req:partials.indicator-and-active-links]
export const _froshIndicator = createIndicator();

export function isClientNavEnabled(el) {
  let cur = el;
  while (cur) {
    if (typeof cur.getAttribute === "function") {
      const val = cur.getAttribute("f-client-nav");
      if (val !== null && val !== undefined) {
        return val !== "false";
      }
    }
    cur = cur.parentElement || null;
  }
  return false;
}

export function isViewTransitionEnabled(el) {
  let cur = el;
  while (cur) {
    if (typeof cur.getAttribute === "function") {
      const val = cur.getAttribute("f-view-transition");
      if (val !== null && val !== undefined) {
        return val !== "false";
      }
    }
    cur = cur.parentElement || null;
  }
  return false;
}

export function normalizePathname(raw) {
  let input = String(raw || "");
  if (input.startsWith("http://") || input.startsWith("https://")) {
    try {
      input = new URL(input).pathname;
    } catch {
      // fall through to manual parsing
    }
  }
  const withoutFrag = input.split("#")[0];
  const withoutQuery = withoutFrag.split("?")[0];
  if (!withoutQuery || withoutQuery === "/") return "/";
  const trimmed = withoutQuery.replace(/\/+$/, "");
  return trimmed ? (trimmed.startsWith("/") ? trimmed : `/${trimmed}`) : "/";
}

function isLocalHref(href) {
  if (!href) return false;
  return !(
    href.startsWith("#") ||
    href.startsWith("http://") ||
    href.startsWith("https://") ||
    href.startsWith("//") ||
    href.startsWith("mailto:") ||
    href.startsWith("tel:") ||
    href.startsWith("javascript:")
  );
}

// [spec:frosh:req:partials.indicator-and-active-links]
export function updateActiveLinks(doc, currentUrlPath) {
  const current = normalizePathname(currentUrlPath);
  const links = doc.querySelectorAll("a[href]");
  for (const link of links) {
    const href = link.getAttribute("href");
    if (!isLocalHref(href)) continue;
    const target = normalizePathname(href);
    link.removeAttribute("data-current");
    link.removeAttribute("data-ancestor");
    link.removeAttribute("aria-current");
    if (target === current) {
      link.setAttribute("data-current", "true");
      link.setAttribute("aria-current", "page");
    } else if (
      target === "/" ? current !== "/" : current.startsWith(`${target}/`)
    ) {
      link.setAttribute("data-ancestor", "true");
    }
  }
}

export function computeHeadKey(el) {
  const tag = (el.tagName || "").toLowerCase();
  if (tag === "title") return "title";
  const key = el.getAttribute("data-frosh-key") || el.getAttribute("key");
  if (key) return `key:${key}`;
  const id = el.getAttribute("id");
  if (id) return `id:${id}`;
  if (tag === "meta") {
    const name = el.getAttribute("name");
    if (name) return `meta:name:${name.toLowerCase()}`;
    const prop = el.getAttribute("property");
    if (prop) return `meta:property:${prop.toLowerCase()}`;
  }
  if (tag === "link") {
    const rel = el.getAttribute("rel");
    if (rel && rel.toLowerCase() === "canonical") return "link:canonical";
  }
  return null;
}

// [spec:frosh:req:partials.swap-modes-and-head]
export function parsePartialResponse(html) {
  let headDelta = "";
  let stateJson = null;

  const headMatch = html.match(
    /<template data-frosh-head-delta="true">([\s\S]*?)<\/template>/,
  );
  if (headMatch) headDelta = headMatch[1];

  const stateMatch = html.match(
    /<script id="__FROSH_STATE__" type="application\/json">([\s\S]*?)<\/script>/,
  );
  if (stateMatch) {
    try {
      stateJson = JSON.parse(stateMatch[1].replace(/<\\\//g, "</"));
    } catch {
      stateJson = null;
    }
  }

  const regions = [];
  PARTIAL_OPEN_RE.lastIndex = 0;
  let match;
  while ((match = PARTIAL_OPEN_RE.exec(html)) !== null) {
    const name = match[1];
    const mode = match[2];
    const innerStart = match.index + match[0].length;
    let depth = 1;
    let scan = innerStart;
    let closeIdx = -1;
    while (depth > 0 && scan < html.length) {
      const nextOpen = html.indexOf("<!--frosh-partial:", scan);
      const nextClose = html.indexOf(PARTIAL_CLOSE, scan);
      if (nextClose === -1) break;
      if (nextOpen !== -1 && nextOpen < nextClose) {
        depth += 1;
        const endComment = html.indexOf("-->", nextOpen);
        scan = endComment === -1 ? html.length : endComment + 3;
      } else {
        depth -= 1;
        if (depth === 0) closeIdx = nextClose;
        scan = nextClose + PARTIAL_CLOSE.length;
      }
    }
    if (closeIdx !== -1) {
      regions.push({
        name,
        mode,
        html: html.slice(innerStart, closeIdx),
      });
      PARTIAL_OPEN_RE.lastIndex = closeIdx + PARTIAL_CLOSE.length;
    }
  }

  return { headDelta, regions, state: stateJson };
}

function applyHeadDelta(doc, headDeltaHtml, parseFragment) {
  if (!headDeltaHtml || !doc.head) return;
  const incoming = parseFragment(doc, headDeltaHtml);
  for (const node of incoming) {
    if (node.nodeType !== 1) continue;
    const key = computeHeadKey(node);
    if (key) {
      let replaced = false;
      for (const existing of [...doc.head.children]) {
        if (computeHeadKey(existing) === key) {
          doc.head.replaceChild(node, existing);
          replaced = true;
          break;
        }
      }
      if (!replaced) doc.head.appendChild(node);
    } else {
      doc.head.appendChild(node);
    }
  }
}

function collectKeyedIslands(nodes) {
  const byKey = new Map();
  const all = [];
  for (const node of nodes) {
    if (node.nodeType !== 1) continue;
    if (node.getAttribute("data-frosh-island")) {
      all.push(node);
      const key = node.getAttribute("data-frosh-key");
      if (key) byKey.set(key, node);
    }
    if (typeof node.querySelectorAll === "function") {
      for (const child of node.querySelectorAll("[data-frosh-island]")) {
        all.push(child);
        const key = child.getAttribute("data-frosh-key");
        if (key) byKey.set(key, child);
      }
    }
  }
  return { byKey, all };
}

// [spec:frosh:req:partials.island-reconciliation]
export function reconcileIslands(oldNodes, incomingNodes, hooks = {}) {
  const { byKey: liveByKey, all: liveAll } = collectKeyedIslands(oldNodes);
  const preserved = new Set();

  const walkIncoming = (nodes) => {
    for (let i = 0; i < nodes.length; i += 1) {
      const node = nodes[i];
      if (node.nodeType !== 1) continue;
      const isIsland = Boolean(node.getAttribute("data-frosh-island"));
      const key = node.getAttribute("data-frosh-key");
      if (isIsland && key && liveByKey.has(key)) {
        const liveEl = liveByKey.get(key);
        preserved.add(liveEl);
        if (node.parentNode) {
          node.parentNode.replaceChild(liveEl, node);
        } else {
          nodes[i] = liveEl;
        }
        continue;
      }
      if (node.childNodes && node.childNodes.length > 0) {
        walkIncoming(node.childNodes);
      }
    }
  };

  walkIncoming(incomingNodes);

  for (const oldIsland of liveAll) {
    if (!preserved.has(oldIsland) && typeof hooks.unmountIsland === "function") {
      hooks.unmountIsland(oldIsland);
    }
  }

  return { incomingNodes, preserved };
}

function findPartialRanges(doc) {
  const ranges = new Map();
  const stack = [];
  const visit = (node) => {
    if (node.nodeType === 8) {
      const data = node.data || node.nodeValue || "";
      if (data.startsWith("frosh-partial:")) {
        const [name, mode] = data.slice("frosh-partial:".length).split(":");
        stack.push({ name, mode, start: node });
      } else if (data === "/frosh-partial" && stack.length > 0) {
        const entry = stack.pop();
        ranges.set(entry.name, {
          name: entry.name,
          mode: entry.mode,
          start: entry.start,
          end: node,
        });
      }
    }
    if (node.childNodes) {
      for (const child of [...node.childNodes]) visit(child);
    }
  };
  visit(doc.body || doc);
  return ranges;
}

function nodesBetween(startComment, endComment) {
  const list = [];
  let cur = startComment.nextSibling;
  while (cur && cur !== endComment) {
    list.push(cur);
    cur = cur.nextSibling;
  }
  return list;
}

function defaultParseFragment(doc, html) {
  const tpl = doc.createElement("template");
  tpl.innerHTML = html;
  return [...tpl.content.childNodes];
}

// [spec:frosh:req:partials.swap-modes-and-head]
export function applyPartialResponse(doc, html, options = {}) {
  const parseFragment = options.parseFragment || defaultParseFragment;
  const parsed = parsePartialResponse(html);
  applyHeadDelta(doc, parsed.headDelta, parseFragment);

  const ranges = findPartialRanges(doc);
  const bootedContainers = [];

  for (const region of parsed.regions) {
    const range = ranges.get(region.name);
    if (!range || !range.start.parentNode) continue;
    const parent = range.start.parentNode;
    const incomingNodes = parseFragment(doc, region.html);

    if (region.mode === "replace") {
      const existingNodes = nodesBetween(range.start, range.end);
      const { incomingNodes: reconciled } = reconcileIslands(
        existingNodes,
        incomingNodes,
        options,
      );
      for (const oldNode of existingNodes) {
        if (oldNode.parentNode === parent) parent.removeChild(oldNode);
      }
      for (const node of reconciled) {
        parent.insertBefore(node, range.end);
      }
      bootedContainers.push(...reconciled);
    } else if (region.mode === "append") {
      for (const node of incomingNodes) {
        parent.insertBefore(node, range.end);
      }
      bootedContainers.push(...incomingNodes);
    } else if (region.mode === "prepend") {
      const anchor = range.start.nextSibling;
      for (const node of incomingNodes) {
        parent.insertBefore(node, anchor);
      }
      bootedContainers.push(...incomingNodes);
    }
  }

  const slotMatches = html.match(/<template data-frosh-slot="\d+">[\s\S]*?<\/template>/g);
  if (slotMatches && doc.body) {
    for (const tplHtml of slotMatches) {
      const nodes = parseFragment(doc, tplHtml);
      for (const n of nodes) doc.body.appendChild(n);
    }
  }

  const bootIslands =
    typeof options.bootIslands === "function"
      ? options.bootIslands
      : typeof globalThis.__froshHydrateRoot === "function"
        ? (nodes, state) => {
            const json = JSON.stringify(state);
            for (const node of nodes) {
              if (node && node.nodeType === 1) {
                globalThis.__froshHydrateRoot(node, json);
              }
            }
          }
        : null;

  if (bootIslands && parsed.state) {
    bootIslands(bootedContainers, parsed.state);
  }
  return parsed;
}

// [spec:frosh:req:partials.f-partial-and-transitions]
export async function performPartialNavigation(env, requestSpec) {
  const { document: doc, fetch: fetchFn, history } = env;
  const fetchUrl = requestSpec.partialUrl || requestSpec.targetUrl;
  const targetUrl = requestSpec.targetUrl;
  const method = (requestSpec.method || "GET").toUpperCase();
  const useTransition = Boolean(requestSpec.viewTransition);

  _froshIndicator.value = true;
  if (doc.documentElement) {
    doc.documentElement.setAttribute("data-frosh-loading", "true");
  }

  try {
    const headers = { ...(requestSpec.headers || {}), "Frosh-Partial": "true" };
    const fetchInit = { method, headers };
    if (requestSpec.body !== undefined && method !== "GET" && method !== "HEAD") {
      fetchInit.body = requestSpec.body;
    }
    const resp = await fetchFn.call(env, fetchUrl, fetchInit);
    const html = await resp.text();

    const commitSwap = () => {
      applyPartialResponse(doc, html, env);
      if (!requestSpec.skipHistory && history && typeof history.pushState === "function") {
        history.pushState({ frosh: true }, "", targetUrl);
      }
      updateActiveLinks(doc, targetUrl);
    };

    if (useTransition && typeof doc.startViewTransition === "function") {
      await doc.startViewTransition(commitSwap);
    } else {
      commitSwap();
    }
    return resp;
  } finally {
    _froshIndicator.value = false;
    if (doc.documentElement) {
      doc.documentElement.removeAttribute("data-frosh-loading");
    }
  }
}

// [spec:frosh:req:partials.client-nav]
export function installClientNav(env = globalThis) {
  const doc = env.document;
  if (!doc) return () => {};

  const cleanups = [];

  if (env.navigation && typeof env.navigation.addEventListener === "function") {
    const onNavigate = (event) => {
      if (!event.canIntercept || event.hashChange || event.downloadRequest) return;
      const sourceEl = event.sourceElement || doc.body;
      if (!isClientNavEnabled(sourceEl)) return;
      const targetUrl = event.destination?.url || "";
      const partialUrl =
        typeof sourceEl?.getAttribute === "function"
          ? sourceEl.getAttribute("f-partial")
          : null;
      const viewTransition = isViewTransitionEnabled(sourceEl);
      event.intercept({
        async handler() {
          await performPartialNavigation(env, {
            targetUrl,
            partialUrl: partialUrl || undefined,
            method: event.formData ? "POST" : "GET",
            body: event.formData || undefined,
            viewTransition,
            skipHistory: true,
          });
        },
      });
    };
    env.navigation.addEventListener("navigate", onNavigate);
    cleanups.push(() => env.navigation.removeEventListener("navigate", onNavigate));
    return () => cleanups.forEach((fn) => fn());
  }

  const onClick = (event) => {
    if (event.defaultPrevented || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) {
      return;
    }
    const link = event.target?.closest ? event.target.closest("a[href]") : null;
    if (!link || !isClientNavEnabled(link)) return;
    const href = link.getAttribute("href");
    if (!isLocalHref(href) || link.getAttribute("target") === "_blank") return;
    event.preventDefault();
    performPartialNavigation(env, {
      targetUrl: href,
      partialUrl: link.getAttribute("f-partial") || undefined,
      method: "GET",
      viewTransition: isViewTransitionEnabled(link),
    });
  };

  const onSubmit = (event) => {
    const form = event.target;
    if (!form || !isClientNavEnabled(form)) return;
    event.preventDefault();
    const action = form.getAttribute("action") || env.location?.pathname || "/";
    const method = (form.getAttribute("method") || "GET").toUpperCase();
    const partialUrl = form.getAttribute("f-partial") || undefined;
    const body = method === "GET" ? undefined : form._body;
    const targetUrl =
      method === "GET" && form._query ? `${action}?${form._query}` : action;
    performPartialNavigation(env, {
      targetUrl,
      partialUrl,
      method,
      body,
      viewTransition: isViewTransitionEnabled(form),
    });
  };

  const onPopState = () => {
    if (!isClientNavEnabled(doc.body)) return;
    const targetUrl = env.location?.pathname || "/";
    performPartialNavigation(env, {
      targetUrl,
      method: "GET",
      skipHistory: true,
      viewTransition: isViewTransitionEnabled(doc.body),
    });
  };

  doc.addEventListener("click", onClick);
  doc.addEventListener("submit", onSubmit);
  env.addEventListener?.("popstate", onPopState);
  cleanups.push(
    () => doc.removeEventListener("click", onClick),
    () => doc.removeEventListener("submit", onSubmit),
    () => env.removeEventListener?.("popstate", onPopState),
  );
  return () => cleanups.forEach((fn) => fn());
}
