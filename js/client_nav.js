// Served joined to runtime.js as one script, without these imports.
import { attributeOf, callDom, markOwn, markPage, readDom, writeDom } from "./own_markup.js";
import {
  PART_END_RE,
  _froshIndicator,
  applyPartialResponse,
  findPartialRanges,
  isClientNavEnabled,
  isViewTransitionEnabled,
  parsePartialResponse,
  unmountIslands,
  updateActiveLinks,
} from "./runtime.js";

// Only a parsed URL tells: parsing drops tabs and newlines, so "/\t/evil.example"
// names another host, and a blob: URL has this page's origin.
function webUrl(raw, env) {
  try {
    const url = new URL(raw, readDom(env.document, "baseURI") || env.location.href);
    return url.protocol === "https:" || url.protocol === "http:" ? url : null;
  } catch {
    return null;
  }
}

function localUrl(raw, env) {
  const url = webUrl(raw, env);
  return url?.origin === env.location.origin ? url.href : null;
}

let loadsInFlight = 0;

// [spec:frosh:req:partials.indicator-and-active-links+2]
function countLoad(doc, change) {
  loadsInFlight += change;
  const loading = loadsInFlight > 0;
  _froshIndicator.value = loading;
  const html = readDom(doc, "documentElement");
  if (loading) html.setAttribute("data-frosh-loading", "true");
  else html.removeAttribute("data-frosh-loading");
}

function hasMatchingRegion(doc, html) {
  const ranges = findPartialRanges(doc);
  return parsePartialResponse(html).regions.some((region) => ranges.has(region.name));
}

const isSamePage = (one, other) => one.split("#")[0] === other.split("#")[0];

// Set while frosh itself hands a URL to the browser, whose `navigate` event
// must not come back here.
let loadingInFull = false;
let fullLoads = 0;

function loadInFull(env, url) {
  loadingInFull = true;
  fullLoads += 1;
  const onlyScrolls = url.includes("#") && isSamePage(url, env.location.href);
  try {
    env.location.assign(url);
    // The address has the fragment now, but the page is still the old one.
    if (onlyScrolls) env.location.reload();
  } finally {
    loadingInFull = false;
  }
}

// Where the server sends the visitor when that is another site. Only this
// site's own response may say so, and only the browser may go there.
// [spec:frosh:req:partials.cross-site-redirects+3]
function otherSite(resp, env) {
  const named = localUrl(resp.url, env) && resp.headers.get("Frosh-Location");
  if (!named) return null;
  const target = new URL(named, resp.url);
  return target.protocol === "https:" || target.protocol === "http:" ? target.href : null;
}

// The address after a response. A redirect leads to its end, and drops the
// fragment from the URL a script sees though the browser would keep it. A
// redirected `f-partial` fetch says where the regions went, not the page.
// [spec:frosh:req:partials.landing+1]
function landingUrl(resp, { targetUrl, partialUrl, method }, { elsewhere, answersForm }) {
  if (partialUrl && method !== "POST") return targetUrl;
  if (elsewhere) return elsewhere;
  if (!resp.redirected || (partialUrl && answersForm)) return targetUrl;
  const url = new URL(resp.url);
  url.hash = new URL(targetUrl).hash;
  return url.href;
}

async function requestPage(env, request) {
  const { document: doc } = env;
  const { targetUrl, partialUrl, method = "GET", body, signal } = request;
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
    const elsewhere = otherSite(resp, env);
    const answersForm = ownSite && resp.headers.get("Frosh-Method") !== null;
    return {
      resp,
      html,
      isFragment: Boolean(partialUrl),
      elsewhere,
      answersForm,
      url: landingUrl(resp, request, { elsewhere, answersForm }),
      swappable: isHtml && ownSite && !elsewhere && hasMatchingRegion(doc, html),
    };
  } finally {
    countLoad(doc, -1);
  }
}

