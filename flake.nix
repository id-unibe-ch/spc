{
  description = "spc - CLI and TUI for the University of Bern ServiceNow portal";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      inherit (nixpkgs) lib;
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];
      forAllSystems = f: lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
      cargoToml = lib.importTOML ./Cargo.toml;

      mkSpc =
        pkgs:
        pkgs.rustPlatform.buildRustPackage {
          pname = cargoToml.package.name;
          inherit (cargoToml.package) version;

          src = lib.fileset.toSource {
            root = ./.;
            fileset = lib.fileset.unions [
              ./Cargo.toml
              ./Cargo.lock
              ./build.rs
              ./src
            ];
          };

          cargoLock.lockFile = ./Cargo.lock;

          buildInputs = [
            pkgs.aws-lc
          ]
          ++ lib.optionals pkgs.stdenv.hostPlatform.isLinux [
            pkgs.gtk3
            pkgs.webkitgtk_4_1
            # TLS backend for WebKitGTK; without it HTTPS pages stay blank.
            pkgs.glib-networking
          ];
          # Darwin's stdenv provides the Apple SDK frameworks for WKWebView.
          # wrapGAppsHook3 exposes glib-networking and GSettings schemas at runtime.
          nativeBuildInputs = [
            pkgs.pkg-config
          ]
          ++ lib.optionals pkgs.stdenv.hostPlatform.isLinux [ pkgs.wrapGAppsHook3 ];
          # The HTTP client loads the system CA store even for local mock servers.
          nativeCheckInputs = [ pkgs.cacert ];
          # Nix may run builders on a zero-width pseudo-terminal, which makes
          # comfy-table wrap every cell; give table-rendering tests a real width.
          preCheck = ''
            if [ -t 1 ]; then stty cols 200 rows 50 <&1 2>/dev/null || true; fi
          '';

          meta = {
            description = "CLI and TUI for the University of Bern ServiceNow portal";
            license = with lib.licenses; [
              mit
              asl20
            ];
            mainProgram = "spc";
            platforms = systems;
          };
        };
    in
    {
      packages = forAllSystems (pkgs: rec {
        spc = mkSpc pkgs;
        default = spc;
      });

      apps = forAllSystems (pkgs: {
        default = {
          type = "app";
          program = lib.getExe self.packages.${pkgs.stdenv.hostPlatform.system}.default;
        };
      });

      overlays.default = final: _prev: { spc = mkSpc final; };

      checks = forAllSystems (pkgs: {
        spc = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
      });

      formatter = forAllSystems (pkgs: pkgs.nixfmt);
    };
}
