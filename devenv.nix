{
  pkgs,
  ...
}:

{
  packages = [
    pkgs.git
  ]
  ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [
    pkgs.pkg-config
    pkgs.gtk3
    pkgs.webkitgtk_4_1
    pkgs.glib-networking
  ];
  # WebKitGTK needs glib-networking's TLS module to load HTTPS pages.
  enterShell = pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isLinux ''
    export GIO_EXTRA_MODULES="${pkgs.glib-networking}/lib/gio/modules''${GIO_EXTRA_MODULES:+:$GIO_EXTRA_MODULES}"
  '';
  languages.rust.enable = true;
  languages.javascript.enable = true;

  git-hooks.hooks = {
    trim-trailing-whitespace.enable = true;
    check-added-large-files.enable = true;
    shellcheck.enable = true;
    check-json.enable = true;
    check-yaml.enable = true;
    check-toml.enable = true;
    check-executables-have-shebangs.enable = true;
    clippy = {
      enable = true;
      always_run = true;
      settings = {
        extraArgs = "--locked --all-targets";
        allFeatures = true;
        denyWarnings = true;
      };
    };
    rustfmt.enable = true;
  };
}
