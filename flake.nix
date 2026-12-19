{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    fenix = {
      url = "github:nix-community/fenix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = { nixpkgs, fenix, ... }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};
      runtimeLibs = [
        pkgs.wayland
        pkgs.libxkbcommon
        pkgs.libxcb
        pkgs.vulkan-loader
        pkgs.alsa-lib
      ];
    in
    {
      devShells.${system}.default = pkgs.mkShell {
        nativeBuildInputs = [
          pkgs.pkg-config
        ];
        packages = [
          fenix.packages.${system}.stable.toolchain
          pkgs.ffmpeg
        ];
        buildInputs = [
          pkgs.fontconfig
          pkgs.freetype
        ] ++ runtimeLibs;
        LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath runtimeLibs;
      };
    };
}
