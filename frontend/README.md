# Frontend

Project Mercury's web UI: SvelteKit 3 + Svelte 5 (runes), Tailwind CSS 4 +
Skeleton UI (Rocket theme), served in production by `@sveltejs/adapter-node`.
The full architecture is in [`docs/ARCHITECTURE.md`](../docs/ARCHITECTURE.md);
contributor rules and conventions are in [`agents.md`](../agents.md). This
file only lists the working commands.

> **Note on configuration:** there is no `svelte.config.js` — the SvelteKit
> config (adapter, nonce-mode CSP, dev proxy) lives directly in
> [`vite.config.ts`](vite.config.ts).

## Develop

```bash
npm install
npm run dev     # dev server on :5173, proxies /api to the backend on localhost:5023
```

The backend itself is started from `backend-rs/` (see [`agents.md`](../agents.md)).

## Build & verify

```bash
npm run check       # svelte-check type check — keep it at zero errors
npm run lint        # Prettier + ESLint
npm run format      # Prettier without editing (writes files)
npm run test        # Vitest unit tests
npm run test:watch  # Vitest watch mode
npm run coverage    # Vitest with coverage report
npm run build       # adapter-node production build
```

Tests live beside pure helpers as `src/lib/*.test.ts` and for server-side
logic in `frontend/tests/` — never inside `src/routes/` (SvelteKit reserves
`+`-prefixed files there).

## Generated API client

`src/lib/client/` is **auto-generated** from the committed OpenAPI spec at
`openapi/webshell_backend.json`, which is written by the Rust backend's
generator (see `agents.md` for the full contract). After any backend endpoint
change (DTOs, routes, status codes):

```bash
cd ../backend-rs && cargo run -p webshell --bin openapi   # rewrites openapi/webshell_backend.json
npm run openapi-ts                                        # regenerates src/lib/client/
```

Never hand-edit files under `src/lib/client/`, and never call the backend with
raw `fetch` — all API calls go through `build_client(event)` (SSR) or
`build_browser_client()` (browser, live refetches and the SSE stream) from
`src/lib/api.ts`.
