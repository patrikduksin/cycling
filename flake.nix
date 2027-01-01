{
  description = "cycling: VANA, C606 firmware and host tools";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      rust-overlay,
    }:
    let
      forSystems =
        f:
        nixpkgs.lib.genAttrs [ "x86_64-linux" "aarch64-linux" ] (
          system:
          f (
            import nixpkgs {
              inherit system;
              overlays = [ rust-overlay.overlays.default ];
            }
          )
        );
    in
    {
      packages = forSystems (pkgs: {
        blood = pkgs.callPackage ./nix/blood.nix { };
        esp-rust = pkgs.callPackage ./nix/esp-rust.nix { };
        xtool = pkgs.callPackage ./nix/xtool.nix { };
      });

      devShells = forSystems (
        pkgs:
        import ./nix/shell.nix {
          inherit pkgs;
          inherit (pkgs) lib;
          inherit (self.packages.${pkgs.stdenv.hostPlatform.system}) esp-rust blood;
        }
      );

      checks = forSystems (pkgs: {
        shell = self.devShells.${pkgs.stdenv.hostPlatform.system}.default;
        python-shell = self.devShells.${pkgs.stdenv.hostPlatform.system}.python;
      });

      formatter = forSystems (pkgs: pkgs.nixfmt);
    };
}
