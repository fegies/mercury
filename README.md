# Project Mercury

A self-hosted **auction platform** for organization-internal auctions.
Members bid in real time, admins run the show, everything is event-sourced
and auditable — and the whole thing ships as a single container image.

## What it does

- **Live auctions** — place bids, watch the current price update in real
  time (SSE), get outbid/won/cancelled notifications without refreshing.
- **Photos** — admins upload auction images (including straight from a
  phone camera), users get profile pictures from their identity provider.
- **OIDC sign-in** — works with any OpenID Connect provider (Zitadel,
  Microsoft Entra ID, or a generic one); admins are provisioned from
  provider roles/groups.
- **Auditable by design** — every state change is an event in a
  dynamic-consistency-boundary event store (`app_events`), derived state is
  rebuilt from it.
- **Mobile-friendly** — the UI is fully responsive, down to 360 px.

## Architecture

```
browser ──▶ webshell :8080 ──┬──▶ SvelteKit frontend (SSR, stateless proxy)
              (container)    └──▶ API (handled by the webshell) ──▶ PostgreSQL (event store)
```

| Piece     | Tech                                                              |
| --------- | ----------------------------------------------------------------- |
| Frontend  | SvelteKit 3 + Svelte 5, Tailwind 4, generated API client          |
| Backend   | Rust webshell (axum + tokio-postgres), DCB event sourcing         |
| Database  | PostgreSQL 18+ (single `app_events` event table, auto-created)    |
| Container | Nix-built rootless OCI image: Rust webshell as the single entry point (API + static assets + reverse proxy) + SvelteKit SSR, tini as PID 1 |

## Quickstart (development)

You need [Nix](https://nixos.org/download) with flakes enabled.

```bash
nix develop          # enter the dev shell (rust toolchain, node, postgres, …)
devenv up            # start the dev PostgreSQL (database "mercury", socket-only)
```

The dev shell exports the backend's dev defaults: `MERCURY_BIND_URL`
(http://127.0.0.1:5023), `MERCURY_ENVIRONMENT`, and `MERCURY_DATABASE_URL`,
pointing at the devenv PostgreSQL socket that exists only while `devenv up`
runs. Without the devenv shell, export those three yourself.

For sign-in, start the local mock identity provider and export the OIDC
settings it expects by hand — there is no built-in default:

```bash
nix run .#oidc-provider-mock -- -H 127.0.0.1 -p 9400
export MERCURY_OIDC_AUTHORITY_URL=http://127.0.0.1:9400
export MERCURY_OIDC_CLIENT_ID=mercury
export MERCURY_OIDC_CLIENT_SECRET=mercury
export MERCURY_OIDC_PROVIDER_TYPE=generic
```

Then, in two terminals:

```bash
# terminal 1 — backend on http://localhost:5023
cd backend-rs && cargo run -p webshell

# terminal 2 — frontend on http://localhost:5173 (proxies /api to :5023)
cd frontend && npm run dev
```

The full contributor guide (conventions, commands, test rules) lives in
[`agents.md`](agents.md).

## Run in production

```bash
nix build .#container          # build the OCI image
podman load -i ./result        # or: docker load -i ./result

podman run -d --restart=on-failure --name mercury \
  -p 8080:8080 \
  -v mercury-images:/var/lib/mercury \
  -e 'MERCURY_DATABASE_URL=postgres://mercury:CHANGE_ME@postgres.internal:5432/mercury' \
  -e 'MERCURY_OIDC_AUTHORITY_URL=https://sso.example.org' \
  -e 'MERCURY_OIDC_CLIENT_ID=mercury' \
  -e 'MERCURY_OIDC_CLIENT_SECRET=CHANGE_ME' \
  -e 'MERCURY_OIDC_PROVIDER_TYPE=Zitadel|Entra|Generic' \
  mercury:0.0.1
```

The image is **fully rootless** — every process runs as uid 1000, no
capabilities required, so rootless podman/docker work as-is. TLS is
terminated upstream (the container speaks plain HTTP on port 8080 and
understands `X-Forwarded-*` once the terminator's address is listed in
`MERCURY_TRUSTED_PROXIES`), uploaded images are persisted in the
`/var/lib/mercury` volume, and the Postgres connection string is configured
via `MERCURY_DATABASE_URL`.

**→ The complete deployment guide is in [`docs/DEPLOYMENT.md`](docs/DEPLOYMENT.md).**

## Documentation

| Document                                        | Contents                                     |
| ----------------------------------------------- | -------------------------------------------- |
| [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md)  | System architecture, routing, data model     |
| [`docs/DEPLOYMENT.md`](docs/DEPLOYMENT.md)      | Container deployment, env vars, volume, TLS  |
| [`docs/bids.md`](docs/bids.md)                  | Bidding rules and semantics                  |
| [`docs/events/`](docs/events/README.md)         | Event store and auction lifecycle internals  |
| [`docs/PORT-STATUS.md`](docs/PORT-STATUS.md)    | .NET → Rust rewrite tracker: ported vs pending |
| [`agents.md`](agents.md)                        | Contributor/agent guide (style, commands)    |

## Testing

```bash
cd backend-rs && cargo test --workspace             # backend unit tests
cd frontend && npm run test                         # frontend unit tests
nix build .#tests.x86_64-linux.integration          # full e2e: browser, OIDC, bids, SSE
nix build .#tests.x86_64-linux.container            # container smoke test (podman)
```