// The browser sends the same form again, as it does after a 307 or 308 of its
// own. The entries go in as they are, without inputs: a hidden one holds no file,
// and replaces the value of a field named `_charset_`.
//
// The other site must not take the form for one that this page made for it, so
// it gets `Origin: null`, as Chrome sends after a redirect. That takes a document
// without a referrer, which costs the `Referer`. The page's own policy cannot be
// read, so it could not be put back. The frame stays, since the browser may drop
// the form with it.
// [spec:frosh:req:partials.cross-site-redirects+3]
function sendFormOn({ document: doc }, { body, formData }, action) {
  const frame = callDom(doc, "createElement", "iframe");
  frame.hidden = true;
  readDom(doc, "body").append(frame);
  const inner = frame.contentDocument;
  const referrer = inner.createElement("meta");
  Object.assign(referrer, { name: "referrer", content: "no-referrer" });
  inner.head.append(referrer);

  const form = inner.createElement("form");
  const enctype = body === formData ? "multipart/form-data" : "application/x-www-form-urlencoded";
  const attributes = { method: "post", action, enctype, acceptCharset: "utf-8", target: "_parent" };
  Object.assign(form, attributes);
  form.addEventListener("formdata", (event) => {
    for (const [name, value] of formData) event.formData.append(name, value);
  });
  inner.body.append(form);
  form.submit();
}

function saveAsFile(env, blob, disposition) {
  const link = callDom(env.document, "createElement", "a");
  link.href = URL.createObjectURL(blob);
  link.download = disposition.match(/filename="?([^";]+)/i)?.[1] || "";
  link.click();
}

// Whether a load of the page's address brings the same page. The answer to a form
// is lost with it. A 307 or 308 took the form along, so what it led to is still
// the answer.
const canLoadAgain = ({ method }, { resp, answersForm }) =>
  method !== "POST" || (resp.redirected && !answersForm);

