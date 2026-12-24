# Partials & Client-Side Navigation

## Server Partial Protocol

> [spec:frosh:syn:partials.marker-format+1]
> `<Partial name="<name>" mode="replace|append|prepend">` emits balanced
> HTML comment markers (`<!--frosh-partial:<name>:<mode>-->` and
> `<!--/frosh-partial-->`) around its rendered subtree, with `mode`
> defaulting to `replace`. The mode follows the last colon, so a name can
> hold any other. A `<Partial>` with an empty name renders its subtree
> without markers and logs an error.

> [spec:frosh:req:partials.server-protocol]
> Requests carrying the `Frosh-Partial: true` header MUST set
> `ctx.is_partial = true`, include `Vary: Frosh-Partial` on responses,
> support returning multiple `<Partial>` regions in one response, and
> emit `<Head>` delta metadata and `__FROSH_STATE__` island state scoped
> strictly to the returned partial regions.

> [spec:frosh:req:partials.cross-site-redirects+3]
> A redirect to another site, which a script can neither see nor follow,
> MUST reach a `Frosh-Partial` request without its `Location`, with the
> target in `Frosh-Location` instead. Only the app's own answer may carry
> that header: one set by a handler MUST be removed. Other requests MUST
> get the ordinary redirect, and `Vary: Frosh-Partial` MUST be on both. The
> client runtime MUST let the browser load the target, and MUST take it
> only from its own site and only when it is an `http` or `https` URL. It
> MUST NOT request the target itself. After a `307` or `308` it MUST have
> the browser send the form on to the target as a browser without frosh
> would: the same fields, files and value of the submit button, in the same
> encoding, also when the form went to an `f-partial` URL. The other site MUST
> get `Origin: null`.

> [spec:frosh:req:partials.redirected-post-method]
> The response to a `Frosh-Partial` request that is neither `GET` nor
> `HEAD` MUST name the request's method in `Frosh-Method`; one set by a
> handler MUST be removed. When a form is redirected and the final
> response carries that header, as after a `307` or `308`, the client
> runtime MUST treat it as the form's own answer and MUST NOT request its
> URL with `GET`. Without the header it is the page that a `303` led to.

> [spec:frosh:req:partials.response-parts]
> A `Frosh-Partial` response is made of parts: the head delta, each region,
> the slot snapshots, and the page state. The server MUST end each part with
> the comment `<!--frosh-part-<n>-->`, where `<n>` is 16 random hexadecimal
> digits of this response. The client MUST tell the parts apart by the
> comment that ends the response, so that no text in a region can end it or
> add another, and MUST NOT swap a response without one.

> [spec:frosh:req:partials.slot-snapshots]
> A partial response MUST carry the slot snapshots that islands in its
> regions can show, including slots nested in a slot that is still closed,
> and the state of the islands in them. It MUST leave out the slots of
> islands outside its regions.

> [spec:frosh:req:partials.layout-regions]
> A `Frosh-Partial` response MUST carry the `<Partial>` regions of the
> `_app` wrapper and the layouts around a page along with the page's own,
> rendered as they are for the full page. A `RouteConfig` that skips the
> wrapper or the layouts MUST leave their regions out.

## Client Navigation Runtime

> [spec:frosh:req:partials.client-nav]
> Within any subtree opting into `f-client-nav` (unless a nearer ancestor
> sets `f-client-nav="false"`), `js/runtime.js` MUST intercept link
> clicks, GET and POST form submissions, and back/forward history
> traversals (via the Navigation API with click, submit, and `popstate`
> fallback) and request partial HTML with `Frosh-Partial: true`.

> [spec:frosh:req:partials.landing+1]
> A client navigation MUST end where the browser's own would.
>
> The address MUST become the one the response came from. After a
> redirect that is where it led, with the fragment asked for. A request
> through `f-partial` is an exception when it is a `GET`, or a form sent
> on with `307` or `308`: the address MUST stay that of the link or
> form. The address MUST NOT change before the response is known to be
> usable.
>
> A response MUST be swapped in, whatever its status code, when it is
> `text/html` from the page's own origin and holds a region the page
> has. No other response may leave the old page under the new address.
> When it answers a `GET`, or a `GET` gets no answer, the browser MUST
> load the address in full, also when that differs from the open page's
> by its fragment alone.
>
> A `POST` MUST NOT be sent again. A text response to it MUST be shown
> as it came, in place of the page, and any other MUST be saved as a
> file. With no answer, or an empty one (`204`), the page stays as it
> is.

