{
  description = "baton -- hand working context between claude, codex, and agy";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.05";
  };

  outputs =
    { self, nixpkgs }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" ];
      forAll = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      packages = forAll (pkgs: rec {
        baton = pkgs.callPackage ./package.nix { };
        default = baton;
      });

      # `nix develop` for the inner loop: cargo is deliberately not in
      # home/packages.nix, so this shell is the only Rust toolchain needed.
      devShells = forAll (pkgs: {
        default = pkgs.mkShell {
          packages = with pkgs; [
            cargo
            rustc
            clippy
            rustfmt
            rust-analyzer
          ];
        };
      });

      checks = forAll (pkgs: {
        baton = self.packages.${pkgs.stdenv.hostPlatform.system}.baton;
      });

      formatter = forAll (pkgs: pkgs.nixfmt-rfc-style);
    };
}
