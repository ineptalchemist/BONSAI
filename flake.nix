{
  description = "bonsai — a local-first, append-only knowledge store (content-addressed blob store + hash-chained event log)";

  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs/nixos-26.05";
    # crane is a pure library: its flake takes no inputs, and you pass your own
    # nixpkgs to `crane.mkLib`, so it brings no second nixpkgs into the lock.
    crane.url = "github:ipetkov/crane";
    flake-utils.url = "github:numtide/flake-utils";
  };

  outputs =
    { self, nixpkgs, crane, flake-utils, ... }:
    flake-utils.lib.eachSystem [
      "x86_64-linux"
      "aarch64-linux"
    ] (system:
      let
        pkgs = nixpkgs.legacyPackages.${system};
        craneLib = crane.mkLib pkgs;

        # The Rust workspace (Cargo.toml + Cargo.lock + crates/ + conformance/)
        # lives under rust/. The filter keeps everything except VCS/editor
        # cruft and target/, which matters twice over: bonsai-viewer embeds
        # assets/*.{html,js,css} via include_str! (crane's cleanCargoSource
        # would strip those and fail the build), and a local `cargo build`
        # must not leak target/ into the store. The conformance tests find the
        # corpus at rust/conformance/ via CARGO_MANIFEST_DIR/../../conformance.
        src = pkgs.lib.cleanSourceWith {
          src = ./rust;
          filter = path: type:
            pkgs.lib.cleanSourceFilter path type
            && !(type == "directory" && builtins.baseNameOf path == "target");
        };

        # Deps (vendored from Cargo.lock) + their build, cached and shared by
        # every package and check. rusqlite's "bundled" feature compiles SQLite
        # from source; stdenv supplies the C toolchain.
        cargoArtifacts = craneLib.buildDepsOnly {
          inherit src;
          pname = "bonsai";
          version = "0.0.0";
        };

        # One derivation per binary. `-p <pname>` builds just that crate; the
        # library crates still build transitively through the path deps.
        mkBin =
          pname:
          craneLib.buildPackage {
            inherit src cargoArtifacts pname;
            version = "0.0.0"; # matches [workspace.package] in rust/Cargo.toml
            cargoExtraArgs = "--locked -p ${pname}";
            doCheck = false; # tests run once, over the whole workspace, in checks
          };
      in
      {
        packages = {
          default = mkBin "bonsai";
          bonsai = mkBin "bonsai";
          bonsai-mcp = mkBin "bonsai-mcp";
          bonsai-watch = mkBin "bonsai-watch";
          bonsai-viewer = mkBin "bonsai-viewer";
        };

        # The real gate: the whole workspace, incl. the conformance vectors.
        checks = {
          bonsai-test = craneLib.cargoTest {
            inherit src cargoArtifacts;
            pname = "bonsai";
            version = "0.0.0";
          };
          bonsai-clippy = craneLib.cargoClippy {
            inherit src cargoArtifacts;
            pname = "bonsai";
            version = "0.0.0";
            # Matches the repo's own `cargo clippy --all-targets`: report, don't
            # fail. The codebase does not yet satisfy `-D warnings`.
            cargoClippyExtraArgs = "--all-targets";
          };
        };

        devShells.default = pkgs.mkShell {
          packages = with pkgs; [
            cargo
            rustc
            clippy
            rustfmt
            rust-analyzer
          ];
          # rust-analyzer needs the stdlib source for completions.
          RUST_SRC_PATH = "${pkgs.rustPlatform.rustLibSrc}";
        };
      });
}