> [spec:frosh:req:partials.failed-swap]
> An error while a response is swapped in MUST reach the console, with the
> address that was asked for. It MUST NOT leave parts of two pages under the
> new address: the browser MUST load that address in full, but MUST NOT end
> a newer navigation with it. A `POST` whose answer has no address of its own
> cannot be asked for again, so the page then stays as it is. So it does when
> regions fail to load without a new address.

> [spec:frosh:req:partials.navigation-order+3]
> Starting a navigation MUST cancel the one in progress, and a response
> that arrives after a newer navigation has taken its place MUST NOT
> change the page or the address. A page gone back to that has to be
> reloaded MUST NOT be while a newer navigation may still bring another
> one, or a file: the reload would end either. That includes links and
> forms that the browser follows itself, also without the Navigation API,
> where only a script that sets the location goes unseen. Browsers do not
> tell when a link has led to a file or to nothing, so after such a link
> the page MAY stay as it is until the next navigation. The loading state
> MUST last until no request is in flight.

> [spec:frosh:req:partials.form-submission+1]
> Client navigation MUST send a form as the browser would: a GET form's
> fields as the query, a POST form's urlencoded unless it asks for
> `multipart/form-data`, the submit button's name and value included, and
> the button's `formaction`, `formmethod`, `formenctype`, `formtarget`
> and `f-partial` ahead of the form's own attributes. A GET form's fields
> MUST also reach its `f-partial` URL. The browser keeps what is not a
> navigation of this page, and what a script cannot do: links and forms aimed
> at another window, downloads, dialogs, `text/plain` forms, forms that are
> sent in another encoding than UTF-8, and events a script has prevented.

> [spec:frosh:req:partials.form-field-names+2]
> A form has a property for each of its fields, and the document one for each
> image, form and frame with a `name`. It hides what the form or the document
> has from the DOM under the same name, such as `getAttribute` or `body`. The
> client runtime, the scripts that Frosh writes into a page, and what Frosh
> itself does in the WASM module, MUST work whatever these are called: also
> with a form that is submitted, that is in a region or has one in it, that
> is around an island or in one, and that is the wrapper of one.

> [spec:frosh:req:partials.f-partial-without-address]
> A click on a link without `href`, or on a button that submits no form,
> MUST swap in the regions its `f-partial` URL answers with and leave the
> address and the history as they are. The responses to several such
> clicks MUST be swapped in the order of the clicks, and dropped once the
> page has changed.

> [spec:frosh:req:partials.history-entries+2]
> A traversal MUST show the regions as a load of the entry's URL would:
> `append` and `prepend` regions are replaced. The browser has changed
> the address by then, so an entry whose URL now redirects, or whose
> response cannot be swapped in, MUST be reloaded. An entry made by
> following a fragment link on a page belongs to that page; moving
> between the two MUST NOT request it again.

> [spec:frosh:req:partials.scroll-and-focus]
> Once a navigation's page is in place, and inside its view transition if
> it has one, the runtime MUST scroll to the target of the address's
> fragment or else to the top, and on a traversal to where the entry was
> left. Focus MUST start over as on a page load, except in an element the
> swap left in the document, other than the link or button that was
> activated. A reload MUST be left to the browser.

> [spec:frosh:req:partials.swap-modes-and-head+3]
> Upon receiving a partial response, `js/runtime.js` MUST update every
> matching `<Partial>` region according to its `replace`, `append`, or
> `prepend` mode, apply `<Head>` delta updates to `document.head`, and
> boot newly inserted Rust and JavaScript islands, those in slots
> included. Each MUST boot with the state of the response it came in, also
> when it was swapped in before the WASM module had loaded, and a Rust
> island MUST receive its props exactly as the server serialized them.
>
> A delta element MUST replace the one with the same key: those of
> `ssr.head-dedup`, and `http-equiv` for a `<meta>` other than a content
> security policy. One that equals an element already in the head MUST NOT
> be added again. After navigating to a page without a title of its own the
> document MUST show the title of the application shell; a response fetched
> through `f-partial` without a title leaves the title as it is.

