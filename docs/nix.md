---
summary: The rmp flake (CLI package, app devshell builder, Rust pin) and how an app's flake uses it.
read_when: You edit an app's flake.nix, add a native tool to the devshell, or update the Rust toolchain.
---

# Nix

Nix is required. Agents do not run `direnv` or `nix develop`; rmp loads the devshell itself (see
[cli.md](cli.md#contract-every-command)).

## The rmp flake

- `packages.default` — the `rmp` CLI.
- `lib.mkAppShell { system; extraPackages ? (pkgs: []); env ? {}; }` — the app devshell: the pinned Rust
  toolchain (1.100.1) with the three Apple targets, rust-analyzer, `rmp` itself, XcodeGen. On Darwin it is a
  `mkShellNoCC` whose shellHook unsets the compiler and SDK variables Nix would export.
- `lib.rustVersion`, `overlays.default`, `devShells.default` (for working on rmp).

## An app's flake

```nix
{
  inputs = { rmp.url = "github:gudnuf/rmp/v0.1.0"; nixpkgs.follows = "rmp/nixpkgs"; flake-utils.follows = "rmp/flake-utils"; };
  outputs = { self, nixpkgs, flake-utils, rmp }:
    flake-utils.lib.eachDefaultSystem (system: {
      devShells.default = rmp.lib.mkAppShell {
        inherit system;
        # extraPackages = pkgs: [ pkgs.cmake ];   # then add "cmake" to rmp.toml [env] path_tools
      };
    });
}
```

The flake lock decides the CLI version: if the devshell's `rmp` has a different major.minor than the one an
agent called, rmp re-executes the devshell's. `rmp new --rmp-source <checkout>` points both the flake input
(`git+file://`, tracked files only) and the cargo dependency (`path`) at a checkout.

Native tools a crate needs at build time go in `extraPackages` **and** `rmp.toml [env] path_tools` (only
those directories reach the child `PATH`); variables go in `env` **and** `[env] pass`.
