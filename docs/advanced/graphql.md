# GraphQL

Frosh has no GraphQL layer of its own. Serve an API with [`async-graphql`](https://docs.rs/async-graphql) from an ordinary route, and query one with any HTTP client that builds for both the server and WASM, such as `reqwest`.

## Serving an API

Add the server-only dependencies:

```toml
[target.'cfg(not(target_arch = "wasm32"))'.dependencies]
async-graphql = { version = "7.2", default-features = false }
async-graphql-poem = "7.2"
futures-util = "0.3"
```

Build the schema once and keep it in your `AppState`. A `Schema` is cheap to clone. This one lists posts, adds one, and counts seconds in a subscription:

```rust
// src/state.rs
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_graphql::{Context, Object, Schema, SimpleObject, Subscription};
use futures_util::{Stream, stream};

type Store = Arc<Mutex<Vec<Post>>>;

#[derive(Clone, SimpleObject)]
struct Post {
    id: usize,
    title: String,
}

pub struct Query;

#[Object]
impl Query {
    async fn posts(&self, ctx: &Context<'_>, first: usize) -> Vec<Post> {
        let posts = ctx.data_unchecked::<Store>().lock().unwrap();
        posts.iter().take(first).cloned().collect()
    }
}

pub struct Mutation;

#[Object]
impl Mutation {
    async fn add_post(&self, ctx: &Context<'_>, title: String) -> Post {
        let mut posts = ctx.data_unchecked::<Store>().lock().unwrap();
        let id = posts.len();
        posts.push(Post { id, title });
        posts[id].clone()
    }
}

pub struct Feed;

#[Subscription]
impl Feed {
    async fn ticks(&self) -> impl Stream<Item = i64> {
        stream::unfold(0, |tick| async move {
            tokio::time::sleep(Duration::from_secs(1)).await;
            Some((tick, tick + 1))
        })
    }
}

#[derive(Clone)]
pub struct AppState {
    pub schema: Schema<Query, Mutation, Feed>,
    pub api_url: String,
}

impl Default for AppState {
    fn default() -> Self {
        let schema = Schema::build(Query, Mutation, Feed)
            .limit_depth(12)
            .limit_complexity(500)
            .data(Store::default())
            .finish();
        Self {
            schema,
            api_url: "http://127.0.0.1:8000/graphql".to_owned(),
        }
    }
}
```

One route file serves queries and mutations over `POST`, and subscriptions over WebSocket:

```rust
// src/routes/graphql.rs
use async_graphql::http::ALL_WEBSOCKET_PROTOCOLS;
use async_graphql_poem::{GraphQLProtocol, GraphQLResponse, GraphQLWebSocket};
use frosh::poem::error::BadRequest;
use frosh::poem::http::StatusCode;
use frosh::poem::{FromRequest, IntoResponse};
use frosh::prelude::*;

use crate::state::AppState;

const MAX_BODY: usize = 256 * 1024;

fn is_json(content_type: &str) -> bool {
    let essence = content_type.split(';').next().unwrap_or_default().trim();
    essence.eq_ignore_ascii_case("application/json")
}

pub async fn post(mut ctx: Context<AppState>) -> RouteResult {
    if !ctx.req().content_type().is_some_and(is_json) {
        let status = StatusCode::UNSUPPORTED_MEDIA_TYPE;
        return Err(HttpError::new(status, "expected application/json").into());
    }
    let body = ctx.req_mut().take_body().into_bytes_limit(MAX_BODY).await?;
    let request: async_graphql::Request = serde_json::from_slice(&body).map_err(BadRequest)?;
    let response = ctx.state().schema.execute(request).await;
    Ok(GraphQLResponse(response).into_response())
}

pub async fn get(ctx: Context<AppState>) -> RouteResult {
    let protocol = GraphQLProtocol::from_request_without_body(ctx.req()).await?;
    let schema = ctx.state().schema.clone();
    ctx.upgrade_with_protocols(ALL_WEBSOCKET_PROTOCOLS, move |socket| {
        GraphQLWebSocket::new(socket, schema, protocol).serve()
    })
    .await
}
```

Register the [`csrf` middleware](security.md#csrf-protection-csrf) on any app whose API relies on cookies.

Three details keep other sites from acting as your signed-in users:

- **Mutations run over `POST` only.** `csrf` does not check `GET`, and `async-graphql-poem`'s ready-made `GraphQL` endpoint and `GraphQLRequest` extractor execute mutations from a `GET` query string.
- **The body must be `application/json`.** Browsers send `text/plain` to other origins without a CORS preflight, and `async-graphql-poem` parses it as JSON.
- **Subscriptions upgrade through `ctx.upgrade_with_protocols`,** which checks `Origin`. `async-graphql-poem`'s `GraphQLSubscription` endpoint does not.

A subscription result over 4 MiB needs a higher [`WsLimits::max_write_buffer_size`](websockets-and-observability.md#limits-ctxwith_ws_limits).

## Querying an API

A small helper works in route handlers and in islands. Declare it in `src/lib.rs` with `pub mod gql;`. `reqwest` uses `fetch` in the browser, where it needs an absolute URL:

```toml
[dependencies]
reqwest = { version = "0.13", features = ["json"] }
```

```rust
// src/gql.rs
use std::sync::LazyLock;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

static CLIENT: LazyLock<reqwest::Client> = LazyLock::new(reqwest::Client::new);

#[derive(Deserialize)]
struct Reply<T> {
    data: Option<T>,
    #[serde(default)]
    errors: Vec<ReplyError>,
}

#[derive(Deserialize)]
struct ReplyError {
    message: String,
}

pub async fn query<T: DeserializeOwned>(
    api: &str,
    query: &str,
    variables: Value,
) -> Result<T, String> {
    let response = CLIENT
        .post(api)
        .json(&json!({ "query": query, "variables": variables }))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|err| err.to_string())?;
    let reply: Reply<T> = response.json().await.map_err(|err| err.to_string())?;
    match reply.data {
        Some(data) if reply.errors.is_empty() => Ok(data),
        _ => Err(reply
            .errors
            .into_iter()
            .map(|err| err.message)
            .collect::<Vec<_>>()
            .join("; ")),
    }
}
```

GraphQL reports most failures in `errors` with a `200` status, so check it as well as the HTTP status. This helper treats a partial reply as a failure.

### Before Rendering

Await the query in a page or handler, and pass the result to islands as props:

```rust
// src/routes/posts.rs
use frosh::prelude::*;
use serde_json::json;

use crate::gql;
use crate::islands::posts::{POSTS, PostList, Posts};
use crate::state::AppState;

pub async fn page(ctx: Context<AppState>) -> Element {
    let api = ctx.state().api_url.clone();
    match gql::query::<Posts>(&api, POSTS, json!({ "first": 2 })).await {
        Ok(Posts { posts }) => rsx! { PostList { api, initial: posts } },
        Err(err) => rsx! { p { class: "error", "Could not load posts: {err}" } },
    }
}
```

When the API is served by the same app, skip HTTP and call `ctx.state().schema.execute(...)`.

To continue the request's trace upstream, send `ctx.trace_context().map(|trace| trace.to_traceparent())` as the `traceparent` header.

### From an Island

Start from the server's data and query again only when the user asks for more:

```rust
// src/islands/posts.rs
use frosh::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::gql;

pub const POSTS: &str = "query Posts($first: Int!) { posts(first: $first) { id title } }";

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Post {
    pub id: i32,
    pub title: String,
}

#[derive(Deserialize)]
pub struct Posts {
    pub posts: Vec<Post>,
}

#[island]
pub fn PostList(api: String, initial: Vec<Post>) -> Element {
    let mut posts = use_signal(|| initial.clone());
    let mut error = use_signal(String::new);
    let load_more = move |_| {
        let api = api.clone();
        async move {
            let first = posts.read().len() + 2;
            match gql::query::<Posts>(&api, POSTS, json!({ "first": first })).await {
                Ok(reply) => posts.set(reply.posts),
                Err(err) => error.set(err),
            }
        }
    };
    rsx! {
        ul { for post in posts.read().iter() { li { key: "{post.id}", "{post.title}" } } }
        button { onclick: load_more, "Load more" }
        p { class: "error", "{error}" }
    }
}
```

For data the page can do without at first, use `use_resource` in the island. The server renders its loading state without running the query, and the browser runs it after hydration. Do not combine it with a server-fetched prop, or the browser fetches the same data again.

Two middlewares affect browser queries:

- **`csp`:** `default-src 'self'` blocks an API on another origin. Add it to `connect-src`, with both its `https:` and `wss:` URLs if you use subscriptions.
- **`csrf` with `require_token(true)`:** the token cookie is `HttpOnly`, so pass `ctx.csrf_token()` to the island as a prop and send it as the `x-csrf-token` header.

### Subscriptions From an Island

Open the socket with the `graphql-transport-ws` subprotocol. This example uses `gloo-net`:

```toml
[target.'cfg(target_arch = "wasm32")'.dependencies]
futures-util = "0.3"
gloo-net = { version = "0.7", default-features = false, features = ["websocket"] }
```

```rust
// src/islands/ticker.rs
use frosh::prelude::*;

#[cfg(browser)]
async fn follow(socket: &str, query: &str, mut on_data: impl FnMut(serde_json::Value)) {
    use futures_util::{SinkExt, StreamExt};
    use gloo_net::websocket::{Message, futures::WebSocket};
    use serde_json::json;

    let Ok(mut socket) = WebSocket::open_with_protocol(socket, "graphql-transport-ws") else {
        return;
    };
    let init = json!({ "type": "connection_init" });
    if socket.send(Message::Text(init.to_string())).await.is_err() {
        return;
    }
    while let Some(Ok(Message::Text(text))) = socket.next().await {
        let message: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
        let answer = match message["type"].as_str() {
            Some("connection_ack") => {
                json!({ "id": "1", "type": "subscribe", "payload": { "query": query } })
            }
            Some("ping") => json!({ "type": "pong" }),
            Some("next") => {
                on_data(message["payload"]["data"].clone());
                continue;
            }
            _ => return,
        };
        if socket.send(Message::Text(answer.to_string())).await.is_err() {
            return;
        }
    }
}

#[island]
pub fn Ticker(socket: String) -> Element {
    let latest = use_signal(|| 0i64);
    use_future(move || {
        let socket = socket.clone();
        async move {
            #[cfg(browser)]
            follow(&socket, "subscription { ticks }", |data| {
                let mut latest = latest;
                latest.set(data["ticks"].as_i64().unwrap_or_default());
            })
            .await;
            #[cfg(server)]
            let _ = socket;
        }
    });
    rsx! { output { "{latest}" } }
}
```

Run it in `use_future`, which closes the socket when a partial navigation removes the island. A task started with `wasm_bindgen_futures::spawn_local` outlives the island and keeps its subscription open. The example does not reconnect after a dropped connection.
