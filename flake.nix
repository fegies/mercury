{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.05";
    systems.url = "github:nix-systems/default";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    devenv = {
      url = "github:cachix/devenv";
      inputs = {
        nixpkgs.follows = "nixpkgs";
      };
    };
  };

  nixConfig = {
    extra-trusted-public-keys = "devenv.cachix.org-1:w1cLUi8dv3hnoSPGAuibQv+f9TZLr6cv/Hm9XgU50cw=";
    extra-trusted-substituters = "https://devenv.cachix.org";
  };

  outputs = {
    self,
    nixpkgs,
    devenv,
    rust-overlay,
    systems,
    ...
  } @ inputs: let
    forEachSystem = nixpkgs.lib.genAttrs (import systems);
  in {
    devShells =
      forEachSystem
      (system: let
        pkgs = nixpkgs.legacyPackages.${system};
      in {
        default = devenv.lib.mkShell {
          inherit inputs pkgs;
          modules = [
            {
              # https://devenv.sh/reference/options/
              packages = with pkgs; [
                nodejs_26
                prettier
                postgresql
                jq
              ];

              languages.rust = {
                enable = true;
                channel = "stable";
                components = ["rustc" "cargo" "clippy" "rustfmt" "rust-analyzer" "rust-src"];
              };

              languages = {
                dotnet = {
                  enable = true;
                  package = pkgs.dotnet-sdk_10;
                };
              };

              services.postgres = {
                enable = true;
                package = pkgs.postgresql_18;
                initialDatabases = [
                  {name = "mercury";}
                ];
              };

              processes = {
                # backend.exec = "cd backend && export RUST_BACKTRACE=1 && exec cargo watch -x run";
                frontend.exec = "cd frontend && exec npm run dev";
              };

              # Dev defaults for the Rust backend (backend-rs/webshell):
              # devenv's postgres is socket-only (no TCP) with trust auth
              # for the current OS user. tokio-postgres reaches it through
              # the URL's host query parameter, whose value is the socket
              # directory; the socket only exists while `devenv up` is
              # running. The OIDC variables stay unset — start the mock IdP
              # (`nix run .#oidc-provider-mock -- -H 127.0.0.1 -p 9400`)
              # and export MERCURY_OIDC_* by hand before running the
              # backend.
              enterShell = ''
                export MERCURY_BIND_URL="http://127.0.0.1:5023"
                export MERCURY_ENVIRONMENT="development"
                export MERCURY_DATABASE_URL="postgres://$(id -un)@/mercury?host=''${DEVENV_ROOT:-$PWD}/.devenv/run/postgres&port=5432"
              '';
            }
          ];
        };
      });

    packages =
      forEachSystem
      (system: let
        pkgs = nixpkgs.legacyPackages.${system};
        backend = self.packages.${system}.server;
        frontend = pkgs.callPackage (import ./nix/frontend_package.nix) {sources = ./frontend;};
      in {
        devenv-up = self.devShells.${system}.default.config.procfileScript;

        # The API backend (Rust webshell).
        server = pkgs.callPackage (import ./nix/backend_package.nix) {
          sources = ./backend-rs;
        };
        # alias matching the rest of the repo
        inherit backend;

        inherit frontend;

        # All-in-one rootless OCI container: Rust webshell backend as the
        # single public entry point on :8080 (API + static assets + reverse
        # proxy to the SvelteKit frontend), started by an entrypoint script
        # under tini as PID 1. See docs/DEPLOYMENT.md.
        container = pkgs.callPackage (import ./nix/container.nix) {
          inherit backend frontend;
        };

        # Mock OpenID Connect provider used by the integration tests.
        oidc-provider-mock = pkgs.callPackage (import ./nix/oidc_mock.nix) {};
      });

    tests =
      forEachSystem
      (system: let
        pkgs = nixpkgs.legacyPackages.${system};
      in {
        # End-to-end integration test: a NixOS VM drives the full stack —
        # PostgreSQL, the mock IdP, the Rust webshell backend, the SvelteKit
        # frontend, nginx — with a real headless browser. It was disabled
        # while /api/events/stream was pending (the journey asserts live
        # notifications over it); both the SSE pipeline and the expiry worker
        # it also exercises are ported now.
        integration = import ./tests/integration.nix {
          inherit nixpkgs system;
          backend = self.packages.${system}.server;
          frontend = self.packages.${system}.frontend;
          oidc-provider-mock = self.packages.${system}.oidc-provider-mock;
        };

        # Smoke test for the OCI container image (see docs/DEPLOYMENT.md).
        container = import ./tests/container.nix {
          inherit nixpkgs system;
          container = self.packages.${system}.container;
          oidc-provider-mock = self.packages.${system}.oidc-provider-mock;
        };
      });
  };
}
