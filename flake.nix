{
  description = "Rampe: dev shell";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
  inputs.rust-overlay = {
    url = "github:oxalica/rust-overlay";
    inputs.nixpkgs.follows = "nixpkgs";
  };

  outputs = { nixpkgs, rust-overlay, ... }:
    let
      systems = [ "x86_64-linux" "aarch64-darwin" ];
      each = f: nixpkgs.lib.genAttrs systems (system:
        f (import nixpkgs { inherit system; overlays = [ rust-overlay.overlays.default ]; }));
      rust = pkgs: pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
    in
    {
      devShells = each (pkgs: {
        default = pkgs.mkShell {
          packages = [ (rust pkgs) ];
        };
      } // pkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
        # Builds the UI and renders it without a display, on software Vulkan.
        ui = pkgs.mkShell rec {
          packages = [ (rust pkgs) pkgs.pkg-config pkgs.xvfb pkgs.maim pkgs.xdotool pkgs.python3 ];
          buildInputs = with pkgs; [ fontconfig freetype libxkbcommon libxcb wayland ];
          LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath (buildInputs ++ [ pkgs.vulkan-loader ]);
          VK_DRIVER_FILES = "${pkgs.mesa}/share/vulkan/icd.d/lvp_icd.x86_64.json";
          FONTCONFIG_FILE = pkgs.makeFontsConf {
            fontDirectories = [ pkgs.inter pkgs.dejavu_fonts pkgs.jetbrains-mono ];
          };
        };
      });
    };
}
