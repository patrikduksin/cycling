# The development environments, at the versions flake.lock pins. `default`
# holds every tool cargo t, cargo ci, cargo dev and bun need, and no Python.
# `python` adds Python and uv for the hand-run generators (docs/dev-setup.md)
# and web/'s Python-backed tests, until the web rewrite.
{
  pkgs,
  lib,
  esp-rust,
}:
let
  rust = pkgs.rust-bin.stable."1.100.0".default.override {
    extensions = [
      "rust-src"
      "clippy"
      "rustfmt"
    ];
    # Script tiles: VANA's build compiles its WebAssembly guests.
    targets = [ "wasm32-unknown-unknown" ];
  };
  # The WebAssembly runtime script tiles run under (packages/wamr builds its C).
  wamr = pkgs.fetchFromGitHub {
    owner = "bytecodealliance";
    repo = "wasm-micro-runtime";
    rev = "WAMR-2.4.6";
    hash = "sha256-Lsa7P8QQVWB08UFIidPIsmaXZOtnDxE3C2MzW73Rwtg=";
  };
  python = pkgs.python314;
  uvEnv = {
    UV_PYTHON = "${python}/bin/python3";
    UV_PYTHON_DOWNLOADS = "never";
    # This Python, even where the machine prefers uv-managed ones (fleet-hub
    # sets only-managed): otherwise every uv run recreates the venv.
    UV_PYTHON_PREFERENCE = "only-system";
  };
  # Libraries the live simulator window (minifb) and manylinux wheels (numpy,
  # osmium) load at run time. NixOS has no global /usr/lib for them.
  runtimeLibs = with pkgs; [
    stdenv.cc.cc.lib
    zlib
    libxkbcommon
    wayland
    libx11
    libxcursor
    libxrandr
    libxi
  ];
  # `cycling`: the tasks of the `cycling remote` USB bridge (web/README.md),
  # which go away with the web rewrite; tools/devtools/src/cycling_devtools/cli.py
  # owns them. It brings its own uv and Python, so the shell has neither.
  cycling = pkgs.writeShellScriptBin "cycling" ''
    root=$(git rev-parse --show-toplevel) || exit
    export ${lib.concatStringsSep " " (lib.mapAttrsToList (name: value: "${name}=${value}") uvEnv)}
    unset PYTHONPATH VIRTUAL_ENV
    exec ${pkgs.uv}/bin/uv run --project "$root/tools/devtools" --locked python -m cycling_devtools.cli "$@"
  '';
  shell =
    extra:
    pkgs.mkShell {
      packages =
        with pkgs;
        [
          rust
          cargo-nextest
          bun
          cycling
          espflash
          sccache
          ffmpeg-headless
          pkg-config
          git
          gh
          jq
          rsync
          util-linux
          openssh
        ]
        ++ extra.packages;

      env = {
        # cargo dev build puts this toolchain first only for the firmware build, so host
        # cargo stays the rust-overlay toolchain above.
        CYCLING_ESP_TOOLCHAIN = "${esp-rust}";
        CYCLING_WAMR = "${wamr}";
        # The firmware build puts the Xtensa rustc first on PATH; guests compile
        # for wasm32 with this one.
        CYCLING_WASM_RUSTC = "${rust}/bin/rustc";
        RUSTC_WRAPPER = "sccache";
        LD_LIBRARY_PATH = lib.makeLibraryPath runtimeLibs;
      }
      // extra.env;

      # One sccache per machine, shared by every worktree. Override either value
      # in the environment.
      shellHook = ''
        export SCCACHE_DIR="''${SCCACHE_DIR:-''${XDG_CACHE_HOME:-$HOME/.cache}/sccache}"
        export SCCACHE_CACHE_SIZE="''${SCCACHE_CACHE_SIZE:-50G}"
        unset PYTHONPATH
        if git rev-parse --git-dir >/dev/null 2>&1; then
          git config core.hooksPath "$(dirname "$(git rev-parse --path-format=absolute --git-common-dir)")/tools/githooks"
        fi
      '';
    };
in
{
  default = shell {
    packages = [ ];
    env = { };
  };
  python = shell {
    packages = [
      python
      pkgs.uv
    ];
    env = uvEnv;
  };
}
