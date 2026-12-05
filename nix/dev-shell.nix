{ pkgs }:

pkgs.mkShell {
  packages = [
    pkgs.cargo
    pkgs.clang
    pkgs.clang-tools
    pkgs.clippy
    pkgs.cmake
    pkgs.git
    pkgs.ninja
    pkgs.pkg-config
    pkgs.protobuf
    pkgs.rust-analyzer
    pkgs.rustc
    pkgs.rustfmt
    pkgs.rustPlatform.bindgenHook
  ];
  buildInputs = pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [ pkgs.fcitx5 ];
  RUST_SRC_PATH = "${pkgs.rustPlatform.rustLibSrc}";
}
