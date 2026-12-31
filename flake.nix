{
  description = "Tsubasa Wire Rust development environment";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/a0374025a863d007d98e3297f6aa46cc3141c2f0";

  inputs.rust-overlay = {
    url = "github:oxalica/rust-overlay";
    inputs.nixpkgs.follows = "nixpkgs";
  };

  outputs = { nixpkgs, rust-overlay, ... }: {
    devShells = nixpkgs.lib.genAttrs [ "x86_64-linux" "aarch64-linux" ] (system:
      let
        pkgs = import nixpkgs { inherit system; overlays = [ rust-overlay.overlays.default ]; };
        rust = pkgs.rust-bin.stable.latest.default.override { extensions = [ "rust-src" ]; };
        muslTarget = pkgs.pkgsStatic.stdenv.hostPlatform.config;
        muslCC = pkgs.pkgsStatic.stdenv.cc;
        arch = { x86_64-linux = "amd64"; aarch64-linux = "arm64"; }.${system};
        archive = pkgs.fetchurl {
          url = "https://dl.google.com/go/go1.27.5.linux-${arch}.tar.gz";
          sha256 = {
            amd64 = "174b28eaedab04ef98bf14ee72d24122d14f66fcde618c76028b61d9f88fff91";
            arm64 = "6646f0fca41f88090aef3ebbfc2b93a80b33c329f16f8a140302809eea0ebbdb";
          }.${arch};
        };
        go = pkgs.runCommand "go-1.27.5" {} ''
          mkdir -p "$out"
          tar -xzf ${archive} --strip-components=1 -C "$out"
        '';
      in {
        default = pkgs.mkShell {
          packages = [ rust ];
          RUST_SRC_PATH = "${rust}/lib/rustlib/src/rust/library";
        };
        interop = pkgs.mkShell {
          packages = [ rust go pkgs.git (pkgs.python3.withPackages (p: [ p.jsonschema p.pyyaml ])) ];
          GOTOOLCHAIN = "local";
        };
        package = pkgs.mkShell {
          packages = [
            (pkgs.rust-bin.stable.latest.default.override { targets = [ muslTarget ]; })
            pkgs.git
            pkgs.python3
          ];
          TSUBASA_TARGET = muslTarget;
          "CC_${builtins.replaceStrings [ "-" ] [ "_" ] muslTarget}" =
            "${muslCC}/bin/${muslCC.targetPrefix}cc";
        };
      });
  };
}
