# Project Mercury — Agent Guide

## Project Overview

Self-hosted auction platform for organization-internal auctions. SvelteKit frontend + ASP.NET Core backend + PostgreSQL.

**Read `docs/ARCHITECTURE.md` first** for detailed architecture, routing, and data model.

## Important Rules

- **Branch, commit, PR.** Create a feature branch, commit changes, push the branch directly to upstream `fegies/projectMercury`, and open a PR there (`main` base). Always sync from upstream first: `git fetch upstream && git merge upstream/main`.
- **No warnings before you are done.** `dotnet build` and `dotnet test` must produce zero warnings. Frontend `npm run check` must produce zero new errors. Fix or suppress all warnings before considering work complete.
- **Frontend tests must be clean for all PRs.** Run `npm run test` (Vitest) in `frontend/` — all tests must pass. New UI/server-side logic should come with tests where practical (pure helpers in `src/lib/*.test.ts`, SvelteKit form-action/loader tests in `tests/`, never inside `src/routes/` since SvelteKit reserves `+`-prefixed files there).
- **Controllers stay slim.** Never construct handlers, event stores, or services manually inside controllers — register them with DI and inject them via the constructor (prefer the two-parameter `AddScoped<Interface, ImplementingType>()` variant). A controller should only parse the request, call injected collaborators, and map results/errors.
- **Configuration is structured and typed.** Never read arbitrary string keys from `IConfiguration` at runtime. All configuration must be bound to a typed config object at startup (via `builder.Configuration.Bind(config)` on `BackendConfig`) and injected through DI. `BackendConfig` aggregates typed sections (`OidcConfig`, `AuctionConfig`); each section is its own `*ConfigurationValue` class. Provider-specific settings must live in a dedicated config class, not be scraped ad-hoc from config.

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

### Backend (`backend/`)

```bash
dotnet build                              # Build solution
dotnet run --project webshell             # Run backend (port 5023)
dotnet test                               # Run all tests
```

### Nix system tests (`tests/`)

CI does not run these, so they are easy to miss — run them by hand whenever a
change touches the backend, frontend, nix packaging, or deployment:

```bash
nix build -L .#tests.<system>.container     # OCI container smoke test (NixOS VM + rootless podman)
nix build -L .#tests.<system>.integration   # Full browser e2e journey (Playwright inside a NixOS VM)
```

The integration test is temporarily disabled in `flake.nix`: the Rust webshell
does not implement the `/api/events/stream` SSE endpoint yet (port of
`backend/webshell/Controllers/LiveController.cs` pending), and the e2e
asserts live notifications delivered over it. Re-enable the `integration`
attribute in `flake.nix` once live events are ported — the definition and the
Playwright script (`tests/integration.nix`, `tests/integration_test.py`) are
kept up to date in the meantime.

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

### Backend (C#)