// A page of its own for a response that has no region here, or null when the
// browser shows it instead.
// [spec:frosh:req:partials.redirected-post-method]
async function openResponse(env, request, page) {
  const { resp } = page;
  if (resp.status === 204 || resp.status === 205) return null;
  const takesFormAlong = page.answersForm && (resp.status === 307 || resp.status === 308);
  if (takesFormAlong && page.elsewhere) {
    sendFormOn(env, request, page.elsewhere);
    return null;
  }
  if (canLoadAgain(request, page) || page.elsewhere) {
    if (page.html === null) void resp.body?.cancel();
    loadInFull(env, page.url);
    return null;
  }
  if (resp.status >= 300 && resp.status < 400) {
    throw new Error("it was redirected to where no form can be sent");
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
  return { ...page, html, isFragment: true };
}

// Answers the page to show in place, or null when there is none: the browser
// has taken over, or `request.signal` was aborted by a newer navigation.
// [spec:frosh:req:partials.landing+1]
// [spec:frosh:req:partials.navigation-order+3]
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

// For a page shown anew: `append` and `prepend` would add to what another page
// left in the region.
// [spec:frosh:req:partials.history-entries+2]
function withoutModes(html) {
  return html.replace(/(<!--frosh-partial:[^>]+):(?:append|prepend)-->/g, "$1:replace-->");
}

// With no region to go into, an answer takes the place of the body. One that
// frosh did not render is a document of its own, and brings its own head.
// [spec:frosh:req:partials.landing+1]
function replacePage(env, html) {
  const { document: doc } = env;
  const answer = new env.DOMParser().parseFromString(html, "text/html");
  markOwn(answer, answer);
  const body = readDom(doc, "body");
  unmountIslands([body]);
  if (PART_END_RE.test(html)) {
    const title = readDom(answer, "title");
    if (title) writeDom(doc, "title", title);
    body.replaceWith(callDom(doc, "adoptNode", readDom(answer, "body")));
  } else {
    const html = callDom(doc, "adoptNode", readDom(answer, "documentElement"));
    callDom(doc, "replaceChild", html, readDom(doc, "documentElement"));
  }
}

// Runs `arrive` with the new content in place, inside any view transition, so
// that the transition ends on the scroll position it sets.
// [spec:frosh:req:partials.indicator-and-active-links+2]
// [spec:frosh:req:partials.f-partial-and-transitions]
async function showPage(env, page, { viewTransition, arrive }) {
  const { document: doc } = env;
  const swap = () => {
    if (!page.swappable) replacePage(env, page.html);
    const html = page.swappable ? page.html : withoutModes(page.html);
    // Never the window: an element's id is a property of it, and would be a hook.
    const policy = page.resp.headers.get("content-security-policy") ?? "";
    applyPartialResponse(doc, html, {}, { isFragment: page.isFragment, policy });
    updateActiveLinks(doc, page.url);
    // For slots that Rust islands open later, whose content has older marks.
    env.__froshMarkLinks = (content) => updateActiveLinks(content, env.location.href);
    arrive?.();
  };
  if (viewTransition && typeof readDom(doc, "startViewTransition") === "function") {
    const transition = callDom(doc, "startViewTransition", swap);
    // A newer transition skips this one, which still swaps its page in.
    transition.ready.catch(() => {});
    await transition.updateCallbackDone;
  } else {
    swap();
  }
}

// Focus starts over as on a page load, except in a field that is still there:
// the reader may be typing in the search form that asked for this page.
// [spec:frosh:req:partials.scroll-and-focus]
function resetFocus(doc, source) {
  const [focused, body] = [readDom(doc, "activeElement"), readDom(doc, "body")];
  if (focused && focused !== body && focused !== source) return;
  const target = callDom(doc, "querySelector", "[autofocus]") || body;
  const borrowed = target === body && target.getAttribute("tabindex") === null;
  if (borrowed) target.setAttribute("tabindex", "-1");
  callDom(target, "focus", { preventScroll: true });
  if (borrowed) target.removeAttribute("tabindex");
}

// Without the Navigation API nothing else scrolls a swapped page into place.
// [spec:frosh:req:partials.scroll-and-focus]
function scrollToPlace(env, url, position) {
  const id = new URL(url).hash.slice(1);
  let decoded = id;
  try {
    decoded = decodeURIComponent(id);
  } catch {
    // A stray % stands for itself.
  }
  const { document: doc } = env;
  const find = (name) => callDom(doc, "getElementById", name);
  const target = id ? find(id) || find(decoded) : null;
  if (target && !position) callDom(target, "scrollIntoView", { behavior: "instant" });
  else env.scrollTo({ left: 0, top: 0, ...position, behavior: "instant" });
}

// A submit button speaks for its form, attribute by attribute.
function submission(source) {
  const tag = readDom(source, "tagName");
  const isForm = tag === "FORM";
  const form = isForm ? source : /^(BUTTON|INPUT)$/.test(tag) ? source.form : null;
  if (!form) return null;
  const button = isForm ? null : source;
  const attr = (name) => button?.getAttribute(`form${name}`) ?? attributeOf(form, name);
  const partial =
    button?.getAttribute("f-partial") ??
    (button?.getAttribute("formaction") ? null : attributeOf(form, "f-partial"));
  return { form, attr, partial };
}

// An encoded form has CRLF line ends, and a file's name in place of the file.
function urlEncoded(formData) {
  const encode = (value) =>
    (typeof value === "string" ? value : value.name).replace(/\r\n?|\n/g, "\r\n");
  return new URLSearchParams([...formData].map(([name, value]) => [encode(name), encode(value)]));
}

// A script has no other encoder. UTF-16 is never used for a form.
function isSentInUtf8(form, doc) {
  const charsets = attributeOf(form, "accept-charset")?.trim() || readDom(doc, "characterSet");
  for (const label of charsets?.split(/\s+/) ?? []) {
    try {
      return new TextDecoder(label).encoding.startsWith("utf-");
    } catch {
      // The browser passes over a name that it does not know.
    }
  }
  return true;
}

const opensElsewhere = (target) => Boolean(target) && target.toLowerCase() !== "_self";

// The request behind a link or form, or null when the browser is to make it.
// [spec:frosh:req:partials.form-submission+1]
function navigationRequest(env, source, targetUrl, formData = null) {
  const submitted = submission(source);
  const enabled = isClientNavEnabled(source) && isClientNavEnabled(submitted?.form ?? source);
  if (!enabled || !localUrl(targetUrl, env)) return null;
  const attr = submitted?.attr ?? ((name) => source.getAttribute(name));
  if (opensElsewhere(attr("target"))) return null;
  if (submitted && !isSentInUtf8(submitted.form, env.document)) return null;

  const partial = submitted ? submitted.partial : source.getAttribute("f-partial");
  let partialUrl = partial ? localUrl(partial, env) : undefined;
  if (partialUrl === null) return null;
  const viewTransition = isViewTransitionEnabled(source);
  const request = { source, method: "GET", targetUrl, viewTransition };
  if (formData) {
    const enctype = (attr("enctype") || "").toLowerCase();
    if (enctype === "text/plain") return null;
    request.method = "POST";
    request.formData = formData;
    request.body = enctype === "multipart/form-data" ? formData : urlEncoded(formData);
  } else if (submitted && partialUrl) {
    const url = new URL(partialUrl);
    const fields = new URL(targetUrl).search.slice(1);
    url.search = [url.search.slice(1), fields].filter(Boolean).join("&");
    partialUrl = url.href;
  }
  return { ...request, partialUrl };
}

// A click can also land on a form, or be made up and land on no element at all.
const clicked = ({ target }, selector) =>
  target && readDom(target, "closest")?.call(target, selector);

const isPlainClick = (event) =>
  !event.defaultPrevented &&
  !event.button &&
  !(event.metaKey || event.ctrlKey || event.shiftKey || event.altKey);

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
  const optedIn = callDom(doc, "querySelectorAll", "[f-client-nav]");
  return [readDom(doc, "body"), ...optedIn].some(isClientNavEnabled);
}

