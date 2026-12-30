{
  description = "spc - CLI, TUI, and desktop GUI for the University of Bern ServiceNow portal";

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
      linuxWebview =
        pkgs:
        lib.optionals pkgs.stdenv.hostPlatform.isLinux [
          pkgs.gtk3
          pkgs.webkitgtk_4_1
          # TLS backend for WebKitGTK; without it HTTPS pages stay blank.
          pkgs.glib-networking
        ];

      # Builds one binary crate of the workspace.
      mkPackage =
        pkgs:
        {
          pname,
          description,
          # Library crates whose tests run with this package.
          testPackages ? [ ],
          extraPostInstall ? "",
        }:
        pkgs.rustPlatform.buildRustPackage {
          inherit pname;
          inherit (cargoToml.workspace.package) version;

          src = lib.fileset.toSource {
            root = ./.;
            fileset = lib.fileset.unions [
              ./Cargo.toml
              ./Cargo.lock
              ./LICENSE-MIT
              (lib.fileset.difference ./crates (lib.fileset.maybeMissing ./crates/spc-gui/gen))
            ];
          };

          cargoLock.lockFile = ./Cargo.lock;
          cargoBuildFlags = [
            "--package"
            pname
          ];
          cargoTestFlags = lib.concatMap (name: [
            "--package"
            name
          ]) ([ pname ] ++ testPackages);

          buildInputs = [ pkgs.aws-lc ] ++ linuxWebview pkgs;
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
          postInstall = extraPostInstall;

          meta = {
            inherit description;
            license = with lib.licenses; [
              mit
              asl20
            ];
            mainProgram = pname;
            platforms = systems;
          };
        };

      mkSpc =
        pkgs:
        mkPackage pkgs {
          pname = "spc";
          description = "CLI and TUI for the University of Bern ServiceNow portal";
          testPackages = [
            "spc-core"
            "spc-tui"
          ];
        };

      mkSpcGui =
        pkgs:
        mkPackage pkgs {
          pname = "spc-gui";
          description = "Desktop GUI for the University of Bern ServiceNow portal";
          extraPostInstall = lib.optionalString pkgs.stdenv.hostPlatform.isLinux ''
            install -Dm644 ${./crates/spc-gui/icons/128x128.png} \
              "$out/share/icons/hicolor/128x128/apps/spc.png"
            install -d "$out/share/applications"
            cat > "$out/share/applications/spc.desktop" <<EOF
            [Desktop Entry]
            Type=Application
            Name=spc
            Comment=Desktop GUI for the University of Bern ServiceNow portal
            Exec=$out/bin/spc-gui
            Icon=spc
            Terminal=false
            Categories=Office;Network;
            EOF
          '';
        };

      mkGhSpcIssue =
        pkgs: spc:
        pkgs.stdenvNoCC.mkDerivation {
          pname = "gh-spc-issue";
          inherit (cargoToml.workspace.package) version;
          src = ./extensions/gh-spc-issue;
          nativeBuildInputs = [ pkgs.makeWrapper ];
          nativeInstallCheckInputs = [ pkgs.gh ];

          installPhase = ''
            runHook preInstall
            install -Dm755 gh-spc-issue "$out/bin/gh-spc-issue"
            wrapProgram "$out/bin/gh-spc-issue" \
              --prefix PATH : ${lib.makeBinPath [ spc ]}
            runHook postInstall
          '';

          doInstallCheck = true;
          installCheckPhase = ''
            runHook preInstallCheck
            export HOME="$TMPDIR/home"
            export XDG_DATA_HOME="$HOME/.local/share"
            export GH_CONFIG_DIR="$HOME/.config/gh"
            export GH_NO_UPDATE_NOTIFIER=1
            export GH_NO_EXTENSION_UPDATE_NOTIFIER=1
            mkdir -p "$XDG_DATA_HOME/gh/extensions"
            ln -s "$out/bin" "$XDG_DATA_HOME/gh/extensions/gh-spc-issue"
            gh spc-issue develop --help | grep -- --checkout
            runHook postInstallCheck
          '';

          meta = {
            description = "Create GitHub issues from ServiceNow tickets with spc";
            license = with lib.licenses; [
              mit
              asl20
            ];
            mainProgram = "gh-spc-issue";
            platforms = systems;
          };
        };
    in
    {
      packages = forAllSystems (pkgs: rec {
        spc = mkSpc pkgs;
        spc-gui = mkSpcGui pkgs;
        gh-spc-issue = mkGhSpcIssue pkgs spc;
        default = spc;
      });

      apps = forAllSystems (
        pkgs:
        let
          packages = self.packages.${pkgs.stdenv.hostPlatform.system};
        in
        {
          default = {
            type = "app";
            program = lib.getExe packages.default;
          };
          spc-gui = {
            type = "app";
            program = lib.getExe packages.spc-gui;
          };
        }
      );

      overlays.default = final: _prev: {
        spc = mkSpc final;
        spc-gui = mkSpcGui final;
        gh-spc-issue = mkGhSpcIssue final final.spc;
      };

      checks = forAllSystems (pkgs: {
        inherit (self.packages.${pkgs.stdenv.hostPlatform.system}) spc spc-gui gh-spc-issue;
      });

      formatter = forAllSystems (pkgs: pkgs.nixfmt);
    };
}
