{
  description = "Development environment for beanKey";

  inputs = {
    self.submodules = true;
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    home-manager = {
      url = "github:nix-community/home-manager";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    crane.url = "github:ipetkov/crane";
  };

  outputs =
    {
      self,
      nixpkgs,
      home-manager,
      crane,
      ...
    }:
    let
      systems = [
        "aarch64-darwin"
        "aarch64-linux"
        "x86_64-linux"
      ];
      forAllSystems = nixpkgs.lib.genAttrs systems;
      pkgsFor = system: import nixpkgs { inherit system; };
    in
    {
      nixosModules.default = import ./nix/module.nix { inherit self; };
      homeModules.default = import ./nix/home-module.nix { inherit self; };

      packages = forAllSystems (
        system:
        let
          pkgs = pkgsFor system;
          assets = import ./nix/assets.nix { inherit pkgs; };
          craneLib = crane.mkLib pkgs;
          runtimePackages = import ./nix/packages.nix { inherit assets craneLib pkgs; };
          publishedPackages = assets // runtimePackages;
        in
        publishedPackages
        // {
          default = pkgs.linkFarm "beankey-${runtimePackages.daemon.version}" (
            pkgs.lib.mapAttrsToList (name: path: { inherit name path; }) publishedPackages
          );
        }
      );

      devShells = forAllSystems (system: {
        default = import ./nix/dev-shell.nix {
          pkgs = pkgsFor system;
          inherit (self.packages.${system}) model input-ngram;
        };
      });

      formatter = forAllSystems (system: (pkgsFor system).nixfmt);

      checks = forAllSystems (
        system:
        import ./nix/checks.nix {
          pkgs = pkgsFor system;
          inherit
            home-manager
            nixpkgs
            self
            system
            ;
        }
      );
    };
}
