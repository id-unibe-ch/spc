{
  pkgs,
  ...
}:

{
  packages = [
    pkgs.git
    pkgs.google-chrome
    pkgs.chromedriver
  ];
  languages.rust.enable = true;

  git-hooks.hooks = {
    trim-trailing-whitespace.enable = true;
    check-added-large-files.enable = true;
    shellcheck.enable = true;
    check-json.enable = true;
    check-yaml.enable = true;
    check-toml.enable = true;
    check-executables-have-shebangs.enable = true;
    terraform-format.enable = true;
    clippy.enable = true;
    rustfmt.enable = true;
  };
}
