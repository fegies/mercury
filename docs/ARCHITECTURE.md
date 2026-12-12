# Project Mercury — Architecture

Self-hosted auction platform for organization-internal auctions. Users browse and bid on auctions; admins create and manage them.

The backend is the **Rust webshell** (`backend-rs/`), ported from the original ASP.NET Core implementation — see `docs/PORT-STATUS.md` for the port tracker and the deliberate divergences. The frozen `backend/` tree stays in the repo only as the historical reference: it is not the operative backend, new work never touches it, and it is slated for deletion once the port is fully retired. Its OpenAPI spec path (`backend/webshell/openapi/webshell_backend.json`) is the one exception — the Rust generator still writes the published client contract there (see the API client section).

## Tech Stack

| Layer | Technology | Version |
|---|---|---|
| Frontend | SvelteKit + Svelte 5 (runes) | 3.0 / 5.57 |
| UI | Skeleton UI (Rocket theme) + Tailwind CSS 4 | 3.1 / 4.1 |
| Backend | Rust + axum + tokio (workspace `backend-rs/`) | Rust 2024 edition |
| Database | PostgreSQL via tokio-postgres + deadpool (single event-sourced `app_events` table) | 16+ (verified 16, 17, 18) |
| Auth | OIDC (openidconnect crate) + signed session cookie | — |
| API Client | @hey-api/openapi-ts (auto-generated) | 0.99.0 (pinned) |
| E2E | Playwright journey in a NixOS VM (`tests/`) | — |
| Dev Env | Nix flakes + devenv + direnv | — |

## Project Layout

| Directory | Purpose |
|---|---|
| `backend-rs/wellspring/` | DCB engine — event/decision/selector traits, evaluate loop |
| `backend-rs/appcore/` | Domain — events, evaluators, aggregate folds, selectors, read models, deadline scheduler |
| `backend-rs/wellspring-store-postgres/` | PostgreSQL event store — schema, selector→SQL compilation, commit check, binary COPY |
| `backend-rs/webshell/` | Webshell host — endpoints, auth/session, rate limit, static+proxy, bus, expiry & live workers, OpenAPI generator |
| `frontend/src/lib/` | Shared code — API client, components, types, live stream |
| `frontend/src/routes/` | SvelteKit file-based routing |
| `nix/` | Nix packaging (container image) |
| `tests/` | Nix system tests (container smoke test, Playwright e2e) |
| `backend/` | Frozen ASP.NET Core reference (historical, slated for deletion) |

## Backend Architecture

### Crates

| Crate | Purpose |
|---|---|
| `wellspring` | Store-agnostic DCB core: `Event`/`Aggregate`/`EventSelector`/`Decision` traits and the evaluate loop (gather → decide → commit, retry on conflict) |
| `appcore` | The domain: event types, the nine evaluators (`evaluators.rs`), aggregate state folds (`state.rs`), selectors (`selectors.rs`), read models (`queries.rs`), the pure `DeadlineScheduler` (`scheduler.rs`) |
| `wellspring-store-postgres` | The `PostgresStore`: `app_events` schema, compiles selectors to SQL, executes the append consistency check, inserts via binary `COPY` |
| `webshell` | Everything HTTP: axum router, auth/session/rate limit, static assets + reverse proxy, the store-dispatch worker, the app bus, expiry and live workers, the OpenAPI generator (`bin/openapi.rs`) |

### Bootstrap (`webshell/src/main.rs`)

Startup sequence:
1. Initialize tracing (env filter, `info` default)
2. `AppConfig::from_env()` — all configuration is read from validated `MERCURY_*` environment variables; the server exits with a name-the-variable error when a required one is missing (full contract in `docs/DEPLOYMENT.md`)
3. Build the deadpool connection pool on `MERCURY_DATABASE_URL` and ensure the `app_events` schema (`wellspring_store_postgres::create_schema`)
4. Build `FsImageStorage` (`MERCURY_IMAGE_STORAGE_BASE_PATH`), a no-redirect reqwest client, and the OIDC client from provider discovery (metadata, JWKS, end-session endpoint)
5. Select the `UserProvisioner` by `MERCURY_OIDC_PROVIDER_TYPE` (Zitadel / Entra / Generic)
6. Start the store-dispatch worker (`StoreHandle::start`) and assemble `AppState` (store, bus, live hub, shutdown watch, OIDC, provisioner, image storage, config)
7. Spawn the expiry worker and the live bridge — both subscribe to the bus **before** the server binds, so no committed event can slip between subscription and the reads the workers perform
8. Bind the listener and serve with axum's graceful shutdown; SIGTERM/SIGINT fire a watch that ends open stream bodies (axum only completes a connection when its response body finishes)

