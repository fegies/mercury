# Project Mercury — Agent Guide

## Project Overview

Self-hosted auction platform for organization-internal auctions. SvelteKit frontend + Rust webshell backend (`backend-rs/`) + PostgreSQL. The frozen ASP.NET Core tree (`backend/`) is historical reference only — name it, if at all, as the archive the Rust port came from; it is not operative and is slated for deletion once the port completes.

**Read `docs/ARCHITECTURE.md` first** for detailed architecture, routing, and data model.

## Important Rules

- **Branch, commit, PR.** Create a feature branch, commit changes, push the branch directly to upstream `fegies/projectMercury`, and open a PR there (`main` base). Always sync from upstream first: `git fetch upstream && git merge upstream/main`.
- **No warnings before you are done.** `cargo build` and `cargo test --workspace` (in `backend-rs/`) must produce zero warnings. Frontend `npm run check` must produce zero new errors. Fix or suppress all warnings before considering work complete.
- **Frontend tests must be clean for all PRs.** Run `npm run test` (Vitest) in `frontend/` — all tests must pass. New UI/server-side logic should come with tests where practical (pure helpers in `src/lib/*.test.ts`, SvelteKit form-action/loader tests in `tests/`, never inside `src/routes/` since SvelteKit reserves `+`-prefixed files there).
- **Handlers stay slim.** Never open pool connections or build stores/evaluators manually inside handlers — route work through `StoreHandle` (`backend-rs/webshell/src/store.rs`); a handler should only parse the request, call the store, and map results/errors.
- **Configuration is structured and typed.** Never read arbitrary environment variables at runtime. Everything goes through `AppConfig::from_env()` at startup (`backend-rs/webshell/src/config.rs`), which validates the `MERCURY_*` surface and fails fast naming a missing variable; handlers read from `AppState`.

## Commands

### Frontend (`frontend/`)

```bash
npm run dev          # Dev server (Vite, proxies /api to localhost:5023)
npm run build        # Production build
npm run check        # Type check (svelte-check)
npm run lint         # Prettier + ESLint
npm run format       # Auto-format with Prettier
npm run test         # Unit tests (Vitest)
npm run test:watch   # Vitest watch mode
npm run coverage     # Vitest with coverage report
npm run openapi-ts   # Regenerate API client from backend OpenAPI spec
```

### Backend (Rust, `backend-rs/`)

```bash
cargo build                               # Build workspace
cargo run -p webshell                     # Run backend (reads the MERCURY_* env vars, docs/DEPLOYMENT.md)
cargo test --workspace                    # Run all tests
cargo run -p webshell --bin openapi       # Regenerate the OpenAPI spec (backend/webshell/openapi/webshell_backend.json)
```

### Nix system tests (`tests/`)

CI does not run these, so they are easy to miss — run them by hand whenever a
change touches the backend, frontend, nix packaging, or deployment:

```bash
nix build -L .#tests.<system>.container     # OCI container smoke test (NixOS VM + rootless podman)
nix build -L .#tests.<system>.integration   # Full browser e2e journey (Playwright inside a NixOS VM)
```

The full browser e2e journey runs via
`nix build -L .#tests.<system>.integration`: Playwright inside a NixOS VM,
driving the OIDC mock, bids, and live notifications delivered over the SSE
stream (`GET /api/events/stream`, which landed with the live-events port).
The e2e asserts those push notifications end to end. The attribute lives in
`flake.nix` — if it is not currently enabled there, restore it per
`docs/PORT-STATUS.md` item 3 before relying on this command.

### Dev Environment

```bash
devenv up       # Start PostgreSQL service
nix develop     # Enter dev shell
```

### Deployment

The app ships as a single OCI container with two cooperating processes —
the Rust webshell as the single public entry point (API + static assets +
reverse proxy) and the SvelteKit frontend for SSR — under tini as PID 1,
fully rootless:

```bash
nix build .#container && docker load -i ./result
```

Container smoke test: `nix build .#tests.<system>.container`. Configuration
(Postgres connection string, OIDC, volumes, TLS contract) is documented in
`docs/DEPLOYMENT.md`.

## Code Style

### Frontend (TypeScript/Svelte)

