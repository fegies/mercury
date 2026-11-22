# Rust webshell backend for Project Mercury.
{
  lib,
  sources,
  rustPlatform,
}:
rustPlatform.buildRustPackage rec {
  pname = "mercury-backend";
  version = "0.0.1";

  src = sources;

  cargoLock.lockFile = sources + "/Cargo.lock";

  # The image only runs the API server binary; the openapi spec generator is
  # a dev-time tool and stays out of it.
  cargoBuildFlags = ["--bin" "webshell"];

  meta = with lib; {
    description = "Project Mercury auction platform backend";
    license = licenses.mit;
    platforms = platforms.linux;
  };
}
