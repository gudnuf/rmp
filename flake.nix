{
  description = "rmp: Rust multi-platform apps (Rust core, UniFFI, native SwiftUI shells)";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
    rust-overlay.url = "github:oxalica/rust-overlay";
    rust-overlay.inputs.nixpkgs.follows = "nixpkgs";
  };

  outputs = { self, nixpkgs, flake-utils, rust-overlay }:
    let
      rustVersionPinned = "1.100.1";

      pkgsFor = system: import nixpkgs {
        inherit system;
        overlays = [ rust-overlay.overlays.default ];
      };

      toolchainFor = pkgs: rustVersion:
        pkgs.rust-bin.stable.${rustVersion}.default.override {
          extensions = [ "rust-src" "clippy" "rustfmt" ];
          targets = pkgs.lib.optionals pkgs.stdenv.hostPlatform.isDarwin [
            "aarch64-apple-ios"
            "aarch64-apple-ios-sim"
          ];
        };

      mkRmp = pkgs:
        let
          toolchain = toolchainFor pkgs rustVersionPinned;
          rustPlatform = pkgs.makeRustPlatform { cargo = toolchain; rustc = toolchain; };
          manifest = (pkgs.lib.importTOML ./crates/rmp-cli/Cargo.toml).package;
        in
        rustPlatform.buildRustPackage {
          pname = "rmp";
          version = manifest.version;
          src = pkgs.lib.cleanSourceWith {
            src = ./.;
            filter = path: type:
              let rel = pkgs.lib.removePrefix (toString ./. + "/") (toString path);
              in !(pkgs.lib.hasPrefix "target" rel)
                && !(pkgs.lib.hasPrefix "tests/acceptance" rel)
                && !(pkgs.lib.hasPrefix ".rmp" rel);
          };
          cargoLock.lockFile = ./Cargo.lock;
          cargoBuildFlags = [ "-p" "rmp-cli" ];
          # Unit tests spawn /usr/bin/env and need a host Xcode; they run in `cargo test`, not the nix build.
          doCheck = false;
          meta = { description = "rmp CLI"; mainProgram = "rmp"; license = pkgs.lib.licenses.mit; };
        };

      # The Darwin host-C configuration rmp itself uses (M1-SPEC 9, 10.2), so a hand-typed `cargo test`
      # compiles C dependencies with the same settings as `rmp check` and nothing rebuilds.
      darwinHook = ''
        unset CC CXX LD AR SDKROOT DEVELOPER_DIR MACOSX_DEPLOYMENT_TARGET NIX_CFLAGS_COMPILE NIX_LDFLAGS
        export CC_aarch64_apple_darwin=/usr/bin/clang
        export CXX_aarch64_apple_darwin=/usr/bin/clang++
        export AR_aarch64_apple_darwin=/usr/bin/ar
        export CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER=/usr/bin/clang
      '';

      mkAppShell =
        { system
        , extraPackages ? (pkgs: [ ])
        , env ? { }
        , rustVersion ? rustVersionPinned
        }:
        let
          pkgs = pkgsFor system;
          isDarwin = pkgs.stdenv.hostPlatform.isDarwin;
          mk = if isDarwin then pkgs.mkShellNoCC else pkgs.mkShell;
        in
        mk ({
          packages = [
            (toolchainFor pkgs rustVersion)
            pkgs.rust-analyzer
            (mkRmp pkgs)
          ] ++ pkgs.lib.optionals isDarwin [ pkgs.xcodegen ]
          ++ (extraPackages pkgs);
          shellHook = pkgs.lib.optionalString isDarwin darwinHook;
        } // env);
    in
    {
      lib = { inherit mkAppShell; rustVersion = rustVersionPinned; };
      overlays.default = final: prev: { rmp = mkRmp (pkgsFor prev.stdenv.hostPlatform.system); };
    }
    // flake-utils.lib.eachDefaultSystem (system:
      let pkgs = pkgsFor system;
      in {
        packages.default = mkRmp pkgs;
        devShells.default = (if pkgs.stdenv.hostPlatform.isDarwin then pkgs.mkShellNoCC else pkgs.mkShell) {
          packages = [
            (toolchainFor pkgs rustVersionPinned)
            pkgs.rust-analyzer
            pkgs.cargo-nextest
            pkgs.jq
          ] ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isDarwin [ pkgs.xcodegen ];
          shellHook = pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isDarwin darwinHook;
        };
      });
}
