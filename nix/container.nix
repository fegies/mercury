# OCI container image for Project Mercury.
#
# A single image containing both production processes, started by a small
# entrypoint script under tini (PID 1):
#   - Rust webshell backend (0.0.0.0:8080, the only exposed port) — the
#     single public entry point: /api routes, /_app/immutable/* static
#     assets (served straight from the vite build baked into the image)
#     and a reverse proxy for every other request to:
#   - SvelteKit frontend (adapter-node, 127.0.0.1:3000, loopback only)
#
# Build & load:
#   nix build .#container
#   docker load -i ./result   # or: podman load -i ./result
#
# Runtime contract (see docs/DEPLOYMENT.md for the full reference):
#   - Fully rootless: everything runs as the unprivileged user mercury
#     (uid 1000) — the image sets User=1000, no process ever runs as root.
#     Rootless podman/docker work (subuid/subgid assumed configured);
#     publishing the port is e.g. -p 8080:8080.
#   - /var/lib/mercury is declared as a VOLUME and pre-owned by uid 1000 in
#     the image; uploaded images live in data/images/{auctions,users}. Bind
#     mounts must be owned by uid 1000 on the host (chown 1000:1000), or use
#     --userns=keep-id on rootless podman.
#   - TLS is terminated upstream; the container speaks plain HTTP on :8080.
#     The webshell derives X-Forwarded-Proto/Host itself and passes
#     X-Forwarded-For through untouched, so the upstream TLS terminator
#     MUST set X-Forwarded-Proto, Host and X-Forwarded-For (from the
#     connection peer, discarding client-supplied values) and its IP must
#     be listed in MERCURY_TRUSTED_PROXIES — there is no longer an internal
#     loopback proxy hop that the backend implicitly trusts.
#   - If either service dies, the entrypoint stops the remaining one and
#     exits, letting the container restart as a whole (use a restart
#     policy, e.g. podman run --restart=on-failure).
#   - No privileges required: no capabilities, no cgroup configuration.
#   - Configuration is passed as environment variables (e.g.
#     MERCURY_DATABASE_URL, MERCURY_OIDC_AUTHORITY_URL); see
#     docs/DEPLOYMENT.md.
{
  lib,
  dockerTools,
  runCommand,
  tini,
  nodejs-slim,
  backend,
  writeShellApplication,
  busybox,
  frontend,
  cacert,
}: let
  version = "0.0.1";
  stateDir = "/var/lib/mercury";

  mercury-etc = runCommand "mercury-etc" {} ''
    mkdir -p $out/etc

    cat > $out/etc/passwd <<'EOF'
    root:x:0:0:System administrator:/root:/bin/false
    mercury:x:1000:1000:Project Mercury service user:/var/lib/mercury:/bin/false
    nobody:x:65534:65534:Kernel Overflow User:/nonexistent:/bin/false
    EOF

    cat > $out/etc/group <<'EOF'
    root:x:0:
    mercury:x:1000:
    nobody:x:65534:
    EOF

    # /etc/resolv.conf is deliberately NOT baked in: 127.0.0.11 is the
    # docker/podman embedded DNS stub and would break resolution on runtimes
    # that mount their own resolv.conf (k8s CNI, plain runc). The container
    # runtime supplies a working one for every supported setup.
  '';

  # Entrypoint: starts both services; exits (killing the other) when either
  # dies, so the container runtime can restart the stack as a whole.
  # tini (PID 1) forwards SIGTERM and reaps orphans. Everything runs as uid
  # 1000 (the image's User) — no privilege drops needed.
  entrypoint = writeShellApplication {
    name = "mercury-entrypoint";
    runtimeInputs = [busybox];

    text = ''
      mkdir -p ${stateDir}/data/images ${stateDir}/tmp

      ${nodejs-slim}/bin/node ${frontend}/build/index.js &
      ${backend}/bin/webshell &

      shutdown() {
        #shellcheck disable=SC2046
        kill $(jobs -p) 2>/dev/null
        wait
        exit 0
      }
      trap shutdown TERM INT

      wait -n
    '';
  };