- **Svelte 5 runes:** Use `$props()`, `$state()`, `$derived`, `{@render children()}` — not Svelte 4 syntax
- **Indentation:** Tabs (Prettier enforced)
- **Quotes:** Single quotes
- **Print width:** 100 characters
- **No trailing commas**
- **TypeScript:** Strict mode, use `type` imports where possible
- **Components:** `.svelte` files in `src/lib/components/{admin,common}/`
- **File naming:** `snake_case.svelte` for components (existing convention)

### Backend (Rust, `backend-rs/`)

- **Workspace lints:** Rust 2024 edition, `unsafe_code = "forbid"`; meets the zero-warnings build gate above
- **Handlers stay slim:** endpoints take `State<AppState>`, call one or two `StoreHandle` methods, and map results/errors — pool connections and `PostgresStore` are never touched in handler code
- **Errors:** return `Result<_, WebshellError>` (`backend-rs/webshell/src/error.rs`); store/eval faults map through its `From` impls, internal faults log and answer an empty 500 (details must never leak into responses)
- **DTOs (`utoipa` schemas):** serde camelCase mirroring the published OpenAPI contract; decimals on the wire are JSON numbers (`rust_decimal` serde float helpers). No doc comments on schema types — `utoipa` renders them as schema descriptions the published spec does not carry
- **No DI container:** evaluators/decisions are plain values implementing `AuctionDecision`/`Decision`, dispatched as arguments to `StoreHandle::evaluate_*`; provisioners behave the same

### General

- **Comments are exceptional.** Only add a comment where it describes a safety invariant or something genuinely non-obvious (magic constants, divergences from a reference implementation, subtle algorithm invariants). Never restate what the code already says. Reasons for an implementation choice belong in the commit message; behaviour is read from the code.
- Prefer editing existing files over creating new ones
- Follow existing patterns — look at neighboring files before writing new code
- Never commit secrets, keys, or credentials

## Architecture Patterns

### Auth

- **Frontend SSR:** `locals.authorize('User')` or `locals.authorize('Admin')` in `+page.server.ts` / `+layout.server.ts`
- **Backend:** OIDC (openidconnect crate) + signed session cookie (`session.rs`: HttpOnly, SameSite=Lax, Secure outside development; absolute 12 h expiry, no sliding). Session keys: `local_userid`, `roles`
- **Admin check:** the session `roles` array contains `"Admin"` (stamped by the provider-specific provisioner at login: Zitadel from its project-roles claim, Entra/generic from a `roles` claim containing `role.admin`)
- **Entra ID provider:** `EntraUserProvisioner` (`backend-rs/webshell/src/provisioning.rs`) delegates role mapping to `GenericUserProvisioner` (Admin when the `roles` claim contains the `role.admin` app role value — the app registration defines that app role and it is assigned to admins under the Enterprise Application), then fetches the profile photo from Microsoft Graph (`/me/photo/$value`) on login using the OIDC access token — the Entra app registration must pre-authorize the Graph `User.Read` scope so the token is valid for Graph. The photo is stored locally (`image_storage.rs`) and `profile_picture_url` points at `/api/profilepictures/{id}`
- **Rate limiting:** per-user fixed window, 600 requests / 60 s (`rate_limit.rs`); anonymous requests and static/proxied paths bypass it

### API Client

- **All API calls MUST use the generated client.** Never call the backend with raw `fetch`/`event.fetch`/`createClient` directly — always go through `build_client(event)` and one of the `BackendClient` methods (e.g. `client.getApiAuctions`). The only exceptions are the OIDC login/logout flow (`/api/login`, `/api/logout`), which are browser redirects, not data API calls.
- Auto-generated from OpenAPI spec via `@hey-api/openapi-ts`
- Source: `backend/webshell/openapi/webshell_backend.json` (written by the Rust generator; the .NET-era directory just hosts the shared path) → output: `frontend/src/lib/client/`
- After endpoint changes in `backend-rs/webshell` (DTOs, routes, status codes): run `cargo run -p webshell --bin openapi` from `backend-rs/`, then run `npm run openapi-ts` in frontend
- Client factory: `build_client(event)` in `src/lib/api.ts` — it resolves the backend URL (`MERCURY_BACKEND_URL`, falling back to the public origin) and attaches the request's cookie header automatically; never set those up manually
- **No duplicate frontend types.** Use the generated `AuctionSummary`/request types from `src/lib/client/types.gen.ts` directly (re-exported via `src/lib/types/auction.ts` if convenient). To keep generated types "nice" (required vs optional fields), mark always-present webshell DTO fields with `#[schema(required)]` (`utoipa`) so the OpenAPI `required` array is populated.
- Auction creation (`CreateAuction`) takes a JSON `CreateAuctionRequest` without images; upload images afterwards via `UploadImages` (`postApiAuctionsByIdImages`), which is `multipart/form-data` — array-of-file bodies must use the generated `Files` property name.

