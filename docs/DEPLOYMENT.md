# Deployment

Project Mercury ships as a **single, fully rootless OCI container image**
built with Nix. One image contains everything: the SvelteKit frontend and
the Rust (axum) webshell backend as two cooperating services — started by a
small entrypoint script under **tini** (PID 1); every process runs as the
unprivileged user `mercury` (uid 1000). TLS is terminated upstream, uploaded
images live in a dedicated volume, and all configuration is passed via
environment variables.

## Overview

```
            ┌────────────────────────── container ───────────────────────────┐
            │                                                                │
 client ──▶ TLS terminator / ingress ══ plain HTTP ══▶ Rust webshell :8080   │
            │ (must set X-Forwarded-Proto: https and Host)                   │
            │                                                                │
            │  /api/ (incl. signin-oidc) and the /_app/immutable/* static    │
            │  assets are handled by the webshell itself; everything else    │
            │  goes through its reverse proxy ──▶ SvelteKit node server      │
            │                                     (127.0.0.1:3000, SSR)      │
            │                                                                │
            │  tini (PID 1) + entrypoint: starts both services;              │
            │  if one dies, the other is stopped and the container exits     │
            │                                                                │
            │  volume: /var/lib/mercury  ── uploaded images                  │
            └────────────────────────────────────────────────────────────────┘
```

- Everything inside runs as **uid 1000** — the image works under **rootless
  podman/docker** (with subordinate UID/GID ranges configured) and needs no
  capabilities. The container listens on the unprivileged port **8080**;
  publish it with `-p 8080:8080` (or `-p 80:8080` if the host side should be
  80).