- **Primary constructors** for DI (C# 12+ pattern used throughout)
- **File-scoped namespaces:** `namespace backend.Controllers;`
- **Required properties:** `public required string Name { get; set; }`
- **Nullable:** Enabled globally
- **.NET 10** target framework
- **Favor concrete return types over `IActionResult`:** For endpoints that return a body, the action returns the concrete type (e.g. `Task<AuctionSummary>`) and errors are expressed by throwing exceptions — `InvariantViolation` (→ 400) and `WebStatusException` subclasses (`BadRequestException`, `NotFoundException`, `ForbidException`) are handled by the request-pipeline middleware in `Program.cs`, so controllers need no try/catch around handlers. For no-body responses (`NoContent`), `ActionResult`/`ActionResult<T>` is fine as long as the `[ProducesResponseType(...)]` annotation is present. Always annotate actions with `[ProducesResponseType]` so the OpenAPI spec reflects the concrete schemas and status codes.

### General

- **Comments are exceptional.** Only add a comment where it describes a safety invariant or something genuinely non-obvious (magic constants, divergences from a reference implementation, subtle algorithm invariants). Never restate what the code already says. Reasons for an implementation choice belong in the commit message; behaviour is read from the code.
- Prefer editing existing files over creating new ones
- Follow existing patterns — look at neighboring files before writing new code
- Never commit secrets, keys, or credentials

## Architecture Patterns

### Auth

- **Frontend SSR:** `locals.authorize('User')` or `locals.authorize('Admin')` in `+page.server.ts` / `+layout.server.ts`
- **Backend:** ASP.NET auth with cookie + OIDC. Claims: `local_userid`, `mercury.role`
- **Admin check:** `mercury.role == "Admin"` claim (set during provider-specific provisioning: Zitadel from its roles claim, Entra/generic from a `roles` claim containing `role.admin`)
- **Entra ID provider:** selects `EntraUserProvisioner`, which delegates role mapping to `GenericUserProvisioner` (Admin when the `roles` claim contains the `role.admin` app role value — the app registration defines that app role and it is assigned to admins under the Enterprise Application). Profile photo is fetched from Microsoft Graph (`/me/photo/$value`) on login using the OIDC access token — the Entra app registration must pre-authorize the Graph `User.Read` scope so the token is valid for Graph.

### API Client

- **All API calls MUST use the generated client.** Never call the backend with raw `fetch`/`event.fetch`/`createClient` directly — always go through `build_client(event)` and one of the `BackendClient` methods (e.g. `client.getApiAuctions`). The only exceptions are the OIDC login/logout flow (`/api/login`, `/api/logout`), which are browser redirects, not data API calls.
- Auto-generated from OpenAPI spec via `@hey-api/openapi-ts`
- Source: `backend/webshell/openapi/webshell_backend.json` (regenerated on `dotnet build`) → output: `frontend/src/lib/client/`
- After backend controller changes: rebuild the backend (`dotnet clean && dotnet build` forces spec regeneration), then run `npm run openapi-ts` in frontend
- Client factory: `build_client(event)` in `src/lib/api.ts` — it resolves the backend URL (`MERCURY_BACKEND_URL`, falling back to the public origin) and attaches the request's cookie header automatically; never set those up manually
- **No duplicate frontend types.** Use the generated `AuctionSummary`/request types from `src/lib/client/types.gen.ts` directly (re-exported via `src/lib/types/auction.ts` if convenient). To keep generated types "nice" (required vs optional fields), mark always-present C# record properties as `required` so the OpenAPI `required` array is populated.
- Auction creation (`CreateAuction`) takes a JSON `CreateAuctionRequest` without images; upload images afterwards via `UploadImages` (`postApiAuctionsByIdImages`), which is `multipart/form-data` — array-of-file bodies must use the generated `Files` property name.

### Database

- **PostgreSQL** via raw Npgsql (`NpgsqlDataSource`); no ORM
- **Event sourcing** for auctions and users (single `app_events` table); table is ensured at startup (`EventStoreSchema.EnsureCreatedAsync`)
- Database: PostgreSQL, named `mercury`

### Event Sourcing

- `StoredEvent` base class with global `SequenceId`
- `OperationHandler.cs` provides the DCB query language and orchestrator: `EventSelector`/`ConsistencyBoundary`, `IDecisionFunction`, `IncomingEventHandler` with retry logic
- `EventStore.cs` holds the contracts: `EventContext`, `IEventReader`, `IEventStore`, `ConcurrencyConflictException`; `DbEventStore.cs` is the PostgreSQL-backed implementation (advisory locks, SHA1 lock keys)
- User provisioning is event-sourced: `UserCreated` links an OIDC identity `(oidIss, oidSub)` to a `UserId`; `UserUpdated`/`UserRoleChanged` are keyed on `userId` alone so a user can hold multiple linked IdP identities. Roles are IdP-managed, the `mercury.role` claim is stamped from the live IdP claim at login
- Handlers and evaluators are registered in DI (`StartupExtension.RegisterAppcoreServices`) and injected into controllers — never constructed manually
- Commits run under READ COMMITTED with advisory locks derived from payload dimensions; `IncomingEventHandler` retries on `ConcurrencyConflictException` (sequential consistency by retry)
- **Scope event-store reads; don't fold event history wide.** A read over unrestricted event history almost always has a more targeted formulation: narrow the event types to those that answer the question and let dimension clauses do the elimination — e.g. `NotIn` over a linked sub-select (`ListingSelector` for the recently-closed listing window; `AuctionLifecycleSelector` reads create/extend events only for never-closed auctions when reconciling expiry). A full-history fold is for migrations, not request or background paths.
- Full scheme: `docs/events/dynamic-consistency-boundary.md`

## File Locations

| What | Where |
|---|---|
| Route pages | `frontend/src/routes/` |
| Svelte components | `frontend/src/lib/components/` |
| Generated API client | `frontend/src/lib/client/` |
| Domain types | `frontend/src/lib/types/` |
| Backend controllers | `backend/webshell/Controllers/` |
| Backend services | `backend/webshell/Services/impl/` |
| Domain events | `backend/appcore/Entities/Events/` |
| Event sourcing infra | `backend/appcore/Infra/` |
| Tests | `backend/appcore.Tests/` |
| Config model | `backend/webshell/Configuration/` |
| Auth/authorization | `backend/webshell/Auth/` |
| Nix packaging | `nix/` |

## Notes

- The frontend is stateless: no database access and no server-side session state — pages/actions only proxy the backend API for SSR
- **OpenAPI spec generation:** `dotnet build` generates `webshell/openapi/webshell_backend.json` but may skip regeneration on incremental builds. Run `dotnet clean && dotnet build` to force it. Fallback: start the server and curl `/openapi/backend.json`.