### Database

- **PostgreSQL** via tokio-postgres + deadpool-postgres; no ORM
- **Event sourcing** for auctions and users (single `app_events` table); table is ensured at startup (`wellspring_store_postgres::create_schema`); the store's SQL runs on any PostgreSQL with the bytea `string_agg` overload (verified on 16, 17 and 18) — deployment standardizes on 18
- Database: PostgreSQL, named `mercury`

### Event Sourcing

- Single `app_events` table with a global `sequence_id`; payloads are camelCase JSON strings in the `payload` jsonb column
- `wellspring` (`backend-rs/wellspring/`) is the DCB engine: `Event`/`Aggregate`/`EventSelector`/`Decision` traits and the evaluate loop (gather → decide → conditional append, bounded retries). `wellspring-store-postgres` (`backend-rs/wellspring-store-postgres/`) is the store: advisory locks derived from the selected payloads, a server-side SHA-256 set-digest + head recheck before insert, binary `COPY`
- User provisioning is event-sourced: `UserCreated` links an OIDC identity `(oidIss, oidSub)` to a `UserId`; `UserUpdated`/`UserRoleChanged` are keyed on `userId` alone so a user can hold multiple linked IdP identities. Roles are IdP-managed, the session `roles` array is stamped from the live IdP claim at login
- No DI container: evaluators are plain values and are dispatched through `StoreHandle::evaluate_*` (`backend-rs/webshell/src/store.rs`) — never constructed manually inside handlers
- Appends conflict when the compiled consistency boundary changed (sequential consistency by retry; up to 10 commit attempts / 10 selector expansions)
- **Scope event-store reads; don't fold event history wide.** A read over unrestricted event history almost always has a more targeted formulation: narrow the event types to those that answer the question and let dimension clauses do the elimination — e.g. `NotIn` over a linked sub-select (`ListingSelector` for the recently-closed listing window; `AuctionLifecycleSelector` reads create/extend events only for never-closed auctions when reconciling expiry). A full-history fold is for migrations, not request or background paths.
- Full scheme: `docs/events/dynamic-consistency-boundary.md`

## File Locations

| What | Where |
|---|---|
| Route pages | `frontend/src/routes/` |
| Svelte components | `frontend/src/lib/components/` |
| Generated API client | `frontend/src/lib/client/` |
| Domain types | `frontend/src/lib/types/` |
| Endpoints | `backend-rs/webshell/src/{auctions,userinfo,oidc}.rs` |
| Domain events | `backend-rs/appcore/src/events.rs` |
| Evaluators / aggregate folds | `backend-rs/appcore/src/{evaluators,state}.rs` |
| Read models / selectors | `backend-rs/appcore/src/{queries,selectors}.rs` |
| DCB engine | `backend-rs/wellspring/src/` |
| Postgres event store | `backend-rs/wellspring-store-postgres/src/` |
| Auth/session/rate limit | `backend-rs/webshell/src/{auth,session,rate_limit}.rs` |
| Store dispatch | `backend-rs/webshell/src/store.rs` |
| Expiry worker / deadline scheduler | `backend-rs/webshell/src/expiry.rs`, `backend-rs/appcore/src/scheduler.rs` |
| Live events (bus/bridge/hub/SSE) | `backend-rs/webshell/src/{bus,live}.rs` |
| Config model | `backend-rs/webshell/src/config.rs` |
| Tests | `backend-rs/appcore/tests/`, `#[cfg(test)]` modules per crate |
| Nix packaging | `nix/` |

## Notes

- The frontend is stateless: no database access and no server-side session state — pages/actions only proxy the backend API for SSR
- **OpenAPI spec generation:** `cargo run -p webshell --bin openapi` (run inside `backend-rs/`) writes `backend/webshell/openapi/webshell_backend.json` — the path the frontend's `npm run openapi-ts` reads. The `backend/webshell` directory is .NET-era, but this file is the operative shared contract. An explicit path argument writes the spec elsewhere (handy for inspecting a diff locally). The webshell serves no spec endpoint.
