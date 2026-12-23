// Served joined to runtime.js as one script, without this import.
import {
  _froshIndicator,
  applyPartialResponse,
  findPartialRanges,
  isClientNavEnabled,
  isViewTransitionEnabled,
  parsePartialResponse,
  reconcileIslands,
  updateActiveLinks,
} from "./runtime.js";

// Only a parsed URL tells: parsing drops tabs and newlines, so "/\t/evil.example"
// names another host, and a blob: URL has this page's origin.
function localUrl(raw, env) {
  try {
    const url = new URL(raw, env.document.baseURI || env.location.href);
    const isWeb = url.protocol === "https:" || url.protocol === "http:";
    return isWeb && url.origin === env.location.origin ? url.href : null;
  } catch {
    return null;
  }
}

let loadsInFlight = 0;

// [spec:frosh:req:partials.indicator-and-active-links]
function countLoad(doc, change) {
  loadsInFlight += change;
  const loading = loadsInFlight > 0;
  _froshIndicator.value = loading;
  if (loading) doc.documentElement.setAttribute("data-frosh-loading", "true");
  else doc.documentElement.removeAttribute("data-frosh-loading");
}

function hasMatchingRegion(doc, html) {
  const ranges = findPartialRanges(doc);
  return parsePartialResponse(html).regions.some((region) => ranges.has(region.name));
}

// Set while frosh itself hands a URL to the browser, whose `navigate` event
// must not come back here.
let loadingInFull = false;

function loadInFull(env, url) {
  loadingInFull = true;
  try {
    if (url === null) env.location.reload();
    else env.location.assign(url);
  } finally {
    loadingInFull = false;
  }
}

async function requestPage(env, { targetUrl, partialUrl, method = "GET", body, signal }) {
  const { document: doc } = env;
  countLoad(doc, 1);
  try {
    const resp = await env.fetch(partialUrl || targetUrl, {
      method,
      body,
      signal,
      headers: { "Frosh-Partial": "true" },
    });
    const isHtml = /^text\/html\s*(;|$)/i.test(resp.headers.get("content-type") || "");
    const html = isHtml ? await resp.text() : null;
    signal?.throwIfAborted();
    const ownSite = localUrl(resp.url, env) !== null;
    return {
      resp,
      html,
      url: targetUrl,
      swappable: isHtml && ownSite && hasMatchingRegion(doc, html),
    };
  } finally {
    countLoad(doc, -1);
  }
}

function saveAsFile(env, blob, disposition) {
  const link = env.document.createElement("a");
  link.href = URL.createObjectURL(blob);
  link.download = disposition.match(/filename="?([^";]+)/i)?.[1] || "";
  link.click();
}

// A page of its own for a response that has no region here, or null when the
// browser shows it instead.
async function openResponse(env, request, page) {
  const { resp } = page;
  if (resp.status === 204 || resp.status === 205) return null;
  const repeatable = request.method !== "POST";
  if (repeatable || resp.redirected) {
    if (page.html === null) void resp.body?.cancel();
    // A redirected `f-partial` fetch says where the fragment went, not the page.
    const followed = resp.redirected && !(repeatable && request.partialUrl);
    loadInFull(env, followed ? resp.url : page.url);
    return null;
  }
  // The server has acted on this request: show its answer, never send it again.
  const type = resp.headers.get("content-type") || "text/plain";
  const disposition = resp.headers.get("content-disposition") || "";
  if (/^\s*attachment/i.test(disposition) || !/^text\/|\bjson\b/i.test(type)) {
    saveAsFile(env, await resp.blob(), disposition);
    return null;
  }
  const html =
    page.html ??
    `<pre>${(await resp.text()).replace(/&/g, "&amp;").replace(/</g, "&lt;")}</pre>`;
  return { ...page, html };
}

// Answers the page to show in place, or null when there is none: the browser
// has taken over, or `request.signal` was aborted by a newer navigation.
// [spec:frosh:req:partials.unswappable-responses]
// [spec:frosh:req:partials.navigation-order]
async function requestNavigation(env, request) {
  try {
    const page = await requestPage(env, request);
    return page.swappable ? page : await openResponse(env, request, page);
  } catch (err) {
    if (request.signal.aborted) return null;
    if (request.method === "POST") console.error("frosh: the form got no answer", err);
    else loadInFull(env, request.targetUrl);
    return null;
  }
}

// What `append` and `prepend` add to is gone with the old body.
function withoutModes(html) {
  return html.replace(/(<!--frosh-partial:[^>]+):(?:append|prepend)-->/g, "$1:replace-->");
}

function replaceBody(env, html) {
  const { document: doc } = env;
  const answer = new env.DOMParser().parseFromString(html, "text/html");
  reconcileIslands([doc.body], [], env);
  if (answer.title) doc.title = answer.title;
  doc.body.replaceWith(doc.adoptNode(answer.body));
}

// [spec:frosh:req:partials.f-partial-and-transitions]
async function showPage(env, page, viewTransition) {
  const { document: doc } = env;
  const swap = () => {
    if (!page.swappable) replaceBody(env, page.html);
    applyPartialResponse(doc, page.swappable ? page.html : withoutModes(page.html), env);
    updateActiveLinks(doc, page.url);
  };
  if (viewTransition && typeof doc.startViewTransition === "function") {
    await doc.startViewTransition(swap);
  } else {
    swap();
  }
}