in
  dockerTools.buildLayeredImage {
    name = "mercury";
    tag = version;

    contents = [
      tini
      entrypoint
      busybox
      mercury-etc
      # The backend's HTTP client (rustls) verifies OIDC/TLS peers against
      # the system trust store.
      cacert
    ];

    extraCommands = ''
      # Directory skeleton, pre-owned by the service user so fresh named
      # volumes start out writable (bind mounts must be chowned to 1000:1000
      # on the host).
      mkdir -p root tmp var/lib/mercury/data/images var/lib/mercury/tmp
    '';

    fakeRootCommands = ''
      chmod 1777 tmp
      chmod 700 root
      chown 1000:1000 var/lib/mercury var/lib/mercury/data/images var/lib/mercury/tmp
    '';

    config = {
      Entrypoint = [
        "${tini}/bin/tini"
        "--"
        "${entrypoint}/bin/mercury-entrypoint"
      ];

      User = "1000";

      Env = [
        "PATH=/bin:/sbin"
        "HOME=${stateDir}"
        "NODE_ENV=production"
        "HOST=127.0.0.1"
        "PORT=3000"
        "PROTOCOL_HEADER=x-forwarded-proto"
        "HOST_HEADER=x-forwarded-host"
        # SSR API calls target the backend directly over the internal
        # loopback, so the frontend never dials the public origin.
        "MERCURY_BACKEND_URL=http://127.0.0.1:8080"
        # The webshell is the single public listener; the node server stays
        # on loopback and is reachable only through it.
        "MERCURY_BIND_URL=http://0.0.0.0:8080"
        "MERCURY_ENVIRONMENT=production"
        "MERCURY_IMAGE_STORAGE_BASE_PATH=${stateDir}/data/images"
        "TMPDIR=${stateDir}/tmp"
        # Content-hashed vite build output shipped inside the image; the
        # webshell serves /_app/immutable/* from here (precompressed
        # .gz/.br variants included).
        "MERCURY_STATIC_ROOT=${frontend}/build/client"
        # The webshell reverse-proxies every non-/api request to the node
        # SSR server on the loopback.
        "MERCURY_FRONTEND_URL=http://127.0.0.1:3000"
        # Photo uploads traverse the node server (SSR re-sends them to the
        # backend); adapter-node defaults to 512 KiB. 30 MiB pairs with the
        # webshell's own 30 MiB request cap, so bodies up to the cap
        # survive both hops.
        "BODY_SIZE_LIMIT=30M"
      ];

      ExposedPorts = {
        "8080/tcp" = {};
      };

      Volumes = {
        ${stateDir} = {};
      };

      # Probes /api/healthz (the backend's anonymous liveness endpoint)
      # directly at the public port — the backend answers /api itself, with
      # no proxy hop in between. node is already part of the image, so this
      # needs no extra dependency.
      Healthcheck = {
        Test = [
          "CMD"
          "${nodejs-slim}/bin/node"
          "-e"
          "fetch('http://127.0.0.1:8080/api/healthz').then(r=>process.exit(r.ok?0:1)).catch(()=>process.exit(1))"
        ];
        # Durations in the image config JSON are nanoseconds (docker's
        # Dockerfile "30s" syntax only applies at Dockerfile-parse time).
        Interval = 30000000000;
        Timeout = 5000000000;
        Retries = 3;
        StartPeriod = 30000000000;
      };

      Labels = {
        "org.opencontainers.image.title" = "mercury";
        "org.opencontainers.image.description" =
          "Project Mercury auction platform (SvelteKit frontend + Rust webshell single entry point)";
        "org.opencontainers.image.version" = version;
        "org.opencontainers.image.licenses" = "MIT";
      };
    };

    meta = with lib; {
      description = "Project Mercury OCI container (SvelteKit frontend + Rust webshell single entry point)";
      license = licenses.mit;
      platforms = platforms.linux;
    };
  }