// [spec:frosh:req:partials.client-nav]
export function installClientNav(env = globalThis) {
  const doc = env.document;
  if (!doc) return () => {};
  markPage(doc);

  const cleanups = [];
  const clientNavOnLoad = opensClientNav(doc);

  // Counts the address changes. A traversal's comes before its response, which
  // is stale once another has followed.
  let visit = 0;

  // Scrolls first: focusing lays the new page out, at which Chrome cuts the old
  // scroll position to the new page's height and saves it as the entry's own.
  const settleAt = (scroll, source) => () => {
    scroll();
    resetFocus(doc, source);
  };

  // Navigations that may still bring another page. Each settles once it is known
  // to bring none.
  const underWay = new Set();
  const beginNavigation = () => {
    let settle;
    const navigation = new Promise((resolve) => (settle = resolve));
    underWay.add(navigation);
    return () => {
      underWay.delete(navigation);
      settle();
    };
  };
  const beginVisit = () => {
    underWay.clear();
    visit += 1;
    return visit;
  };

  // The browser's own navigations count as well, where it tells of them. So do
  // downloads, which a reload ends too. Nothing tells when either has begun to
  // arrive as a file, so the page gone back to is not reloaded after one.
  const { navigation } = env;
  const onAnyNavigate = ({ destination, signal }) => {
    if (destination.sameDocument || !webUrl(destination.url, env)) return;
    signal.addEventListener("abort", beginNavigation());
  };
  navigation?.addEventListener("navigate", onAnyNavigate);
  cleanups.push(() => navigation?.removeEventListener("navigate", onAnyNavigate));

  // A reload would cancel a navigation that has started since.
  const reloadPage = async (mine) => {
    while (underWay.size > 0) await Promise.race(underWay);
    if (mine === visit) env.location.reload();
  };

  // The address has changed by now, and a swap that fails leaves parts of two pages
  // under it.
  // [spec:frosh:req:partials.failed-swap]
  const swapIn = async (mine, page, request) => {
    try {
      await showPage(env, page, request);
    } catch (err) {
      console.error(`frosh: ${page.url} could not be swapped in`, err);
      if (canLoadAgain(request, page)) await reloadPage(mine);
    }
  };

  const restorePage = async (targetUrl, scroll) => {
    const mine = beginVisit();
    const page = await requestPage(env, { targetUrl }).catch(() => null);
    if (mine !== visit) return;
    if (page?.swappable && !page.resp.redirected) {
      const html = withoutModes(page.html);
      const viewTransition = isViewTransitionEnabled(readDom(doc, "body"));
      const arrive = settleAt(scroll, null);
      await swapIn(mine, { ...page, html }, { method: "GET", viewTransition, arrive });
    } else {
      await reloadPage(mine);
    }
  };

  // Regions loaded without an address arrive as if answered in the order asked
  // for, and not at all once the page they were for has gone.
  let lastLoad = Promise.resolve();
  const loadRegions = async (targetUrl, viewTransition, earlier) => {
    const mine = visit;
    try {
      const page = await requestPage(env, { targetUrl });
      await earlier;
      if (mine !== visit) return;
      if (page.swappable) {
        const shown = { ...page, url: env.location.href, isFragment: true };
        await showPage(env, shown, { viewTransition });
      } else if (page.url !== targetUrl) {
        loadInFull(env, page.url);
      } else {
        throw new Error(`${targetUrl} answered with no region this page has`);
      }
    } catch (err) {
      console.error("frosh: f-partial could not be loaded", err);
    }
  };

  // [spec:frosh:req:partials.f-partial-without-address]
  const onPartialClick = (event) => {
    const el = isPlainClick(event) && clicked(event, "a, button");
    const partial = el ? el.getAttribute("f-partial") : null;
    if (!partial || !isClientNavEnabled(el)) return;
    const navigates = el.getAttribute("href") !== null || (el.type === "submit" && el.form);
    const url = localUrl(partial, env);
    if (navigates || !url) return;
    lastLoad = loadRegions(url, isViewTransitionEnabled(el), lastLoad);
  };
  callDom(doc, "addEventListener", "click", onPartialClick);
  cleanups.push(() => callDom(doc, "removeEventListener", "click", onPartialClick));

  // Without a precommit handler the address changes before the response is
  // known to be usable; the events below do better.
  if (navigation && typeof env.NavigationPrecommitController === "function") {
    const markCurrentEntry = () => {
      const state = withFroshMark(navigation.currentEntry?.getState());
      if (state) navigation.updateCurrentEntry({ state });
    };
    if (clientNavOnLoad) markCurrentEntry();
    const onNavigate = (event) => {
      if (loadingInFull || !event.canIntercept || event.hashChange) return;
      if (event.downloadRequest !== null || event.navigationType === "reload") return;
      // The swap decides where focus goes, and scrolls before any view
      // transition takes its picture of the new page.
      const focusReset = "manual";
      const scroll = () => {
        if (!event.signal.aborted) event.scroll();
      };
      if (event.navigationType === "traverse") {
        if (!isFroshEntry(event.destination.getState())) return;
        const { url } = event.destination;
        event.intercept({ focusReset, handler: () => restorePage(url, scroll) });
        return;
      }
      // Another script's history.pushState or replaceState.
      if (event.destination.sameDocument) return;
      const source = event.sourceElement || readDom(doc, "body");
      const request = navigationRequest(env, source, event.destination.url, event.formData);
      if (!request) return;
      let page = null;
      event.intercept({
        focusReset,
        async precommitHandler(controller) {
          page = await requestNavigation(env, { ...request, signal: event.signal });
          if (!page) throw new DOMException("There is no page to swap in", "AbortError");
          if (page.url !== request.targetUrl) controller.redirect(page.url);
        },
        async handler() {
          const mine = beginVisit();
          markCurrentEntry();
          await swapIn(mine, page, { ...request, arrive: settleAt(scroll, source) });
        },
      });
    };
    navigation.addEventListener("navigate", onNavigate);
    cleanups.push(() => navigation.removeEventListener("navigate", onNavigate));
    return () => cleanups.forEach((fn) => fn());
  }

  // Scroll positions by entry. The browser restores one as soon as a traversal
  // starts, when the page it belongs to is not back yet.
  const { history } = env;
  const positions = new Map();
  const froshState = (state) => {
    const marked = withFroshMark(state);
    return marked && { ...marked, froshEntry: Math.random() };
  };
  const rememberScroll = () => {
    positions.set(history.state?.froshEntry, { left: env.scrollX, top: env.scrollY });
  };
  if (clientNavOnLoad) {
    const state = froshState(history.state);
    if (state) history.replaceState(state, "");
  }

  let shownUrl = env.location.href;
  let inFlight = null;
  const navigate = async (request) => {
    inFlight?.abort();
    inFlight = new AbortController();
    const end = beginNavigation();
    const loadsBefore = fullLoads;
    const page = await requestNavigation(env, { ...request, signal: inFlight.signal });
    if (!page) {
      if (fullLoads === loadsBefore) end();
      return;
    }
    const mine = beginVisit();
    rememberScroll();
    // As the browser does, asking for the page one is on makes no new entry.
    const refreshes = request.method === "GET" && request.targetUrl === env.location.href;
    history[refreshes ? "replaceState" : "pushState"](froshState(null), "", page.url);
    shownUrl = page.url;
    const arrive = settleAt(() => scrollToPlace(env, page.url), request.source);
    await swapIn(mine, page, { ...request, arrive });
  };

  // Nothing else tells of a link or form that the browser follows itself. The
  // listeners that come after this one may still prevent it.
  const leaveToBrowser = (event, { url, target }) => {
    if (opensElsewhere(target) || !webUrl(url, env)) return;
    const end = beginNavigation();
    setTimeout(() => event.defaultPrevented && end(), 0);
  };

  const onClick = (event) => {
    const link = isPlainClick(event) && clicked(event, "a[href]");
    if (!link) return;
    const href = link.getAttribute("href");
    const targetUrl = localUrl(href, env);
    const isDownload = link.getAttribute("download") !== null;
    // A link into this same page only scrolls.
    if (targetUrl && href.includes("#") && isSamePage(targetUrl, env.location.href)) return;
    const request = targetUrl && !isDownload ? navigationRequest(env, link, targetUrl) : null;
    if (!request) return leaveToBrowser(event, { url: href, target: link.getAttribute("target") });
    event.preventDefault();
    void navigate(request);
  };

  const onSubmit = (event) => {
    if (event.defaultPrevented) return;
    const source = event.submitter || event.target;
    const { form, attr } = submission(source);
    const method = (attr("method") || "get").toLowerCase();
    if (method === "dialog") return;
    const action = attr("action") || env.location.href;
    const targetUrl = localUrl(action, env);
    const leave = () => leaveToBrowser(event, { url: action, target: attr("target") });
    if (!targetUrl) return leave();
    const formData = new env.FormData(form, event.submitter);
    const url = new URL(targetUrl);
    if (method !== "post") url.search = urlEncoded(formData);
    const request = navigationRequest(env, source, url.href, method === "post" ? formData : null);
    if (!request) return leave();
    event.preventDefault();
    void navigate(request);
  };

  const onPopState = (event) => {
    inFlight?.abort();
    const from = shownUrl;
    shownUrl = env.location.href;
    const isFragmentMove = from !== shownUrl && isSamePage(from, shownUrl);
    if (!isFroshEntry(event.state) || isFragmentMove) return;
    // Read now: the browser is about to scroll the page that is still shown.
    const position = positions.get(event.state.froshEntry);
    void restorePage(shownUrl, () => scrollToPlace(env, env.location.href, position));
  };

  // A link to a fragment makes an entry with no state, yet the page behind it
  // is as much frosh's as the one it was followed from.
  const onHashChange = () => {
    if (history.state === null && opensClientNav(doc)) history.replaceState(froshState(null), "");
  };

  callDom(doc, "addEventListener", "click", onClick);
  callDom(doc, "addEventListener", "submit", onSubmit);
  env.addEventListener("popstate", onPopState);
  env.addEventListener("hashchange", onHashChange);
  env.addEventListener("scroll", rememberScroll, { passive: true });
  cleanups.push(
    () => callDom(doc, "removeEventListener", "click", onClick),
    () => callDom(doc, "removeEventListener", "submit", onSubmit),
    () => env.removeEventListener("popstate", onPopState),
    () => env.removeEventListener("hashchange", onHashChange),
    () => env.removeEventListener("scroll", rememberScroll),
  );
  return () => cleanups.forEach((fn) => fn());
}