> [spec:frosh:req:partials.page-head]
> After a navigation to a page, `document.head` MUST hold what it would
> after loading that page. The elements of the earlier page's `<Head>`s MUST
> go, unless the new page has them too, and the elements of the application
> shell that they replaced MUST return. What a script added MUST stay, and
> so MUST the elements of islands that stay on the page, even if the new
> page has one of the same key. If the response adds to a region instead of
> replacing it, the earlier page's elements without a key MUST stay as well.
> A response fetched through `f-partial` MUST only add and replace elements.

> [spec:frosh:req:partials.head-scripts+1]
> A script that a response puts in `document.head`, one from the `<Head>` of
> an island included, MUST run as it would on a load of the page, also on a
> traversal and through `f-partial`. A script without `async` or `defer`
> MUST run after the ones before it, and a `defer` or module script after
> all of those. A script that is in the head already MUST NOT run again, and
> one whose page has been left before its turn, or that a later response has
> replaced by then, MUST NOT run at all.
>
> An element with the nonce that its response's content security policy
> names MUST get the nonce that the document was loaded with, and any other
> element MUST NOT. A script file that this policy refuses on a load MUST
> NOT run because `'strict-dynamic'` trusts what the runtime adds.

> [spec:frosh:req:partials.island-reconciliation+2]
> When a partial swap replaces a region containing a live island, Rust or
> JavaScript, whose component and `data-frosh-key` match an island in the
> incoming region, the client runtime MUST preserve the existing DOM node
> and its mounted instance across the swap. The islands in a slot it shows
> are matched in the same way when the slot's content is replaced. The same
> key on another component is no match, and one live island MUST NOT stand
> in for two incoming ones. The runtime MUST cleanly unmount islands removed
> by the swap, and MUST NOT leave a JavaScript island mounted whose element
> a swap removed while it was loading.

> [spec:frosh:req:partials.kept-island-props]
> An island that a swap preserves MUST take its props and slots from the
> response, as a component does whose parent renders again: it keeps its
> state, DOM nodes and focus. A slot it shows MUST show the new content, and
> one it shows later MUST have it. A JavaScript island MUST get its new
> props through the `update` function of the object its module returned, and
> keeps the old ones if there is none. An island whose props are the same
> MUST NOT be told of them again. An island whose new props do not decode
> MUST keep the old ones, and one that fails while it takes them MUST NOT
> keep others from working; the client MUST log either with the island's
> name.

> [spec:frosh:req:partials.signal-values]
> After a client navigation, every signal in the response MUST take the
> server's value, for Rust and JS islands alike and in islands that stay on
> the page as well as in new ones. A part of the same page that arrives
> later, such as a streamed boundary, MUST adopt the live value instead. In
> both cases a Rust island MUST first render the value its HTML was rendered
> with.

> [spec:frosh:req:partials.f-partial-and-transitions]
> Links and forms declaring `f-partial="<url>"` MUST fetch partial
> content from `<url>` while updating browser history to the element's
> target URL. Swaps under `f-view-transition` MUST wrap DOM mutation in
> `document.startViewTransition()` when available and fall back to a
> direct swap otherwise.

> [spec:frosh:req:partials.indicator-and-active-links+2]
> During in-flight partial fetches, the client runtime MUST expose loading
> state through `_froshIndicator` and `data-frosh-loading` on `<html>`.
> Both SSR, in full pages and in partial responses, and post-navigation
> client updates MUST mark links matching the active URL with
> `data-current`, `data-ancestor`, and `aria-current="page"`. The active URL
> is the one in the address bar, and for SSR the one the browser requested,
> base path and mount prefixes included. Client and SSR MUST agree on which
> links match: by the path a browser resolves the link to on a page without
> a `<base>`, however it is escaped, without its query and trailing slash. A
> link that names a scheme or a host, or only a fragment, MUST NOT be
> marked. Links in a slot that opens after a navigation MUST be marked for
> the address at that time, whichever page the slot came with.

> [spec:frosh:req:partials.ancestor-aria-current]
> As in Fresh, both SSR and post-navigation client updates MUST mark a
> local link to an ancestor of the active URL with `aria-current="true"`
> beside `data-ancestor="true"`, and a client update MUST remove both from
> a link that is no longer an ancestor.
