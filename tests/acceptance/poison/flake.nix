{
  description = "rmp acceptance: a hostile devshell (M1-SPEC 13, mode poison). Everything here must be ignored by rmp.";

  # Same nixpkgs revision as the rmp flake, so this costs no extra download.
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/a349d4b3ce421fa2a68b233bf13609665ebf0884";

  outputs = { self, nixpkgs }:
    let
      systems = [ "aarch64-darwin" "x86_64-darwin" "aarch64-linux" "x86_64-linux" ];
      forAll = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      devShells = forAll (pkgs: {
        # A full stdenv mkShell: nixpkgs' cc-wrapper, its SDK, xcbuild's stub xcrun, and clang first on PATH.
        default = pkgs.mkShell {
          packages = [ pkgs.clang pkgs.xcbuild pkgs.jq ];
          shellHook = ''
            export DEVELOPER_DIR=${pkgs.xcbuild}
            export SDKROOT=${pkgs.xcbuild}/Platforms/iPhoneOS.platform/Developer/SDKs/iPhoneOS.sdk
            export CC=${pkgs.clang}/bin/clang
            export CXX=${pkgs.clang}/bin/clang++
            export LD=${pkgs.clang}/bin/ld
            export AR=/nonexistent/ar
            export LIBRARY_PATH=/nonexistent/lib
            export CPATH=/nonexistent/include
            export CFLAGS=-DRMP_POISON
            export MACOSX_DEPLOYMENT_TARGET=10.9
            export IPHONEOS_DEPLOYMENT_TARGET=9.0
            export RUSTFLAGS=-Cbogus-poison-flag
            export CARGO_BUILD_TARGET=x86_64-unknown-linux-gnu
            export CARGO_TARGET_DIR=/nonexistent/target
            export RUSTC_WRAPPER=/nonexistent/wrapper
          '';
        };
      });
    };
}