- The upstream terminator **must** set `X-Forwarded-Proto: https`, the
  public `Host` and `X-Forwarded-For` (from the connection peer, discarding
  client-supplied values); setting `X-Forwarded-Host` as well keeps the
  contract self-contained at the boundary. **Deployment change:** the
  webshell's TCP peer is now the TLS terminator itself — there is no
  internal proxy hop the backend implicitly trusts any more — so the
  terminator's address **must be listed in `MERCURY_TRUSTED_PROXIES`**,
  otherwise the forwarded headers are ignored (see
  [TLS & proxying](#tls--proxying)).
- If one of the two services crashes, the entrypoint stops the other one
  and the container exits — run it with a **restart policy**
  (`--restart=on-failure`, compose `restart: unless-stopped`, k8s default)
  so the stack comes back up as a whole.

## Build, load, publish

The image is produced by `nix/container.nix` and exposed as
`packages.<system>.container` — a docker-archive tarball:

```bash
nix build .#container
docker load -i ./result        # or: podman load -i ./result
```

To publish to a registry (docker-archive → OCI):

```bash
skopeo copy --dest-creds '<user>:<token>' \
  docker-archive:./result \
  docker://registry.example.org/mercury/mercury:0.0.1
```

A one-click release pipeline (GitHub Actions, runs on the GitHub push mirror)
is provided in `.github/workflows/release.yml`: dispatching it from the
Actions tab builds the image with Nix on a hosted runner and publishes it to
the GitHub Container Registry — tags `latest` and
`<version>-<short-commit-sha>` (version from `nix/container.nix`, e.g.
`ghcr.io/<owner>/<repo>:0.0.1-a1b2c3d4e5`). It authenticates with the
built-in `GITHUB_TOKEN` and publishes right after the build; the podman smoke
test below is not part of the pipeline — run it locally before dispatching a
release.

The image is built for the host architecture (`x86_64-linux` by default).
Rebuild on an aarch64 Nix machine (or a cross-building builder) for arm64
images. The version/tag is `0.0.1` (see `version` in `nix/container.nix`).
OCI labels and a Docker `HEALTHCHECK` (probes the backend's anonymous
`/api/healthz` directly at the public port every 30 s — the webshell answers
`/api` itself, no proxy hop in between) are part of the
image config.

A smoke test that loads the image into podman inside a NixOS VM and checks
frontend, backend, forwarded headers, volume ownership, healthcheck and
clean shutdown runs with:

```bash
nix build .#tests.<system>.container
```

## Running

**podman** (rootless, the tested path) and **docker** — a plain run, no
special flags:

```bash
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

`docker run` is identical (same flags). The restart policy is what brings the
stack back if one of the services dies — see [overview](#overview).

Rootless notes:

- Rootless podman/docker need **subordinate UID/GID ranges** for your user
  (the smoke test uses NixOS's `subUidRanges`/`subGidRanges`; on other
  distros `/etc/subuid` + `/etc/subgid`).
- Automatic HEALTHCHECK execution under rootless podman uses systemd user
  timers — enable lingering for the running user (`loginctl enable-linger
  <uid>`) or trigger checks on demand (`podman healthcheck run mercury`).
- For bind mounts under rootless podman, `--userns=keep-id` makes the
  container's uid 1000 your own host uid (then a host-side directory owned
  by you works directly).

`MERCURY_DATABASE_URL` and the `MERCURY_OIDC_*` variables are
the only required set — additionally, `MERCURY_SESSION_SIGNING_KEY` is required
outside `MERCURY_ENVIRONMENT=development` (so, in the image, always); without
a persistent key every restart invalidates existing session cookies. Everything
else has sane defaults. The container has no built-in file-based secret
loading — inject secrets as plain environment variables via your
orchestrator's secret mechanism (docker secrets must be materialised into env
by the runner, e.g. `env_file` in compose, or `--env-file`).

## Configuration reference

All variables are `MERCURY_*` environment variables, read by the backend (or,
where noted, the frontend/infrastructure).

### PostgreSQL connection string (required)

`MERCURY_DATABASE_URL` — a **PostgreSQL URL** (`postgres://`) or the libpq
keyword/value form:

| Part            | Meaning                                    | Notes                                          |
| --------------- | ------------------------------------------ | ---------------------------------------------- |
| `user:password` | Role name and password                     | Password omitted for trust auth                |
| `host`          | Postgres hostname or IP                    | Use a **TCP** host from inside the container   |
| `port`          | Postgres port                              | `5432` by default                              |
| path            | Database name                              | Must already exist (create it before first run)|
| `?sslmode=`     | TLS to the database                        | e.g. `sslmode=require` for remote databases    |

Examples:

```
postgres://mercury:secret@postgres.internal:5432/mercury
postgres://mercury:secret@10.0.0.5:5432/mercury?sslmode=require
```

A Unix-socket database is addressed through the `host` query parameter (the
value is the socket directory), e.g. the devenv development database:

```
postgres://<user>@/mercury?host=/path/to/.devenv/run/postgres&port=5432
```

Notes:

- The database **user must exist and own (or be able to create tables in)
  the database**. At startup the backend ensures the `app_events` event-store
  table automatically — no manual migrations.
- If the variable is unset the backend refuses to start with a message
  naming the variable.
- The schema lives in a single event-sourcing table (`app_events`); bid data
  is derived from the event stream, uploaded images are the only blob data
  (see [volume](#data-volume)).

### OIDC / authentication (required)

| Variable                        | Meaning                                    | Default  |
| ------------------------------- | ------------------------------------------ | -------- |
| `MERCURY_OIDC_AUTHORITY_URL`    | OIDC issuer root URL (no `.well-known/…`)  | —        |
| `MERCURY_OIDC_CLIENT_ID`        | Client id of this app registration         | —        |
| `MERCURY_OIDC_CLIENT_SECRET`    | Client secret                              | —        |
| `MERCURY_OIDC_PROVIDER_TYPE`    | `Zitadel`, `Entra` or `Generic`            | — (required choice, no default) |
| `MERCURY_SESSION_SIGNING_KEY`   | 128 hex characters (64 bytes) signing the session cookie | — (required outside development; ephemeral in development) |

For the `Entra` provider, admins are granted the Admin role through an app
role on the app registration: define an app role with the value `role.admin`
(App registrations → App roles) and assign it to the users or groups that
administer the platform (Enterprise application → Users and groups). The
role arrives at login in the `roles` claim.

The redirect URI registered with the provider must be
`https://<public-host>/api/signin-oidc` — the backend's OIDC callback path,
which the webshell handles directly at the public port (`/api/*` never
leaves the webshell). Register
`https://<public-host>/signedout` as a **post-logout redirect URI** as
well: the UI's "sign out of SSO" action performs RP-initiated logout
against that address (a plain logout only clears the local cookie). Set
`MERCURY_PUBLIC_URL` to the deployment origin when the public scheme/host
should be pinned rather than derived from incoming forwarded headers.

The authority must use **HTTPS**: outside the `MERCURY_ENVIRONMENT=development`
backend the container refuses to start with a plain-HTTP
`MERCURY_OIDC_AUTHORITY_URL` (this is the supported escape hatch for test
environments with a local mock IdP), and OIDC metadata over TLS is always
enforced there.

#### Sessions

Sessions are the backend's encrypted auth cookie with an **absolute 12-hour
expiry** (no sliding). There is no background token refresh; when the cookie
expires, the next request simply redirects through the standard OIDC
sign-in flow. That round-trip is **invisible** while the user still holds
an SSO session at the identity provider (the default for Zitadel/Entra
users), so users who are actively working rarely notice it. Consequences:

- A role change at the provider takes effect at the user's next sign-in, at
  most 12 hours after their last full login.
- A user who also ended their IdP session must sign in again explicitly —
  the challenge becomes the regular login prompt.
- A request that arrives after the cookie expired (e.g. a bid submitted
  exactly then) is answered with the 302 redirect to the IdP login
  challenge instead of being silently refreshed; the
  live-notification stream recovers on its own by re-running the sign-in
  flow.

### Optional

| Variable                              | Meaning                                              | Default                    |
| ------------------------------------- | ---------------------------------------------------- | -------------------------- |
| `MERCURY_PUBLIC_URL`                  | Optional public deployment origin as `proto://host[:port]` (no path/query/fragment/userinfo), e.g. `https://auctions.example.org`. Pins the OIDC redirect URI (`/api/signin-oidc`), post-logout redirect URI (`/signedout`), and reverse-proxy forwarded origin instead of deriving them from forwarded/host headers. Must be `https://` outside development; plain `http://` is only accepted with `MERCURY_ENVIRONMENT=development` | — (derived from request headers) |
| `MERCURY_AUCTION_MIN_BID_INCREMENT`   | Minimum over-bid amount                              | `0.50`                     |
| `MERCURY_ENVIRONMENT`                 | `development` or `production` (keep `production` in deployment) | `production` (set by image)|
| `MERCURY_TRUSTED_PROXIES`             | Comma-separated proxy IPs whose `X-Forwarded-*` headers the backend trusts. Must now list the **TLS terminator itself**: the webshell's TCP peer is the terminator, and without this list the forwarded headers are ignored (there is no internal proxy hop any more) | (loopback only) |
| `MERCURY_IMAGE_STORAGE_BASE_PATH`     | Image storage directory (advanced; see volume)       | `/var/lib/mercury/data/images` (set by image) |
| `MERCURY_BACKEND_URL`                 | Where the frontend's SSR code reaches the backend API. The image sets it to the webshell's container-internal address, so SSR never dials the public origin | set by image |
| `MERCURY_STATIC_ROOT`                 | Absolute path to the SvelteKit client build output; when set, the webshell serves `/_app/immutable/*` assets directly from it (precompressed `.gz`/`.br` variants, immutable cache headers) | — (set by image) |
| `MERCURY_FRONTEND_URL`                | Internal http URL of the SvelteKit node server; when set, the webshell reverse-proxies every request it does not handle itself to it | — (set by image) |

Example — TLS terminator running on a fixed address in front of the
container (this is now the normal setup, since the terminator's address
must be listed for the forwarded headers to be honoured at all):

```
MERCURY_TRUSTED_PROXIES=10.0.0.5,10.0.0.6
```

**Rate limiting does not depend on this list.** Authenticated requests are
throttled per user (a fixed-window budget keyed on the user's id, shared
across all endpoints); anonymous requests are not throttled.
`MERCURY_TRUSTED_PROXIES` only restores the real client IP (plus scheme/host)
for redirects, OIDC and logging — the throttle buckets are keyed on the
authenticated user, not on the client address.

## Data volume

Uploaded images (auction photos under `data/images/auctions/`, profile
pictures under `data/images/users/`, `*.bin` files keyed by GUID) are stored
in the volume mounted at:

```
/var/lib/mercury
├── data/
│   └── images/
│       ├── auctions/<guid>.bin
│       └── users/<guid>.bin
└── tmp/          (service scratch space)
```

- `/var/lib/mercury` is declared as a docker/podman **VOLUME**, so a plain
  `docker run` gets an anonymous volume — attach a named volume or bind
  mount for persistence across container replacement:
  `-v mercury-images:/var/lib/mercury` (named) or
  `-v /srv/mercury:/var/lib/mercury` (bind).
- All processes run as **uid/gid 1000** (user `mercury`). Named volumes
  inherit the ownership from the image; **bind mounts must be owned by uid
  1000 on the host** (`chown 1000:1000 /srv/mercury`), or use
  `--userns=keep-id` under rootless podman.
- Backup: `podman run --rm -v mercury-images:/data alpine tar czf - -C /data .`
- Back up **both** stores: the event store in PostgreSQL is the source of truth for every
  auction and bid, and the volume holds the uploaded image blobs the events point at. Cover
  PostgreSQL with your standard tooling (`pg_dump` or `pg_basebackup` + WAL archiving) and the
  volume with the command above.

## TLS & proxying

The container speaks plain HTTP on port 8080 and must not be exposed publicly —
put a TLS terminator in front of it (your ingress, load balancer, or reverse
proxy). The contract:

1. **TLS terminator → webshell**: must forward to the container's port 8080
   and set `X-Forwarded-Proto: https`, the public `Host` (with a matching
   `X-Forwarded-Host`), and `X-Forwarded-For` **from the connection peer** —
   discarding whatever the client sent. Overwriting at the boundary is what
   keeps clients from spoofing their address through the chain, which passes
   `X-Forwarded-For` through untouched. Standard behaviour of
   nginx/traefik/caddy/HAProxy deployments. The terminator's address must
   also be listed in `MERCURY_TRUSTED_PROXIES`: the webshell's TCP peer is
   the terminator itself, and there is no internal proxy hop it implicitly
   trusts any more — without the entry, the forwarded headers are ignored
   and the backend would derive the wrong scheme, host and client IP.
2. **Rust webshell (public entry, port 8080)**: the single entry point. It
   handles `/api/*` itself, serves the `/_app/immutable/*` static assets
   directly from the client build output (`MERCURY_STATIC_ROOT`,
   precompressed `.gz`/`.br` variants with immutable cache headers), and
   reverse-proxies every other request to the node server
   (`MERCURY_FRONTEND_URL`). On the way through it passes
   `X-Forwarded-For` untouched (the terminator owns it), forwards
   `X-Forwarded-Proto` (the terminator's value, else `http`), and sets
   `X-Forwarded-Host` from the request `Host` — or pins both to
   `MERCURY_PUBLIC_URL` when that is set. It re-derives scheme, host
   and client IP from the forwarded headers, keeping OIDC redirect URIs and
   cookies correct. Request bodies are capped at 30 MiB, pairing with the
   frontend's `BODY_SIZE_LIMIT=30M`; keep `client_max_body_size 30m` at the
   terminator in sync.
3. **SvelteKit node server (loopback, 127.0.0.1:3000)**: serves SSR and its
   own static files (e.g. the favicon). It derives the request origin
   dynamically from `X-Forwarded-Proto`/`X-Forwarded-Host`
   (`PROTOCOL_HEADER`/`HOST_HEADER`), so SSR URLs and redirects are correct
   on any public host. Its server-side API calls go straight to the webshell
   over the container-internal loopback (`MERCURY_BACKEND_URL`, set by the
   image), so the container does **not** need to be able to reach its own
   public hostname, and they preserve the client's `X-Forwarded-For` so the
   backend sees the real client address.

The list is also the place for an upstream hop that *appends* its own
address to `X-Forwarded-For` (e.g. a managed load balancer you cannot
configure to strip client-supplied values): add every such hop, in addition
to the terminator.

Do **not** send `X-Forwarded-*` headers from untrusted clients directly to
the container port — only the TLS terminator should reach it.

**Publish only on the standard port 443.** The SvelteKit frontend checks
form-POST origins against the request origin it derives from the forwarded
headers (without a port); a browser always includes non-default ports in
its `Origin` header, so a deployment on e.g. `:8443` would have every form
POST rejected. If a non-443 port is unavoidable, forward `X-Forwarded-Port`
from the TLS terminator and set
`PORT_HEADER=x-forwarded-port` in the container environment so the frontend
compares against the full public origin instead.

### Security headers

The webshell stamps a baseline on every response it sends — its own `/api`
and static-asset answers as well as the reverse-proxied ones:
`X-Content-Type-Options: nosniff`, `Referrer-Policy:
strict-origin-when-cross-origin`, and `X-Frame-Options: DENY`. What it
deliberately does **not** set is `Strict-Transport-Security` (HSTS): the
container speaks plain HTTP, so HSTS is only meaningful over TLS and belongs
at the terminator. Send e.g. `Strict-Transport-Security:
max-age=31536000; includeSubDomains` from your ingress — the complete
example below sets HSTS and the non-script `Content-Security-Policy`
directives. Script and style protection is sent by the **app itself** as a
per-request nonce CSP (`csp` in the `sveltekit()` plugin options in
`frontend/vite.config.ts`), because
SvelteKit's production bootstrap is an inline script: a static
`script-src` at the terminator would block it, and browsers enforce every
CSP header as an intersection. The integration test runs the real browser
journey behind exactly these headers. The container will pass your headers
through untouched.

### Example TLS terminator (nginx)

Copy-paste starting point for a deployment where this proxy terminates TLS
in front of the container. Adjust `server_name`, the certificate paths and
the upstream address; everything else can stay as-is.

```nginx
# /etc/nginx/conf.d/mercury.conf — TLS terminator for Project Mercury.
upstream mercury {
    # The container is published as e.g. `podman run -p 8080:8080`.
    # Point this at the published port on the same host, or at the
    # container host's address.
    server 127.0.0.1:8080;
    keepalive 16;
}

# Redirect plain-HTTP traffic to HTTPS; keep the ACME challenge local.
server {
    listen 80;
    listen [::]:80;
    server_name auctions.example.org;

    location /.well-known/acme-challenge/ {
        root /var/www/acme;
    }
    location / {
        return 301 https://$host$request_uri;
    }
}

server {
    listen 443 ssl;
    listen [::]:443 ssl;
    # nginx >= 1.25.1; on older releases use: listen 443 ssl http2;
    http2 on;
    server_name auctions.example.org;

    # ---- TLS ------------------------------------------------------------
    ssl_certificate     /etc/letsencrypt/live/auctions.example.org/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/auctions.example.org/privkey.pem;
    ssl_protocols TLSv1.2 TLSv1.3;
    ssl_prefer_server_ciphers off;
    ssl_session_timeout 1d;
    ssl_session_cache shared:mercury_tls:10m;
    ssl_session_tickets off;

    # ---- Security headers -------------------------------------------------
    # HSTS is cached aggressively by browsers: start with a small max-age
    # (e.g. 300) if reverting to HTTP must stay possible, then raise it.
    add_header Strict-Transport-Security "max-age=31536000; includeSubDomains" always;
    add_header X-Content-Type-Options "nosniff" always;
    add_header X-Frame-Options "DENY" always;
    add_header Referrer-Policy "strict-origin-when-cross-origin" always;
    add_header Permissions-Policy "camera=(), microphone=(), geolocation=()" always;
    # Everything except script/style policies: the app itself sends those as
    # a per-request nonce CSP (csp in the sveltekit() plugin options in
    # frontend/vite.config.ts — its production bootstrap is an inline script).
    # Browsers intersect ALL CSP headers, so do NOT add
    # script-src, style-src or default-src here: a nonce-less script-src
    # would block the app's bootstrap, and only the app knows the nonces.
    add_header Content-Security-Policy "img-src 'self' data: https:; font-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'self'; form-action 'self'; frame-ancestors 'none'" always;

    server_tokens off;

    # ---- Uploads ------------------------------------------------------------
    # Image uploads traverse this proxy as well; keep in sync with the
    # container (webshell request cap 30 MiB, SvelteKit BODY_SIZE_LIMIT=30M).
    client_max_body_size 30m;

    # ---- Proxying ------------------------------------------------------------
    location / {
        proxy_pass http://mercury;
        proxy_http_version 1.1;
        proxy_set_header Connection "";

        # Forwarded-header contract: the container must learn the *public*
        # scheme, host and client address. These directives overwrite
        # anything a client sent — X-Forwarded-For is set from the
        # connection peer ($remote_addr), discarding any client-supplied
        # value, so no forged X-Forwarded-* header reaches the container.
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-Proto https;
        proxy_set_header X-Forwarded-Host $host;
        proxy_set_header X-Forwarded-For $remote_addr;

        # Server-sent events (live bid notifications) are long-lived and
        # unbuffered; the backend sends X-Accel-Buffering: no, which
        # external proxies like this one honour.
        proxy_read_timeout 1h;
        proxy_buffering off;
    }

    access_log /var/log/nginx/mercury.access.log;
    error_log  /var/log/nginx/mercury.error.log warn;
}
```

Notes:

- Keep the container's port 8080 unreachable from untrusted networks
  (firewall / dedicated podman network): this proxy is the only intended
  client, and the forwarded-header contract above is what makes spoofed
  `X-Forwarded-*` headers harmless.
- A deployment on a non-default port (e.g. `:8443`) breaks SvelteKit's
  form-POST origin check — publish on 443, or forward `X-Forwarded-Port`
  from the TLS terminator and set `PORT_HEADER=x-forwarded-port` in the
  container environment.
- The CSP's `img-src https:` allows IdP-hosted profile pictures; tighten it
  to your identity provider's host if you prefer.

### Read-only root filesystem

The image is prepared to run with a read-only root filesystem — the
recommended hardening:

```bash
podman run -d --restart=on-failure --name mercury \
  --read-only --tmpfs /tmp \
  -p 8080:8080 \
  -v mercury-images:/var/lib/mercury \
  ...
```

Everything stateful already lives outside the root filesystem: neither
process writes anywhere outside the `/var/lib/mercury` volume (uploaded
images and service scratch space) and the `/tmp` tmpfs. The
smoke test (`nix build .#tests.<system>.container`) runs this exact
configuration.

## Health, logs, shutdown

- **HEALTHCHECK** (docker/podman-native): `GET /api/healthz` directly at the
  public port every 30 s — the webshell answers `/api` itself, so the probe
  reaches the backend with no proxy hop in between. `docker ps`/`podman ps`
  shows `healthy`/`unhealthy`, orchestrators can use it as a readiness
  probe. Under rootless podman, automatic execution uses systemd user
  timers (enable lingering) and `podman healthcheck run mercury` triggers a
  check on demand.
- **Logs**: the entrypoint and both services write straight to the
  container's stdout/stderr — `docker logs` / `podman logs` show everything,
  no flags needed. The backend defaults to `info`; set `RUST_LOG=debug` to
  include per-request logs (method, URI, response status, latency) and other
  debug diagnostics.
- **Shutdown**: `docker stop`/`podman stop` sends SIGTERM to tini, which
  forwards it to the entrypoint; both services are stopped gracefully
  (a few seconds) and the container exits cleanly.

## Constraints

- **Single instance.** Live bid notifications (SSE) and the event
  projection run in-process; run exactly one container per deployment and
  scale vertically.
- **Whole-container restarts.** There is no per-service supervisor inside
  the container: if one service crashes, the container exits and the
  runtime's restart policy brings the (whole) stack back — a few seconds of
  downtime. This keeps the image simple; use the restart policy rather than
  expecting partial recovery.
- Postgres must be reachable over TCP from the container.
- Session/auth state lives in the OIDC flow + backend cookies; no local
  state outside the database and the image volume.