// A traversal has no source element to read `f-client-nav` from, so the
// history entry decides it: frosh swaps back to an entry it made, or to the
// entry of a page load that opted into client navigation anywhere. An entry
// other code pushed stays that code's to restore.
function isFroshEntry(state) {
  return Boolean(state) && typeof state === "object" && state.frosh === true;
}

function withFroshMark(state) {
  if (state === null || state === undefined) return { frosh: true };
  if (typeof state === "object" && !Array.isArray(state)) return { ...state, frosh: true };
  return null;
}

function opensClientNav(doc) {
  if (isClientNavEnabled(doc.body)) return true;
  const optedIn =
    typeof doc.querySelectorAll === "function" ? doc.querySelectorAll("[f-client-nav]") : [];
  for (const el of optedIn) {
    if (isClientNavEnabled(el)) return true;
  }
  return false;
}

// [spec:frosh:req:partials.client-nav]
export function installClientNav(env = globalThis) {
  const doc = env.document;
  if (!doc) return () => {};

  const cleanups = [];
  const clientNavOnLoad = opensClientNav(doc);

  // Counts the address changes. A traversal's comes before its response, which
  // is stale once another has followed.
  let visit = 0;

  const restorePage = async (targetUrl) => {
    visit += 1;
    const mine = visit;
    const page = await requestPage(env, { targetUrl }).catch(() => null);
    if (mine !== visit) return;
    if (page?.swappable) await showPage(env, page, isViewTransitionEnabled(doc.body));
    else loadInFull(env, null);
  };

  // Without a precommit handler the address changes before the response is
  // known to be usable; the events below do better.
  if (env.navigation && typeof env.NavigationPrecommitController === "function") {
    const nav = env.navigation;
    const markCurrentEntry = () => {
      const state = withFroshMark(nav.currentEntry?.getState());
      if (state) nav.updateCurrentEntry({ state });
    };
    if (clientNavOnLoad) markCurrentEntry();
    const onNavigate = (event) => {
      if (loadingInFull || !event.canIntercept || event.hashChange) return;
      if (event.downloadRequest !== null) return;
      if (event.navigationType === "traverse") {
        if (!isFroshEntry(event.destination.getState())) return;
        const { url } = event.destination;
        event.intercept({ handler: () => restorePage(url) });
        return;
      }
      // Another script's history.pushState or replaceState.
      if (event.destination.sameDocument) return;
      const sourceEl = event.sourceElement || doc.body;
      if (!isClientNavEnabled(sourceEl)) return;
      const partial = sourceEl.getAttribute("f-partial");
      const partialUrl = partial ? localUrl(partial, env) : undefined;
      if (partialUrl === null) return;
      const viewTransition = isViewTransitionEnabled(sourceEl);
      let page = null;
      event.intercept({
        async precommitHandler() {
          page = await requestNavigation(env, {
            targetUrl: event.destination.url,
            partialUrl,
            method: event.formData ? "POST" : "GET",
            body: event.formData || undefined,
            signal: event.signal,
          });
          if (!page) throw new DOMException("There is no page to swap in", "AbortError");
        },
        async handler() {
          visit += 1;
          markCurrentEntry();
          await showPage(env, page, viewTransition);
        },
      });
    };
    nav.addEventListener("navigate", onNavigate);
    cleanups.push(() => nav.removeEventListener("navigate", onNavigate));
    return () => cleanups.forEach((fn) => fn());
  }

  const history = env.history;
  if (clientNavOnLoad && history && typeof history.replaceState === "function") {
    const state = withFroshMark(history.state);
    if (state) history.replaceState(state, "");
  }

  let inFlight = null;
  const navigate = async (request) => {
    inFlight?.abort();
    inFlight = new AbortController();
    const page = await requestNavigation(env, { ...request, signal: inFlight.signal });
    if (!page) return;
    visit += 1;
    history.pushState({ frosh: true }, "", page.url);
    await showPage(env, page, request.viewTransition);
  };

  const onClick = (event) => {
    if (event.defaultPrevented || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) {
      return;
    }
    const link = event.target?.closest ? event.target.closest("a[href]") : null;
    if (!link || !isClientNavEnabled(link)) return;
    const targetUrl = localUrl(link.getAttribute("href"), env);
    const partial = link.getAttribute("f-partial");
    const partialUrl = partial ? localUrl(partial, env) : undefined;
    if (!targetUrl || partialUrl === null) return;
    if (link.getAttribute("href").trim().startsWith("#")) return;
    if (link.getAttribute("target") === "_blank") return;
    event.preventDefault();
    void navigate({
      targetUrl,
      partialUrl,
      viewTransition: isViewTransitionEnabled(link),
    });
  };

  const onSubmit = (event) => {
    const form = event.target;
    if (!form || !isClientNavEnabled(form)) return;
    const targetUrl = localUrl(form.getAttribute("action") || env.location.href, env);
    const partial = form.getAttribute("f-partial");
    const partialUrl = partial ? localUrl(partial, env) : undefined;
    if (!targetUrl || partialUrl === null) return;
    event.preventDefault();
    void navigate({
      targetUrl,
      partialUrl,
      method: (form.getAttribute("method") || "GET").toUpperCase(),
      body: form._body,
      viewTransition: isViewTransitionEnabled(form),
    });
  };

  const onPopState = (event) => {
    inFlight?.abort();
    if (isFroshEntry(event.state)) void restorePage(env.location.href);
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
