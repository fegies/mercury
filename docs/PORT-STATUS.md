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
Auction expiry is ported (item 1: scheduler + worker + startup reconcile), so
the remaining functional gap is the **real-time layer**: the SSE/live-events
pipeline is not ported yet, which means production delivers no push
notifications or live price updates.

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

User-visible today: **no push notifications (outbid/won/cancelled) and no live
price updates**. The frontend (`frontend/src/lib/live.ts`) is already wired to
the stream; the Rust side keeps only a doc-only `LiveEvent` schema in
`bin/openapi.rs` to preserve the client contract.

- .NET reference (five pieces, all absent in Rust):
  - `appcore/Infra/Events/InMemoryAppBus.cs` / `IAppBus.cs` — post-commit event pump
  - `appcore/Infra/Live/LiveEventBridge.cs` — domain events → broadcasts + targeted notifications
  - `appcore/Infra/Live/LiveEventHub.cs` — connection registry (20 conns/user, bounded DropOldest)
  - `appcore/Infra/Live/OutbidDetection.cs` — fold-based outbid / cancel-recipient detection
  - `webshell/Controllers/LiveController.cs` — `GET /api/events/stream` (keep-alives, 429 on cap)
- Reference tests: `backend/appcore.Tests/Live/*`, `Events/InMemoryAppBusTests`.
- Rust integration point: the app bus is in — `webshell/src/bus.rs`
  (`BusHandle`, tokio broadcast, D1 call-site emission post-commit). The SSE
  bridge subscribes to it; the bus contract (capacity, per-receiver lag,
  post-commit emission discipline) is pinned by `bus.rs` and its tests. The
  centralized emit-from-`wellspring` return path was evaluated and rejected
  (by the expiry design, which is now removed with the port done).

- [x] Port app bus + hook it after commit (call-site emissions, per D1)
- [ ] Port live event bridge (+ outbid detection)
- [ ] Port connection hub + `GET /api/events/stream` route (incl. 429 connect cap)
- [ ] Tests mirroring `LiveEventBridgeTests` / `OutbidDetectionTests`

### 3. Re-enable the integration e2e test

`tests/integration.nix` is defined and kept up to date, but its attribute is
commented out in `flake.nix` because the playwright journey asserts live
notifications via SSE. Re-enable after item 2.

- [ ] Uncomment `integration` in `flake.nix`, verify `nix build -L .#tests.x86_64-linux.integration`

### 4. Small behavioral divergences

- [ ] `POST /api/logout`: .NET redirects to `/signedout`; the Rust handler
      returns bare `200 OK` unless `?idp=true`. The logout button is a plain
      form POST in `frontend/src/routes/(authorized)/+layout.svelte`, so users
      currently land on an empty page. Fix: redirect to `/signedout`.
- Health: Rust returns JSON `"ok"`, .NET plain text `"ok"`. Harmless (the
  container probe only checks response status); align or document, no action
  required.

### 5. Documentation debt

- `docs/ARCHITECTURE.md` still describes the .NET backend as the operative
  backend (tech table, module map, dotnet commands).
- `agents.md` commands/rules still lead with `dotnet build` / `dotnet test`
  and note the SSE port as "pending" while describing the frontend's
  generated-client source correctly.
- The fate of the `.NET` tree (`backend/`) is undecided: keep as reference
  until items 1–2 are ported, then delete (or tag) it.

- [ ] Rewrite `docs/ARCHITECTURE.md` for the Rust webshell
- [ ] Update `agents.md` (commands, build/test rules, warning gate)
- [ ] Decide and record the fate of `backend/` here

### 6. Test-coverage gaps (risk, not features)

- [ ] `backend-rs/wellspring-store-postgres` SQL path is untested (selector
      compilation, lock keys, digest re-check, `COPY` insert). The .NET
      equivalent is guarded by `DbEventStoreConcurrencyTests`. Needs a live
      Postgres harness. Note the runtime requirement documented in the code:
      the `string_agg(int8send(...))` bytea overload needs **PostgreSQL 18+**.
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
