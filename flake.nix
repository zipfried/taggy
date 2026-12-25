{
  description = "Fast, local-first desktop file and media tagger built with Rust and GPUI";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    fenix = {
      url = "github:nix-community/fenix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = { self, nixpkgs, fenix, ... }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f system);
      cargoToml = builtins.fromTOML (builtins.readFile ./Cargo.toml);
    in
    {
      packages = forAllSystems (
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
          toolchain = fenix.packages.${system}.stable.toolchain;
          rustPlatform = pkgs.makeRustPlatform {
            cargo = toolchain;
            rustc = toolchain;
          };
          runtimeLibs = [
            pkgs.wayland
            pkgs.libxkbcommon
            pkgs.libxcb
            pkgs.vulkan-loader
            pkgs.alsa-lib
          ];
          taggy = rustPlatform.buildRustPackage {
            pname = "taggy";
            version = cargoToml.workspace.package.version;
            src = pkgs.lib.cleanSource ./.;
            cargoLock.lockFile = ./Cargo.lock;

            nativeBuildInputs = [
              pkgs.pkg-config
              pkgs.makeWrapper
            ];

            buildInputs = [
              pkgs.fontconfig
              pkgs.freetype
              pkgs.sqlite
            ] ++ runtimeLibs;

            # Use Nixpkgs' ld-wrapper instead of rustc's bundled rust-lld so
            # dynamically linked libraries get Nix store RUNPATH entries.
            RUSTFLAGS = "-C linker-features=-lld";

            cargoBuildFlags = [
              "-p"
              "taggy-app"
              "--bin"
              "taggy"
            ];

            cargoTestFlags = [ "--workspace" ];

            preCheck = ''
              export HOME="$(mktemp -d)"
              export XDG_CONFIG_HOME="$HOME/.config"
              export XDG_CACHE_HOME="$HOME/.cache"
            '';

            postInstall = ''
              install -Dm644 assets/dev.taggy.Taggy.desktop \
                "$out/share/applications/dev.taggy.Taggy.desktop"
              install -Dm644 assets/icon.png \
                "$out/share/icons/hicolor/512x512/apps/dev.taggy.Taggy.png"
              install -Dm644 assets/icon.svg \
                "$out/share/icons/hicolor/scalable/apps/dev.taggy.Taggy.svg"

              wrapProgram "$out/bin/taggy" \
                --prefix LD_LIBRARY_PATH : "${pkgs.lib.makeLibraryPath runtimeLibs}" \
                --suffix PATH : "${pkgs.lib.makeBinPath [ pkgs.ffmpeg ]}"
            '';

            meta = {
              description = cargoToml.workspace.package.description;
              homepage = cargoToml.workspace.package.repository;
              license = pkgs.lib.licenses.mit;
              mainProgram = "taggy";
              platforms = pkgs.lib.platforms.linux;
            };
          };
        in
        {
          inherit taggy;
          default = taggy;
        }
      );

      apps = forAllSystems (
        system: {
          default = {
            type = "app";
            program = nixpkgs.lib.getExe self.packages.${system}.default;
          };
        }
      );

      devShells = forAllSystems (
        system:
        let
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
          default = pkgs.mkShell {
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
        }
      );
    };
}
