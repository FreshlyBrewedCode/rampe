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
    in
    {
      devShells = each (pkgs: {
        default = pkgs.mkShell ({
          packages = [ (pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml) ]
            # What scripts/shot needs besides.
            ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux
            (with pkgs; [ pkg-config git python3 libfaketime xvfb maim xdotool ]);
        } // pkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux rec {
          # The window links these. Pictures are drawn without a display, on software Vulkan.
          buildInputs = with pkgs; [ fontconfig freetype libxkbcommon libxcb wayland ];
          LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath (buildInputs ++ [ pkgs.vulkan-loader ]);
          VK_DRIVER_FILES = "${pkgs.mesa}/share/vulkan/icd.d/lvp_icd.x86_64.json";
          FONTCONFIG_FILE = pkgs.makeFontsConf {
            fontDirectories = [ pkgs.inter pkgs.dejavu_fonts pkgs.jetbrains-mono ];
          };
        });
      });
    };
}
