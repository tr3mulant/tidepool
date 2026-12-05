# Laravel Rust: fit for tidepoold

Research for [#14](https://github.com/tr3mulant/tidepool/issues/14). Checked 2026-12-05 against framework commit [`e95c5c2`](https://github.com/laravel/rust-framework/tree/e95c5c2768fe0720cf6fc3d872114a3951f10648) (crate `laravel-rust` 0.2.0).

## Verdict

**Not a fit. Use plain axum + a Vite-built React app embedded in the binary.**

Laravel Rust is real, MIT-licensed, built on axum + Tokio, and can do SSE with `Last-Event-ID`, `SameSite=Strict` cookies, and child-process stdout streaming. But it fails two constraints that the alpha has already settled:

1. **No TLS in its HTTP server.** It binds a plain `TcpListener`. TLS is expected at a load balancer. [#12](https://github.com/tr3mulant/tidepool/issues/12) requires HTTPS-only with rustls in the daemon. The only workaround is `Application::into_router()` and serving it yourself, which drops the framework's server, graceful shutdown and connection limit.
2. **Not one binary by default.** At runtime the app reads `public/` (Vite build), `resources/views/` (the Inertia root view) and `storage/` from disk. An embedding path (`laravel::embed!`) exists, but it's documented only for *packages*, serves assets under `/vendor/<ns>/`, and doesn't support the app's own Vite manifest or code splitting.

It also adds problems that plain axum doesn't have. It's a 6-day-old 0.x beta whose docs warn of breaking changes. It needs `APP_KEY`, `.env` and `APP_*` env config. A production host check blocks hosts other than `APP_URL`, which matters behind `tailscale serve`. Inertia's main selling point, "no JSON API", doesn't help, because [#11](https://github.com/tr3mulant/tidepool/issues/11) already settled on a JSON `/api` plus two SSE streams. And an Inertia frontend is tied to server-rendered root views, which makes the later Tauri shell harder.

## Does it exist, and what is it?

Yes. It's an official Laravel project, not a community port.

| Fact | Evidence |
|---|---|
| First beta announced 2026-12-01 by Taylor Otwell | [Introducing Laravel Rust](https://laravel.com/blog/introducing-laravel-for-rust) |
| "currently in beta. Releases before 1.0 may include breaking changes to APIs and configuration." | [Installation docs](https://laravel.com/rust/docs/installation) |
| Crate `laravel-rust`: 0.1.0 published 2026-11-29, 0.2.0 on 2026-12-04, 8 releases in 6 days, MIT, MSRV Rust 1.99 | [crates.io API](https://crates.io/api/v1/crates/laravel-rust) |
| Framework source: [laravel/rust-framework](https://github.com/laravel/rust-framework). Repo created 2026-10-05, MIT, ~1k stars, 353 open issues, last pushed 2026-12-05 | `gh api repos/laravel/rust-framework` |
| App skeleton: [laravel/rust](https://github.com/laravel/rust). Its default deps are `laravel-rust = { version = "0.2", features = ["database-postgres", "redis", "sqs"] }` | skeleton `Cargo.toml` |
| "built on Axum and Tokio" | [Installation docs](https://laravel.com/rust/docs/installation) |
| A "stable after ~6–8 weeks" timeline appears only in third-party search summaries | **unverified**: not found in a primary source |

The docs are extensive (about 70 guides in [`docs/`](https://github.com/laravel/rust-framework/tree/0.x/docs) and on [laravel.com/rust/docs](https://laravel.com/rust/docs)). The project is clearly very actively maintained, but it's six days old in public.

## Checked against each constraint

### SSE with `Last-Event-ID` replay ([#11](https://github.com/tr3mulant/tidepool/issues/11)): supported

- `EventStream::channel(async |sender| …)` or `EventStream::new(stream)` produce `text/event-stream`, with a keep-alive comment every 15 s ([Responses → Event streams](https://laravel.com/rust/docs/responses#event-streams)).
- `Event::new(name, data).id(..)` sets the SSE `id:`. The source doc comment says: "A browser that reconnects sends the last ID it received in the `Last-Event-ID` header, so the stream can resume after that event" ([`crates/http/src/http/sse.rs`](https://github.com/laravel/rust-framework/blob/0.x/crates/http/src/http/sse.rs) L258–264). The public docs page doesn't mention `.id()`. Reading the header is ordinary request-header access.
- Default quirk: it sends a final `update` event containing `</stream>`, which can be overridden with `.end_with(Event::new("end", …))` or `.without_end_event()`. That fits #11's `end` event.
- On shutdown, "event streams close immediately so browsers reconnect" ([Deployment](https://laravel.com/rust/docs/deployment#stopping-gracefully)).

Plain axum has the same thing natively: `axum::response::sse::{Sse, Event, KeepAlive}`. Laravel's type wraps it (`.keep_alive(KeepAlive::new()…)` in `sse.rs`).

### HTTPS: built-in rustls, cert flags, self-signed ([#12](https://github.com/tr3mulant/tidepool/issues/12)): **not supported, blocker**

- `Application::serve` does `tokio::net::TcpListener::bind(address)` and serves plain HTTP ([`src/foundation/console.rs`](https://github.com/laravel/rust-framework/blob/0.x/src/foundation/console.rs) ~L196–210).
- The only rustls server code in the framework is in the Reverb WebSocket crate (`REVERB_SERVER_TLS_KEY`, [`crates/reverb/src/reverb/tls.rs`](https://github.com/laravel/rust-framework/blob/0.x/crates/reverb/src/reverb/tls.rs)).
- The docs assume an external terminator: "Most production servers sit behind a load balancer that handles HTTPS" ([Deployment → Behind a load balancer](https://laravel.com/rust/docs/deployment#behind-a-load-balancer)).
- Escape hatch: `Application::into_router() -> axum::Router`, documented in source as "to serve the application yourself" ([`src/foundation/mod.rs`](https://github.com/laravel/rust-framework/blob/0.x/src/foundation/mod.rs) ~L324). You'd then wrap it in `axum-server`/`tokio-rustls` yourself, which is exactly the plain-axum work, plus re-implementing the framework's shutdown and connection-limit handling. **Unverified**: whether everything else (ticks, `finish`) still behaves correctly outside `serve`.

### `SameSite=Strict; HttpOnly; Secure` cookie: supported

- `Cookie::new(..).same_site(SameSite::Strict).secure(true).http_only(true)`. `HttpOnly` is on by default. Path/Domain/Secure/SameSite defaults come from session config ([Cookies → attributes](https://laravel.com/rust/docs/cookies#cookie-attributes)).
- Cookies on `web` routes are encrypted with `APP_KEY`, so tidepoold would have to generate and persist an `APP_KEY` as well as its setup token. Routes in the `api` group send cookies unencrypted.
- The default session driver is `cookie` when `SESSION_DRIVER` is unset. New apps use `database` ([`docs/session.md`](https://github.com/laravel/rust-framework/blob/0.x/docs/session.md)). tidepool's token→cookie scheme doesn't need either.
- **Friction:** in production, "Laravel answers only requests for the host in your `APP_URL` and its subdomains, and other hosts get a `400`" ([`docs/middleware.md`](https://github.com/laravel/rust-framework/blob/0.x/docs/middleware.md), trusting hosts). #12 deliberately has *no* Host allow-list, and under `tailscale serve` the Host header is the tailnet name. You'd have to call `trust_hosts([...])` or override it. **Unverified**: what Host `tailscale serve` forwards to the backend.
- Web routes also get CSRF middleware ([csrf docs](https://laravel.com/rust/docs/csrf)). It's redundant given `SameSite=Strict`, but harmless.

### Bind 127.0.0.1 with `--listen`: partly supported

- The default bind is `127.0.0.1:8000`, set through `SERVER_HOST`/`SERVER_PORT` env vars ([Deployment → Running the server](https://laravel.com/rust/docs/deployment#running-the-server)). #12 wants a `--listen` CLI flag. That means a custom console command or your own `main` calling `serve(addr)`. **Unverified** how cleanly the default `run()` CLI takes extra flags.

### Long-lived child-process stdout ([#6](https://github.com/tr3mulant/tidepool/issues/6)): supported

- It's Tokio underneath, so `tokio::process` works. Laravel also ships `laravel::process::Process`: `.forever().start()`, then `.chunks()` (an async output stream), `.stop(grace)`, `.signal(..)`, and the child process group is killed on drop ([`docs/processes.md`](https://github.com/laravel/rust-framework/blob/0.x/docs/processes.md)).
- `chunks()` delivers raw chunks, not lines. JSONL needs line buffering, and the docs don't say whether stdout and stderr come separately (#6 treats them differently). Plain `tokio::process` + `BufReader::lines()` on each pipe fits #6 directly.
- Docs prefer `laravel::task` over `tokio::spawn` so that app context propagates ([`docs/tasks.md`](https://github.com/laravel/rust-framework/blob/0.x/docs/tasks.md)). That's a framework coupling for daemon-internal tasks.

### One binary: **not by default, blocker**

- "The binary holds your Rust code, but your application still reads a few directories while it runs": `public/` (Vite output in `public/build/`), `resources/views/` (root view), `storage/`, plus `bootstrap/ssr/` if SSR is used. Start it from that directory or set `APP_BASE_PATH` ([Deployment → What goes on the server](https://laravel.com/rust/docs/deployment#what-goes-on-the-server)).
- Inertia caches the root view and the Vite manifest from disk at startup ([Inertia → root view](https://laravel.com/rust/docs/inertia#the-root-view)). SSR needs a separate `node bootstrap/ssr/app.js` process ([Installation](https://laravel.com/rust/docs/installation#running-in-production)).
- Migrations *are* compiled into the binary (blog).
- Embedding: `laravel::embed!("dir")` with `views.namespace(..)` and `routing().assets(ns, ..)` serves files under `/vendor/<ns>/`. It's documented for **packages**, with a Vite config that disables code splitting and uses fixed filenames ([`docs/packages.md`](https://github.com/laravel/rust-framework/blob/0.x/docs/packages.md) → Assets). **Unverified**: whether an app can use this for its own Inertia root view and Vite entry. If it can, that's off the documented path.

### Tauri shell wraps the same frontend: worse with Inertia

- Inertia pages need the server for the first HTML (root view) and for every navigation (`X-Inertia` JSON). The frontend can't be bundled as static files on its own. The Tauri webview would have to load the daemon's URL. **Unverified**: Tauri 2 `frontendDist` accepting a remote URL. Not checked against Tauri docs.
- A static React SPA that talks to `/api` + SSE can either be bundled into Tauri or loaded from the daemon. Either way, it's the same artifact the daemon embeds.

## How Inertia + React builds and is served

`laravel new --rust` scaffolds React + TypeScript + Tailwind + [Vite Plus](https://viteplus.dev/). `laravel dev` runs the app, a queue worker and the Vite dev server with HMR. Production is `npm run build` → `public/build/` + manifest, then `cargo build --release`. The root view `resources/views/app.html` (MiniJinja) emits `{{ vite(...) }}` tags from the manifest. Handlers return `inertia::render("Page", props!{..})`. Assets are served from disk, not embedded ([Installation](https://laravel.com/rust/docs/installation), [Inertia](https://laravel.com/rust/docs/inertia)).

## Cost over plain axum + embedded static frontend

| | Laravel Rust | axum + Vite React embedded |
|---|---|---|
| TLS in-process (rustls, cert flags, self-signed) | no; DIY via `into_router` | `axum-server` + rustls, or `tokio-rustls` + `rcgen`, written once |
| One binary | no (needs `public/`, `resources/views/`) | yes (`include_dir`/`rust-embed`, or `build.rs`) |
| SSE + `Last-Event-ID` | yes | yes (`axum::response::sse`) |
| Strict cookie | yes, plus mandatory `APP_KEY` and encryption | yes (`axum-extra` cookies, or set the header) |
| Config | `.env` / `APP_*` / `SERVER_*` env | CLI flags as #12 specifies |
| Host check | on in production, has to be turned off for tailnet | none, per #12 |
| Stability | 0.x beta, 8 releases in 6 days, breaking changes allowed | axum is mature |
| Inertia value | none: #11 already settled on JSON `/api` + SSE | — |
| Tauri reuse | frontend needs the server to render | same static bundle |
| Dep weight | whole framework (sqlx, minijinja, inertia, queues…). Default features are `inertia`, `minijinja`; DB is opt-in | axum, tower, rustls |

## Blockers, summarised

1. No in-process TLS ([#12](https://github.com/tr3mulant/tidepool/issues/12)).
2. Assets and views read from disk, so it doesn't ship as one binary.
3. The production Host check contradicts #12's "no Host allow-list" decision and would break `tailscale serve` without a workaround.
4. Pre-1.0 beta with explicit breaking-change warnings, one week old.

None of these are unfixable, but every fix means either stepping outside the framework or working against its defaults. Neither the SSE nor the cookie support saves anything compared with axum.
