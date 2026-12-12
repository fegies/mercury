# Port status: .NET → Rust backend

Tracker for the ongoing rewrite of the ASP.NET Core backend (`backend/`) into
the Rust webshell (`backend-rs/`). Use this file to record what is ported,
what is left, and what diverges deliberately.

Snapshot taken: **2026-12-12**, at commit `fd14923` (PR #41 merged).

## Current state in one paragraph

The Rust webshell is already the operative backend: PR #38 swapped the ASP.NET
backend for the Rust webshell, and PR #39 made it the container's single
public entry point (API + static assets + reverse proxy, nginx dropped). The
`.NET` tree receives no new commits and serves as the reference
implementation; the frontend's OpenAPI client is regenerated from the **Rust**
generator (`backend-rs/webshell/src/bin/openapi.rs` writes
`backend/webshell/openapi/webshell_backend.json`, the same path as before).
HTTP endpoint coverage is near-complete and the event-sourcing port is solid.
The expiry worker (item 1: scheduler + worker + startup reconcile) and the
live-events SSE pipeline (item 2: bus bridge, connection hub, outbid
detection, `GET /api/events/stream`) are ported too, so what remains is
verification and upkeep: re-enabling the integration e2e (item 3), resolving
the recorded small divergences (item 4), documentation debt (item 5), and
test-coverage gaps (item 6).

## Ported and verified (parity confirmed)

| Area | .NET reference | Rust implementation |
|---|---|---|
| Auction endpoints (create, list, get, patch, bid, extend-close, close, cancel, image upload/delete/serve) — 11 routes, admin-vs-signed-in auth matrix, DTOs, blob rollback on failure | `backend/webshell/Controllers/AuctionController.cs` | `backend-rs/webshell/src/auctions.rs` |
| Health probe `GET /api/healthz` | `Controllers/HealthController.cs` | `webshell/src/lib.rs` |
| OIDC login / `signin-oidc` / logout, 12 h absolute session cookie (signed, no sliding) | `Controllers/OidcController.cs` + cookie auth in `Program.cs` | `backend-rs/webshell/src/oidc.rs`, `session.rs` |
| User provisioning: Zitadel / Entra (Graph photo + staged-blob rollback) / Generic (`role.admin` mapping) | `webshell/Services/impl/*Provisioner.cs`, `UserProvisionService.cs` | `backend-rs/webshell/src/provisioning.rs` |
| `GET /api/userinfo/me`, `GET /api/profilepictures/{id}` | `UserInfoController.cs`, `ProfilePictureController.cs` | `userinfo.rs`, `auctions.rs` |
| Per-user rate limiting: 600 req / 60 s fixed window, anonymous bypass, static+proxy exempt | `AddRateLimiter` in `Program.cs` | `webshell/src/rate_limit.rs` |
| Image blob storage `{area}/{guid}.bin` | `Services/impl/ImageStorageService.cs` | `backend-rs/webshell/src/image_storage.rs` |
| Trusted-proxy `X-Forwarded-*` handling | `UseForwardedHeaders` | `backend-rs/webshell/src/forwarded.rs` |
| Event sourcing: all 10 evaluators, DCB selectors / eval loop, retry on conflict (max 10), 0.50 min-bid increment, `app_events` schema creation | `backend/appcore/Infra/*` | `backend-rs/wellspring*`, `backend-rs/appcore/*` (40+ test files) |

## Remaining work

### 1. Auction expiry worker — highest priority

Auto-closes auctions when `closureTime` passes. Without it, auctions **never
auto-close in production**: `AuctionCloseReason::Expired` is defined but never
emitted, bids keep being accepted after the deadline (the evaluator only
checks `is_closed`), and no winner is computed for expiry.

- .NET reference: `backend/appcore/Infra/Expiry/`
  (`AuctionExpiryWorker`, `AuctionDeadlineScheduler`, `AuctionExpiryElapsed`),
  incl. startup reconcile of open auctions (`ReconcileOpenAuctions`).
- Reference tests: `backend/appcore.Tests/Expiry/*`.
- Rust target (landed): `appcore/src/scheduler.rs` — a pure
  `DeadlineScheduler` (`now` as a parameter, latest-wins map + stale-skipping
  heap, 24 h wake cap); `webshell/src/expiry.rs` — the subscribe-first
  worker (`subscribe → reconcile → select!{ bus arm, wake arm }`,
  `handle_due` maps commit / raced / fault, with a 10 s re-arm on faults),
  spawned from `main` before the server binds; reconcile reads
  `queries::open_auctions` through a `StoreHandle` pass-through. Store access
  stays on the dispatch path; the closed event emitted post-commit is
  `CloseAuction::Output` itself.
- Design: realized and removed — the record lives in the porting commits;
  the read-scoping rule the design minted is now a repo rule in
  `agents.md`.

- [x] Port deadline scheduler (in-memory wakeup index, reschedule semantics)
- [x] Port worker loop (emit `AuctionClosed{Reason=Expired}`, retry re-arm)
- [x] Startup reconciliation of open auctions (survive restarts)
- [x] Tests mirroring `AuctionExpiryWorkerTests` /
      `AuctionExpiryEndToEndTests` (unit + fixture level; the process-level
      e2e assertion lands with the re-enabled integration suite, per the
      design's testing plan)

### 2. Live events / SSE pipeline

User-visible finding: before this item the **push notifications
(outbid/won/cancelled) and live price updates were not ported**. The
frontend (`frontend/src/lib/live.ts`) is already wired to the stream; the
Rust side carried only a doc-only `LiveEvent` schema in `bin/openapi.rs`
to preserve the client contract, now replaced by the implemented types
(byte-identical generated spec).

- .NET reference (five pieces, all absent in Rust):
  - `appcore/Infra/Events/InMemoryAppBus.cs` / `IAppBus.cs` — post-commit event pump
  - `appcore/Infra/Live/LiveEventBridge.cs` — domain events → broadcasts + targeted notifications
  - `appcore/Infra/Live/LiveEventHub.cs` — connection registry (20 conns/user, bounded DropOldest)
  - `appcore/Infra/Live/OutbidDetection.cs` — fold-based outbid / cancel-recipient detection
  - `webshell/Controllers/LiveController.cs` — `GET /api/events/stream` (keep-alives, 429 on cap)
- Reference tests: `backend/appcore.Tests/Live/*`, `Events/InMemoryAppBusTests`.
- Rust integration point (landed): `webshell/src/live.rs` — the bridge task
  subscribed to the app bus (`webshell/src/bus.rs`; the six call-site
  emissions now include `BidPlaced` from `place_bid`), the connection hub
  (per-user cap 20, guard-based disconnect), and the `GET /api/events/stream`
  route (SSE, keep-alive, 429 on the cap, `X-Accel-Buffering` off). Outbid
  detection folds in `appcore` (`OutbidReconstruction` + `DistinctBidders`
  aggregates, both store-scoped reads per the read-scoping rule). .NET's
  linked `ApplicationStopping` maps to a shutdown watch in `AppState`: open
  stream bodies end on stop, or axum's graceful shutdown would wait on them
  forever. Deliberate divergences: per-connection tokio broadcast channels
  (bounded, lag-detected) in place of .NET's bounded DropOldest queues —
  same transient/backpressure philosophy, drops surface as `Lagged`; the
  keep-alive comment is written when the stream sits idle 25 s, not
  unconditionally; targeted reads that fault log-and-skip, matching .NET's
  bus pump behavior (which catches and logs handler faults). Bridge
  orchestration itself is covered by the fold (appcore) and hub (webshell)
  test sets rather than a store seam — no `StoreHandle` trait exists and
  inventing one costs more than the arms it would test.

- [x] Port app bus + hook it after commit (call-site emissions, per D1)
- [x] Port live event bridge (+ outbid detection)
- [x] Port connection hub + `GET /api/events/stream` route (incl. 429 connect cap)
- [x] Tests mirroring `LiveEventBridgeTests` / `OutbidDetectionTests`
      (outbid fold + distinct bidders 1:1 against `OutbidDetectionTests`;
      hub cap/isolation/broadcast/lag against `LiveEventHubTests`; the
      bridge-orchestration harness case is a documented simplification,
      see the integration point above)

### 3. Re-enable the integration e2e test

`tests/integration.nix` is defined and kept up to date, but its attribute is
commented out in `flake.nix` because the playwright journey asserts live
notifications via SSE. Re-enable after item 2.

- [x] Uncomment `integration` in `flake.nix`, verify `nix build -L .#tests.x86_64-linux.integration`
      (verified; the first system-level run of the SSE + expiry stack — it
      flushed out two backend bugs, fixed in the same PR: a store-lock
      extraction panic on non-scalar dimensions and a prefix-stripped
      `return_to` stamping 404s after login)

### 4. Small behavioral divergences

- [ ] `POST /api/logout`: .NET redirects to `/signedout`; the Rust handler
      returns bare `200 OK` unless `?idp=true`. The logout button is a plain
      form POST in `frontend/src/routes/(authorized)/+layout.svelte`, so users
      currently land on an empty page. Fix: redirect to `/signedout`.
- Health: Rust returns JSON `"ok"`, .NET plain text `"ok"`. Harmless (the
  container probe only checks response status); align or document, no action
  required.

### 5. Documentation debt

- Resolved: docs carried .NET implementation details while the port ran.
- The fate of the `.NET` tree (`backend/`), decided: it stays as a frozen
  reference (it receives no new commits) until the port completes, then it
  is deleted. Docs (`ARCHITECTURE.md`, `agents.md`, `README.md`) describe
  the Rust system now and name `backend/` only as the historical source.

- [x] Rewrite `docs/ARCHITECTURE.md` for the Rust webshell
- [x] Update `agents.md` (commands, build/test rules, warning gate)
- [x] Decide and record the fate of `backend/` here (see above)

### 6. Test-coverage gaps (risk, not features)

- [ ] `backend-rs/wellspring-store-postgres` SQL path is untested at unit
      level (selector compilation, lock keys, digest re-check, `COPY`
      insert; the e2e journey exercises it end to end and the extraction
      has its first unit tests). The .NET equivalent is guarded by
      `DbEventStoreConcurrencyTests`. Needs a live Postgres harness. Note
      the bytea `string_agg(int8send(...))` overload: present since the
      PG13-era catalogs, confirmed live on 16.15, 17.12 and 18.7.
- [ ] `backend-rs/webshell/src/store.rs` worker dispatcher is only exercised
      via dead-pool failure tests.

## Deliberate divergences (Rust ahead — do not "fix" back)

- Richer selector language: `@>` subset match, `NotIn`, comparsion/time
  clauses vs .NET's plain equality constraints (`appcore/src/selectors.rs`,
  `wellspring-store-postgres/src/query.rs`).
- Stronger commit re-check: server-side SHA-256 set digest + head boundary
  vs .NET's head-boundary `assert_true` alone.
- In-process static asset serving + streaming reverse proxy to SvelteKit
  (`webshell/src/frontend.rs`) — replaced the in-container nginx.
- Blanket security headers on every response (`security_headers` middleware).

## Suggested order

1. Expiry worker (restores correct auction lifecycle first).
2. Live/SSE pipeline (bus → bridge → hub → route), then logout redirect + spec regen.
3. Re-enable the integration e2e in `flake.nix`.
4. Docs rewrite; decide the fate of `backend/`.
5. Postgres store test harness (can proceed in parallel with 1–2).
