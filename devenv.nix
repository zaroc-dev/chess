{ pkgs, lib, ... }:
let
  # Linked by gpui's Linux backend, or opened by it at runtime.
  runtimeLibs = with pkgs; [
    wayland
    libxkbcommon
    vulkan-loader
    libGL
    fontconfig
    freetype
    libx11
    libxcb
  ];
in
{
  languages.rust = {
    enable = true;
    # Bake the library paths into the binary so target/release/chess also runs
    # outside this shell (an MCP client starts it directly).
    rustflags = "-C link-arg=-Wl,-rpath,${lib.makeLibraryPath runtimeLibs}";
  };

  packages = runtimeLibs ++ [ pkgs.pkg-config pkgs.stockfish ];

  scripts = {
    run.exec = ''cargo run --release -- "$@"'';
    check.exec = "cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test";
  };

  enterShell = ''
    echo "chess dev: run | check | run call <tool> '<json>'"
  '';
}
