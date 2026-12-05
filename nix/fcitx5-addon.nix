# The addon links against the Fcitx5 core headers and C++ runtime from the
# caller's package set, so it must be built with the user's nixpkgs. The daemon
# stays a fixed package and is referenced only by its store path.
{
  daemon,
  pkgs,
}:

let
  inherit (pkgs) lib;
  version = (builtins.fromTOML (builtins.readFile ../Cargo.toml)).workspace.package.version;
  filteredSource = import ./source.nix {
    inherit lib;
    root = ../.;
  };
in
pkgs.stdenv.mkDerivation {
  pname = "beankey-fcitx5-addon";
  inherit version;
  src = filteredSource "beankey-fcitx5-source" [
    "Cargo.toml"
    "LICENSE"
    "ipc"
    "fcitx5"
  ];
  nativeBuildInputs = [
    pkgs.cmake
    pkgs.ninja
    pkgs.pkg-config
    pkgs.protobuf
  ];
  buildInputs = [
    pkgs.fcitx5
    pkgs.protobuf
  ];
  configurePhase = ''
    runHook preConfigure
    cmake -S fcitx5 -B build -G Ninja \
      -DCMAKE_BUILD_TYPE=Release \
      -DCMAKE_INSTALL_PREFIX="$out" \
      -DCMAKE_INSTALL_LIBDIR=lib \
      -DBEANKEY_DAEMON_PATH='${daemon}/bin/beankey-daemon' \
      -DBEANKEY_CLI_PATH='${daemon}/bin/beankey' \
      -DBEANKEY_CONFIG_PATH=/etc/beankey/config.toml
    runHook postConfigure
  '';
  buildPhase = ''
    runHook preBuild
    cmake --build build --parallel "$NIX_BUILD_CORES"
    runHook postBuild
  '';
  doCheck = true;
  checkPhase = ''
    runHook preCheck
    ctest --test-dir build --output-on-failure
    runHook postCheck
  '';
  installPhase = ''
    runHook preInstall
    cmake --install build
    runHook postInstall
  '';
  meta = {
    description = "beanKey Fcitx5 addon";
    license = lib.licenses.mit;
    mainProgram = "fcitx5-beankey";
    platforms = lib.platforms.linux;
  };
}