### Request pipeline (`webshell/src/lib.rs`)

The `/api` subtree is a nested router scoped with the session and rate-limit middleware; nesting (instead of merging) keeps unmatched `/api/*` answered with the webshell's own 404 instead of falling through to the proxy.

| Route | Method | Auth | Purpose |
|---|---|---|---|
| `/api/healthz` | GET | Anonymous | Liveness probe (plain-text `ok`) |
| `/api/login` | GET | Anonymous/sign-in | Starts (or resumes) the OIDC flow; `return_to` must be a local URL |
| `/api/signin-oidc` | GET | Anonymous | OIDC callback: code exchange, provisioning, session stamp |
| `/api/logout` | POST | User | Clears the session cookie; `?idp=1` also redirects to the IdP's end-session URL |
| `/api/userinfo/me` | GET | User | Current user + admin flag |
| `/api/auctions` | GET/POST | User / Admin | Listing (open auctions + a `MERCURY_LISTING_RECENTLY_CLOSED_DAYS` closed window — a deliberate divergence from the reference's unlimited listing) + create |
| `/api/auctions/{id}` | GET/PATCH | User / Admin | Detail + edit |
| `/api/auctions/{id}/bid` | POST | User | Place a maximum bid |
| `/api/auctions/{id}/extend-close` | POST | Admin | Push the closure time later |
| `/api/auctions/{id}/images` | POST | Admin | multipart image upload |
| `/api/auctions/{id}/images/{image_id}` | GET/DELETE | User / Admin | Serve / delete an image |
| `/api/auctions/{id}/close` | POST | Admin | Manual close + winner |
| `/api/auctions/{id}/cancel` | POST | Admin | Cancel |
| `/api/profilepictures/{id}` | GET | User | Serves stored profile pictures |
| `/api/events/stream` | GET | User | Live SSE stream |

Pipeline order: `session` layer (signed cookie load) → rate-limit middleware → absolute-expiry restore middleware → handler. Outside `/api`, the router serves the SvelteKit client build's `/_app/immutable` assets directly from `MERCURY_STATIC_ROOT` (precompressed `.gz`/`.br`, immutable cache headers) and reverse-proxies everything else to `MERCURY_FRONTEND_URL` (streaming body pass-through, forwarded headers settled per `docs/DEPLOYMENT.md`). The reverse proxy replaced the in-container nginx of the pre-port deployment.

Request bodies are capped at 30 MiB (pairs with the frontend's `BODY_SIZE_LIMIT=30M`), and an outermost `security_headers` middleware stamps the baseline (`nosniff`, `referrer-policy`, `X-Frame-Options: DENY`) on **every** response — static, proxied, API, 404.

### Store dispatch (`webshell/src/store.rs`)

Every store operation runs on one dedicated worker thread:

- The thread drives a `LocalSet` runtime and consumes jobs from an mpsc queue; each job checks a pooled connection out of the pool.
- Handler futures are deliberately `!Send` (they hold `&dyn` selector borrows), so they stay on the worker's `LocalSet`; only the finished outcome crosses back over a oneshot channel.
- Two error worlds share the dispatch: read models map to `WebshellError`, decision evaluations to the `EvalOutcome` (`Result<Result<T, InvariantViolation>, EvalError>`) shape that the expiry worker interprets.

Handlers never touch the pool or `PostgresStore` directly — they call the `StoreHandle` methods, which dispatch one query or one evaluator per pooled connection.

### Domain model and DCB event sourcing

**Events** (11 types in `appcore/src/events.rs`, camelCase JSON payloads): `AuctionCreated`, `AuctionUpdated`, `AuctionImagesAdded`, `AuctionImagesRemoved`, `AuctionClosed` (reason `Manual` \| `Expired`, winner + price), `AuctionCloseExtended`, `AuctionCancelled`, `BidPlaced`, and the user set `UserCreated` / `UserUpdated` / `UserRoleChanged`. `UserCreated` is the identity→user link record keyed on `(oid_iss, oid_sub)`; the other user events key on `user_id` alone.

**Folding:** `appcore/src/state.rs` implements the `Aggregate` folds — `AuctionState` (title, closure, images, per-bidder maxima, winner), `UserState`, plus the read-model aggregates (`ListingState`, `CatalogState`, `OutbidReconstruction`, `DistinctBidders`). `appcore/src/evaluators.rs` holds the domain decisions — create/update/add-images/remove-images/extend-close/close/cancel/bid for auctions (each implementing the `AuctionDecision` shim over `AuctionState`) and `ProvisionUser` for users — with their invariant checks (e.g. the 0.50 minimum bid increment from `AuctionConfig`); `queries.rs` defines the read models (listing ids, open auctions, `AuctionSummary`, outbid reconstruction, distinct bidders, user state, identity lookup).

**Evaluate loop:** `wellspring::evaluate_event_async` runs gather (compiled selectors over the store) → decide → conditional append, retrying on concurrency conflicts (up to 10 commit attempts and 10 selector expansions). The full scheme — selectors, consistency boundaries, the locking/digest mechanics of the append check — lives in [`events/dynamic-consistency-boundary.md`](events/dynamic-consistency-boundary.md); the auction lifecycle it realizes in [`events/auction-lifecycle.md`](events/auction-lifecycle.md).

**Read-scoping rule:** a read over unrestricted event history almost always has a more targeted formulation — narrow the event types to those that answer the question and let dimension clauses do the elimination (e.g. the `ListingSelector` behind the listing window, the `AuctionLifecycleSelector` reconcile scan). A full-history fold is for migrations, not request or background paths.

### Auction expiry worker (`appcore/src/scheduler.rs`, `webshell/src/expiry.rs`)

- `DeadlineScheduler` is pure: `now` is a parameter, the map is the deadline authority (latest-wins `schedule` / `remove`), a heap accelerates pickup, stale self-clearing entries are skipped, and far-future deadlines cap at a 24 h wake (`WAKE_CAP`).
- The worker loop: subscribe to the bus → startup reconcile over `queries::open_auctions` (re-arms everything still open after a restart) → `select!` over the bus arm (`AuctionCreated`/`AuctionCloseExtended` schedule, closed/cancelled remove; a lagged receiver re-reconciles) and the wake arm.
- `handle_due` closes a matured auction by evaluating `CloseAuction` with reason `Expired`: committed → emit the store's committed `AuctionClosed` post-commit on the bus (the evaluator computed winner and price), benign rejection (lost the race to a manual close/cancel) → dismiss, store fault → re-arm 10 s later so the auction is never stranded open (still accepting bids) until the next restart.

### Live events (`webshell/src/bus.rs` → `live.rs` → `frontend/src/lib/live.ts`)

In-process fan-out of committed domain events to connected browsers over `GET /api/events/stream`. Four pieces, single-instance by design (same as the in-memory bus):

1. **App bus** (`BusHandle`) — a 1024-slot tokio broadcast channel over `Arc<DecodedEvent>`; emitting to nobody is a silent no-op, lag is surfaced as `Lagged`. `bus.rs` pins the bus contract with tests (order, lag semantics, cloned-handle sharing). Post-commit emissions happen at **six call sites**: five in `auctions.rs` — `create` → `AuctionCreated` (consumed by the expiry scheduler; the bridge ignores it), `extend-close` → `AuctionCloseExtended`, `close` → `AuctionClosed`, `cancel` → `AuctionCancelled`, `bid` → `BidPlaced` — plus the expiry worker's expired close → `AuctionClosed`.
2. **Live bridge** — one task subscribed to the bus (`live::spawn`); broadcasts an `AuctionUpdated` ping on `BidPlaced`/`AuctionClosed`/`AuctionCancelled`/`AuctionCloseExtended` and pushes targeted `Notification` toasts (outbid to the prior leader, won to the winner, cancelled to every distinct bidder). Admin edits and image changes are deliberately not broadcast. It reads nothing while no client is connected; the per-event facts (previous leader, bidders, title) come from store-scoped reads (`outbid_reconstruction`, `distinct_bidders`, `auction_state`) that log-and-skip on fault.
3. **Connection hub** (`LiveEventHub`) — registry of per-connection bounded channels (capacity 64); a stalled client lags its own ring and never blocks a push or the bus pump. Up to 20 live connections per user (tabs are legitimate); the SSE endpoint refuses a 21st with 429. Dropping the connection guard (client disconnect, proxy timeout, shutdown) runs the disconnect cleanup under the hub lock.
4. **SSE route** — axum SSE with a 25 s keep-alive comment (written only while the stream sits idle) and `X-Accel-Buffering: no` so external TLS terminators do not buffer it. Lags skip frames and keep draining; the shutdown watch ends the body.

Delivery is transient by design: only events committed while the stream is open are delivered; the browser reconnects automatically. The frontend lives in `src/lib/live.ts` — see below.

### Configuration

All settings are `MERCURY_*` environment variables bound to `AppConfig` (`webshell/src/config.rs`) at startup; handlers read from `AppState`, never from the environment directly. The full surface — required vs optional, defaults, deployment notes — is documented in [`DEPLOYMENT.md`](DEPLOYMENT.md).

| Variable | Config field |
|---|---|
| `MERCURY_BIND_URL` | `bind_addr` |
| `MERCURY_DATABASE_URL` | `database_url` |
| `MERCURY_ENVIRONMENT` | `environment` (cookie `Secure`, OIDC authority scheme check, signing-key requirement) |
| `MERCURY_TRUSTED_PROXIES` | `trusted_proxies` |
| `MERCURY_OIDC_*` | `oidc` (authority URL, client id/secret, provider type) |
| `MERCURY_SESSION_SIGNING_KEY` | `session_signing_key` (required in production) — 128 hex chars |
| `MERCURY_IMAGE_STORAGE_BASE_PATH` | `image_storage_base_path` |
| `MERCURY_AUCTION_MIN_BID_INCREMENT` | `auction_config.min_bid_increment` (0.50) |
| `MERCURY_LISTING_RECENTLY_CLOSED_DAYS` | `listing_recently_closed_days` (3) |
| `MERCURY_STATIC_ROOT` | `static_root` |
| `MERCURY_FRONTEND_URL` | `frontend_url` |

### Authorization

- **Fallback:** every `/api` route requires a signed-in session except `/api/healthz` and the login entry points; an anonymous request is answered with a redirect to the IdP authorize URL (the challenge carries `csrf`, `nonce`, and `return_to` in the session).
- **Admin:** the session's `roles` array must contain `Admin` (stamped during provisioning at login); enforced by the `AdminUser` extractor on the auction mutation routes. Signed-in reads and bidding need only `CurrentUser`.

### Error handling

`WebshellError` maps to one of four client-facing statuses — `BadRequest` (400, also produced from `InvariantViolation`), `NotFound` (404), `Forbid` (403), `TooManyRequests` (429) — with the message as a plain-text body, plus `Internal` (500): client-facing 500s have an empty body (details go to the log instead — they can carry connection strings). `ProblemDetails` remains part of the published OpenAPI contract even though the shell answers errors with plain text, keeping the generated client's shape stable.

### Database schema (PostgreSQL)

**Event sourcing:**
- Single `app_events` table, ensured at startup: `sequence_id bigint GENERATED ALWAYS AS IDENTITY`, `insertion_time`, `event_type text`, `payload jsonb`; indexed on `event_type` and a `gin (payload jsonb_path_ops)` index. Events are never deleted.
- Appends conditionally: transaction-scoped advisory locks derived from the selectors' payload dimensions, plus a commit re-check that recompiles the match server-side and compares a SHA-256 set digest and the head `sequence_id` — conflicts surface as `ConcurrencyConflict` that the evaluate loop retries.
- Rows are inserted with binary `COPY`; the commit re-check uses the bytea `string_agg` overload (verifiably present on PostgreSQL 16, 17 and 18).
- Coverage note: the SQL path (selector compilation, advisory locks, the digest re-check, `COPY`) is exercised end to end by the NixOS VM journey; a live-Postgres *unit* harness for it is a known gap.

### OpenAPI generation

The published spec is `backend/webshell/openapi/webshell_backend.json` — a .NET-era path, but the operative, shared contract file. Regenerate it with the Rust generator and refresh the frontend client:

```bash
cd backend-rs && cargo run -p webshell --bin openapi   # writes ../backend/webshell/openapi/webshell_backend.json
cd ../frontend && npm run openapi-ts                   # regenerates src/lib/client/
```

`bin/openapi.rs` declares the paths and schemas (`utoipa` attributes on the handlers and DTOs), strips operation ids (the hey-api client methods are named from method + path), and keeps `ProblemDetails` and the `LiveEvent` schemas so the contract stays byte-compatible with what the .NET backend published.

## Frontend Architecture

### Routing

**Route groups:**
- `(authorized)/` — All protected pages (layout calls `locals.authorize('User')`)
- `signedout/` — Post-logout page

| Route | Auth | Type | Status |
|---|---|---|---|
| `/` → `/auctions` | User | Redirect | Done |
| `/auctions` | User | Page | Done (listing) |
| `/auctions/[id]` | User | Page | Done (detail + images) |
| `/manage-auctions` | Admin | Page | Done (hub with listing + link to create) |
| `/manage-auctions/new` | Admin | Page + Form Action | Done (create auction) |
| `/manage-auctions/[id]` | Admin | Page + Form Actions | Done (edit auction, images, close) |
| `/signedout` | — | Page | Done |

SvelteKit is stateless: no database access, no server-side session state. Pages/actions only proxy the backend API (`locals.authorize()` for auth redirects); all data and files live in the backend.

### Components

**Common:**
- `UserAvatar` — Avatar with dropdown menu (render snippet)
- `DateCountdownBadge` — Live countdown to expiry date
- `Imageset` — Image gallery with thumbnail strip

**Admin:**
- `EditableAuction` — Form for creating/editing auctions (multipart/form-data)

### API Client

Auto-generated from the OpenAPI spec (`backend/webshell/openapi/webshell_backend.json`, written by the Rust generator — see above) via `@hey-api/openapi-ts`:
- Output: `src/lib/client/`
- Single `BackendClient` class with typed SDK methods
- Factory: `build_client(event)` in `src/lib/api.ts` creates SSR-compatible client
- Factory: `build_browser_client()` in `src/lib/api.ts` creates a browser-side client (native fetch, same-origin cookies) for live refetches and the SSE stream (`getApiEventsStream`)

**Live stream:** `src/lib/live.ts` opens one `LiveStream` per page load in the authorized layout (shared with subpages through context). It routes `LiveEvent` frames to Skeleton toasts (`Notification` kind: outbid/won/cancelled) and per-auction subscriber sets (`AuctionUpdated` pings); the detail and list pages refetch via `build_browser_client()` so prices and highest-bidder badges update live. The generated client reconnects with exponential backoff; an expired session (401) ends the stream and sends the browser to `/api/login`, other repeated failures end it without navigating.

### Styling

- Tailwind CSS 4 with `@tailwindcss/forms` and `@tailwindcss/typography` plugins
- Skeleton UI with Rocket theme
- `.prettierrc`: tabs, single quotes, no trailing commas, 100 char width

## Auth Flow

```
User → Protected Route → /api challenge → IdP (Zitadel/Entra/Generic)
                                          ↓
                              OIDC auth code → /api/signin-oidc
                                          ↓
                              Token exchange (CSRF + nonce verified against the session)
                                          ↓
                              Provisioner builds ProvisionUserInput from claims
                              ├── Generic: core claims; Admin on a `role.admin` roles value
                              ├── Zitadel: picture + project roles claim → Admin
                              └── Entra: role mapping via Generic; Graph photo → local /api/profilepictures/{id}
                                          ↓
                              ProvisionUserInput → evaluators (find-or-create by (oid_iss, oid_sub);
                              append UserCreated / UserUpdated / UserRoleChanged deltas)
                                          ↓
                              Session cookie stamped with local_userid + roles
                              (HttpOnly, SameSite=Lax, Secure in production;
                              absolute 12 h expiry, no sliding — stamped once at creation,
                              re-applied on every load)
                                          ↓
                              Cookie established → Subsequent requests
```

Frontend SSR: `locals.authorize('User' | 'Admin')` verifies the session via `/api/userinfo/me` and returns user info.

## Dev Environment

**Nix flake** provides:
- Rust toolchain (cargo + rustc), `nodejs_26`, `postgresql_18`, prettier, jq
- devenv-managed PostgreSQL service (database: `mercury`)
- direnv integration (`.envrc`)

**Dev commands:**

```bash
devenv up                              # Start the PostgreSQL service
nix develop                            # Enter the dev shell

# Backend (Rust)
cd backend-rs && cargo build           # Build the workspace
cd backend-rs && cargo test --workspace
cd backend-rs && cargo run -p webshell # Serve (reads the MERCURY_* env, docs/DEPLOYMENT.md;
                                       # e.g. MERCURY_BIND_URL=http://127.0.0.1:5023)
cd backend-rs && cargo run -p webshell --bin openapi   # Regenerate the OpenAPI spec

# Frontend
cd frontend && npm run dev             # :5173, proxies /api to localhost:5023
cd frontend && npm run check           # Type check
cd frontend && npm run lint            # Prettier + ESLint
cd frontend && npm run build           # Production build
cd frontend && npm run openapi-ts      # Regenerate API client

# System tests
nix build -L .#tests.<system>.container        # OCI container smoke test
nix build -L .#tests.x86_64-linux.integration  # Playwright e2e journey
```

**Vite dev proxy:** `/api` → `http://localhost:5023` (webshell)
