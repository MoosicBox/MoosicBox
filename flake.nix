{
  description = "MoosicBox - A music app for cows";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    # yt-dlp has to keep up with YouTube: an old one extracts stream URLs that
    # googlevideo cuts off with 403 after about a minute (spec/youtube Phase 0).
    # Pinned separately so it can move without moving everything else.
    nixpkgs-ytdlp.url = "github:NixOS/nixpkgs/c555305170f8bdcc9d420912c04cdf3d6d61d08c";
    flake-utils.url = "github:numtide/flake-utils";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      nixpkgs-ytdlp,
      flake-utils,
      rust-overlay,
    }:
    flake-utils.lib.eachDefaultSystem (
      system:
      let
        overlays = [ (import rust-overlay) ];
        pkgs = import nixpkgs {
          inherit system overlays;
          config = {
            android_sdk.accept_license = true;
            allowUnfree = true;
          };
        };

        # Rust toolchain from rust-overlay
        rustToolchain = pkgs.rust-bin.stable.latest.default.override {
          extensions = [
            "rust-src"
            "rust-analyzer"
            "clippy"
            "rustfmt"
            "llvm-tools-preview"
          ];
        };

        # The same toolchain with the Rust std for every ABI the Android app ships
        # (see abiFilters in packages/app/tauri/src-tauri/gen/android/app/build.gradle.kts).
        rustToolchainAndroid = rustToolchain.override {
          targets = [
            "aarch64-linux-android"
            "armv7-linux-androideabi"
            "i686-linux-android"
            "x86_64-linux-android"
          ];
        };

        # The same toolchain with the Rust std for iOS devices and simulators.
        rustToolchainIos = rustToolchain.override {
          targets = [
            "aarch64-apple-ios"
            "aarch64-apple-ios-sim"
            "x86_64-apple-ios"
          ];
        };

        rustToolchainNightly = pkgs.rust-bin.nightly.latest.default.override {
          extensions = [ "llvm-tools-preview" ];
        };

        # yt-dlp for the YouTube provider (wrapped by nixpkgs with Deno, the
        # JavaScript runtime it needs for YouTube's challenges).
        ytDlp = nixpkgs-ytdlp.legacyPackages.${system}.yt-dlp;

        # ===== BASE PACKAGE SETS =====

        # Minimal build tools (base for all shells)
        baseBuildTools = with pkgs; [
          pkg-config
          gnumake
          gcc
          cargo-deny
          duckdb
          libiconv
          autoconf
          automake
          libtool
          cmake
          ninja
          openssl
          lua5_4 # Required for mlua crate with lua54 feature
        ];

        # Audio packages (common to many apps)
        audioPackages =
          with pkgs;
          [
            libopus # Opus codec library
            opus-tools # Opus codec tools (opusenc, opusdec, opusinfo)
            portaudio # Cross-platform audio (wraps CoreAudio on macOS, ALSA on Linux)
          ]
          ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [
            alsa-lib
            alsa-lib.dev
            alsa-utils
            pulseaudio
            pipewire
            jack2
          ];

        # Android SDK packages (for mobile development). These match
        # packages/app/tauri/src-tauri/gen/android/app/build.gradle.kts (compileSdk,
        # ndkVersion and the Android Gradle plugin's default build tools) and the
        # Android job in .github/workflows/tauri-prepare-release.yml.
        androidSdkArgs = {
          # The locked nixpkgs predates the NDK r30 (2026 LTS) release, so read the
          # SDK package list from a newer nixpkgs. Drop this once the nixpkgs input
          # is updated past it.
          repoJson = builtins.fetchurl {
            url = "https://raw.githubusercontent.com/NixOS/nixpkgs/c555305170f8bdcc9d420912c04cdf3d6d61d08c/pkgs/development/mobile/androidenv/repo.json";
            sha256 = "07i9cvp8ijs084s7ixrkhg3fbvkjiypgml2dv3029s4py3ba8id4";
          };
          cmdLineToolsVersion = "13.0";
          toolsVersion = "26.1.1";
          platformToolsVersion = "37.0.3";
          buildToolsVersions = [ "35.0.0" ];
          platformVersions = [ "36" ];
          ndkVersions = [ "30.0.16248370" ];
          includeEmulator = false;
          includeSystemImages = false;
          systemImageTypes = [ "default" ];
          abiVersions = [
            "arm64-v8a"
            "armeabi-v7a"
            "x86"
            "x86_64"
          ];
          includeSources = false;
          includeNDK = true;
          useGoogleAPIs = false;
          useGoogleTVAddOns = false;
          includeExtras = [ ];
          extraLicenses = [ ];
        };
        androidPackages = pkgs.androidenv.composeAndroidPackages androidSdkArgs;

        # The emulator's system image matches the host, so it runs natively: arm64-v8a
        # on Apple Silicon (Hypervisor.framework) and ARM Linux, x86_64 elsewhere
        # (/dev/kvm on Linux).
        androidEmulatorAbi = if pkgs.stdenv.hostPlatform.isAarch64 then "arm64-v8a" else "x86_64";

        # The same SDK plus the emulator and an Android 16 system image, for running
        # debug APKs headless. Kept out of the main Android shell because the image
        # is a large download.
        androidEmulatorPackages = pkgs.androidenv.composeAndroidPackages (
          androidSdkArgs
          // {
            includeEmulator = true;
            includeSystemImages = true;
            systemImageTypes = [ "default" ];
            abiVersions = [ androidEmulatorAbi ];
          }
        );

        # ===== GUI BACKEND-SPECIFIC PACKAGES =====

        # GTK/WebKit packages (for GTK-based apps and Tauri)
        gtkPackages =
          with pkgs;
          [
            # Cross-platform GTK packages
            gtk3
            gtk3.dev
            glib
            cairo
            pango
            gdk-pixbuf
            at-spi2-atk
          ]
          ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [
            # Linux-specific GTK packages
            gtk3-x11
            gtk3-x11.dev
            gtkd
            webkitgtk_4_1
            libsoup_3
            gst_all_1.gstreamer
            gst_all_1.gst-plugins-base
            gst_all_1.gst-plugins-good
            gst_all_1.gst-plugins-bad
            gsettings-desktop-schemas
          ];

        # FLTK-specific packages
        fltkPackages =
          with pkgs;
          [
            fltk
            fontconfig
            freetype
            cairo
            pango
          ]
          ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [
            # X11 and OpenGL packages (Linux-specific)
            libx11
            libxcursor
            libxfixes
            libxinerama
            libxft
            libxext
            libxrender
            libGL
            libGLU
            mesa
          ];

        # Egui/wgpu packages (for egui-based apps)
        eguiPackages =
          with pkgs;
          [
            # Cross-platform graphics packages
            vulkan-loader
            vulkan-headers
            vulkan-validation-layers
          ]
          ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [
            # Linux-specific display and graphics packages
            libx11
            libxcursor
            libxrandr
            libxi
            libGL
            mesa
            wayland
            wayland-protocols
            libxkbcommon
          ];

        # Wayland/X11 base packages (Linux-only display servers)
        displayServerPackages = pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux (
          with pkgs;
          [
            libx11
            libxcb
            libxcb-util
            libxcb-image
            libxcb-keysyms
            libxcb-wm
            libxinerama
            wayland
            wayland-protocols
            libxkbcommon
          ]
        );

        # ===== PACKAGES =====

        # One package per shipped executable (nix/packages.nix), built with the
        # same stable toolchain as the dev shells.
        rustToolchainMinimal = pkgs.rust-bin.stable.latest.minimal;
        shippedPackages = import ./nix/packages.nix {
          inherit
            pkgs
            ytDlp
            audioPackages
            eguiPackages
            ;
          gitRev = self.rev or self.dirtyRev or "";
          rustPlatform = pkgs.makeRustPlatform {
            cargo = rustToolchainMinimal;
            rustc = rustToolchainMinimal;
          };
        };

        # ===== SHELL BUILDERS =====

        # Basic shell for non-GUI components
        mkBasicShell =
          {
            name,
            packages ? [ ],
          }:
          pkgs.mkShell {
            buildInputs = [
              rustToolchain
              pkgs.fish
            ]
            ++ baseBuildTools
            ++ packages;
            shellHook = ''
              echo "🎵 MoosicBox ${name} Environment"
              echo "Rust: $(rustc --version)"

              export TUNNEL_ACCESS_TOKEN=123
              export STATIC_TOKEN=123

              # Only exec fish if we're in an interactive shell (not running a command)
              if [ -z "$IN_NIX_SHELL_FISH" ] && [ -z "$BASH_EXECUTION_STRING" ]; then
                case "$-" in
                  *i*) export IN_NIX_SHELL_FISH=1; exec fish ;;
                esac
              fi
            '';
          };

        # GTK-based GUI shell
        mkGtkShell =
          {
            name,
            extraPackages ? [ ],
          }:
          pkgs.mkShell {
            buildInputs = [
              rustToolchain
              pkgs.fish
            ]
            ++ baseBuildTools
            ++ audioPackages
            ++ displayServerPackages
            ++ gtkPackages
            ++ extraPackages
            ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isDarwin [ pkgs.clang ];

            shellHook = ''
              echo "🎵 MoosicBox ${name} Environment (GTK Backend)"
              echo "Rust: $(rustc --version)"

              export TUNNEL_ACCESS_TOKEN=123
              export STATIC_TOKEN=123

              ${pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isLinux ''
                export LD_LIBRARY_PATH="$LD_LIBRARY_PATH:${
                  pkgs.lib.makeLibraryPath (gtkPackages ++ displayServerPackages)
                }"
                export GDK_BACKEND=x11,wayland
              ''}

              ${pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isDarwin ''
                export CC="${pkgs.clang}/bin/clang"
                export CXX="${pkgs.clang}/bin/clang++"
              ''}

              # Only exec fish if we're in an interactive shell (not running a command)
              if [ -z "$IN_NIX_SHELL_FISH" ] && [ -z "$BASH_EXECUTION_STRING" ]; then
                case "$-" in
                  *i*) export IN_NIX_SHELL_FISH=1; exec fish ;;
                esac
              fi
            '';
          };

        # FLTK-based GUI shell
        mkFltkShell =
          {
            name,
            extraPackages ? [ ],
          }:
          pkgs.mkShell {
            buildInputs = [
              rustToolchain
              pkgs.fish
            ]
            ++ baseBuildTools
            ++ audioPackages
            ++ fltkPackages
            ++ extraPackages
            ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isDarwin [ pkgs.clang ];

            shellHook = ''
              echo "🎵 MoosicBox ${name} Environment (FLTK Backend)"
              echo "Rust: $(rustc --version)"

              export TUNNEL_ACCESS_TOKEN=123
              export STATIC_TOKEN=123

              ${pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isLinux ''
                export LD_LIBRARY_PATH="$LD_LIBRARY_PATH:${pkgs.lib.makeLibraryPath fltkPackages}"
              ''}

              ${pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isDarwin ''
                export CC="${pkgs.clang}/bin/clang"
                export CXX="${pkgs.clang}/bin/clang++"
              ''}

              # Only exec fish if we're in an interactive shell (not running a command)
              if [ -z "$IN_NIX_SHELL_FISH" ] && [ -z "$BASH_EXECUTION_STRING" ]; then
                case "$-" in
                  *i*) export IN_NIX_SHELL_FISH=1; exec fish ;;
                esac
              fi
            '';
          };

        # Git LFS filter for the egui reference screenshots. It is set only in the
        # shells that carry git-lfs, so plain git outside them leaves the LFS
        # pointer files alone instead of failing on a missing git-lfs.
        gitLfsEnv = {
          GIT_CONFIG_COUNT = "4";
          GIT_CONFIG_KEY_0 = "filter.lfs.clean";
          GIT_CONFIG_VALUE_0 = "${pkgs.git-lfs}/bin/git-lfs clean -- %f";
          GIT_CONFIG_KEY_1 = "filter.lfs.smudge";
          GIT_CONFIG_VALUE_1 = "${pkgs.git-lfs}/bin/git-lfs smudge -- %f";
          GIT_CONFIG_KEY_2 = "filter.lfs.process";
          GIT_CONFIG_VALUE_2 = "${pkgs.git-lfs}/bin/git-lfs filter-process";
          GIT_CONFIG_KEY_3 = "filter.lfs.required";
          GIT_CONFIG_VALUE_3 = "true";
        };

        # Input-method stack for the egui IME scenarios (scripts/native-ime.py):
        # a private D-Bus session, ibus with its XIM bridge and the m17n engines.
        # The launcher reads the component and schema paths from these variables.
        eguiVisualIme = {
          packages = with pkgs; [
            dbus
            ibus
          ];
          env = {
            HYPERCHAD_EGUI_IBUS_COMPONENT_PATH = "${pkgs.ibus-engines.m17n}/share/ibus/component:${pkgs.ibus}/share/ibus/component";
            HYPERCHAD_EGUI_IBUS_SCHEMAS = "${pkgs.ibus}/share/gsettings-schemas/${pkgs.ibus.name}/glib-2.0/schemas";
          };
        };

        # Egui-based GUI shell
        mkEguiShell =
          {
            name,
            extraPackages ? [ ],
          }:
          pkgs.mkShell {
            env = gitLfsEnv;
            buildInputs = [
              rustToolchain
              pkgs.fish
              pkgs.git-lfs # egui reference screenshots
            ]
            ++ baseBuildTools
            ++ audioPackages
            ++ eguiPackages
            ++ extraPackages
            ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isDarwin [
              pkgs.clang
              # Modern Nixpkgs supplies frameworks through the complete Apple SDK.
              pkgs.apple-sdk
            ];

            shellHook = ''
              echo "🎵 MoosicBox ${name} Environment (Egui/WGPU Backend)"
              echo "Rust: $(rustc --version)"

              export TUNNEL_ACCESS_TOKEN=123
              export STATIC_TOKEN=123

              ${pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isLinux ''
                export LD_LIBRARY_PATH="$LD_LIBRARY_PATH:${pkgs.lib.makeLibraryPath eguiPackages}"
                export VK_ICD_FILENAMES="${pkgs.vulkan-loader}/share/vulkan/icd.d/lvp_icd.x86_64.json"
              ''}

              ${pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isDarwin ''
                export CC="${pkgs.clang}/bin/clang"
                export CXX="${pkgs.clang}/bin/clang++"
              ''}

              # Only exec fish if we're in an interactive shell (not running a command)
              if [ -z "$IN_NIX_SHELL_FISH" ] && [ -z "$BASH_EXECUTION_STRING" ]; then
                case "$-" in
                  *i*) export IN_NIX_SHELL_FISH=1; exec fish ;;
                esac
              fi
            '';
          };

        # Tauri-based app shell using the host platform's system webview
        mkTauriShell =
          {
            name,
            extraPackages ? [ ],
          }:
          pkgs.mkShell {
            buildInputs = [
              rustToolchain
              pkgs.fish
              pkgs.nodejs
              pkgs.pnpm
            ]
            ++ baseBuildTools
            ++ audioPackages
            ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux (gtkPackages ++ displayServerPackages)
            ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isDarwin [ pkgs.clang ]
            ++ extraPackages;

            shellHook = ''
              echo "🎵 MoosicBox Tauri ${name} Environment"
              echo "Rust: $(rustc --version)"
              echo "Node: $(node --version)"

              export TUNNEL_ACCESS_TOKEN=123
              export STATIC_TOKEN=123

              ${pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isLinux ''
                export LD_LIBRARY_PATH="$LD_LIBRARY_PATH:${
                  pkgs.lib.makeLibraryPath (gtkPackages ++ displayServerPackages)
                }"
                export GDK_BACKEND=x11,wayland
              ''}

              ${pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isDarwin ''
                export CC="${pkgs.clang}/bin/clang"
                export CXX="${pkgs.clang}/bin/clang++"
              ''}

              # Only exec fish if we're in an interactive shell (not running a command)
              if [ -z "$IN_NIX_SHELL_FISH" ] && [ -z "$BASH_EXECUTION_STRING" ]; then
                case "$-" in
                  *i*) export IN_NIX_SHELL_FISH=1; exec fish ;;
                esac
              fi
            '';
          };

        # Android shell: builds the Tauri app's APK/AAB with
        # `pnpm tauri android build` from packages/app/tauri.
        mkAndroidShell =
          {
            name,
            sdk,
          }:
          pkgs.mkShell {
            buildInputs = [
              rustToolchainAndroid
              sdk.androidsdk
              pkgs.jdk17
              pkgs.gradle
              pkgs.fish
              pkgs.nodejs
              pkgs.pnpm
            ]
            ++ baseBuildTools;

            shellHook = ''
              # packages/app/tauri/scripts/android.sh re-enters this shell for each
              # command and sets MOOSICBOX_SHELL_QUIET to keep its output to what it reports.
              if [ -z "''${MOOSICBOX_SHELL_QUIET:-}" ]; then
                echo "📱 MoosicBox ${name} Environment"
                echo "Rust: $(rustc --version)"
                echo "Java: $(java --version | head -1)"
              fi

              export TUNNEL_ACCESS_TOKEN=123
              export STATIC_TOKEN=123

              export ANDROID_HOME="${sdk.androidsdk}/libexec/android-sdk"
              export ANDROID_SDK_ROOT="$ANDROID_HOME"
              # Marks this flake's SDK, apart from any global ANDROID_HOME.
              export MOOSICBOX_ANDROID_SDK="$ANDROID_HOME"
              export ANDROID_NDK_ROOT="$ANDROID_HOME/ndk-bundle"
              # The ABI of the emulator's system image (the host's own architecture).
              export MOOSICBOX_EMULATOR_ABI="${androidEmulatorAbi}"
              export NDK_HOME="$ANDROID_NDK_ROOT"
              # The aapt2 the Android Gradle plugin downloads from Maven is a generic
              # Linux binary that NixOS can't run, so point it at the SDK's own
              # there. Elsewhere Maven's runs, and the SDK's older one can't
              # serve the plugin's resource daemon (dependencies' resources).
              ${pkgs.lib.optionalString pkgs.stdenv.isLinux ''
                export GRADLE_OPTS="-Dorg.gradle.project.android.aapt2FromMavenOverride=$ANDROID_HOME/build-tools/35.0.0/aapt2 ''${GRADLE_OPTS:-}"
              ''}
              export PATH="$ANDROID_HOME/emulator:$ANDROID_HOME/cmdline-tools/${androidSdkArgs.cmdLineToolsVersion}/bin:$ANDROID_HOME/platform-tools:$ANDROID_HOME/tools:$ANDROID_HOME/tools/bin:$PATH"
              # The prebuilt @tauri-apps/cli addon links against liblzma.
              export LD_LIBRARY_PATH="${
                pkgs.lib.makeLibraryPath [ pkgs.xz ]
              }''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"

              if [ -z "''${MOOSICBOX_SHELL_QUIET:-}" ]; then
                echo "Android SDK: $ANDROID_HOME"
                echo "Build the app: cd packages/app/tauri && pnpm install && pnpm tauri android build --debug --features android,bundled"
                echo "Run it on an emulator: packages/app/tauri/scripts/android.sh (see packages/app/tauri/README.md)"
              fi

              # Only exec fish if we're in an interactive shell (not running a command)
              if [ -z "$IN_NIX_SHELL_FISH" ] && [ -z "$BASH_EXECUTION_STRING" ]; then
                case "$-" in
                  *i*) export IN_NIX_SHELL_FISH=1; exec fish ;;
                esac
              fi
            '';
          };

        # HyperChad web development shell (with Playwright for testing)
        mkHyperchadShell =
          {
            name,
            extraPackages ? [ ],
          }:
          pkgs.mkShell {
            buildInputs = [
              rustToolchain
              pkgs.fish
              pkgs.nodejs
              pkgs.pnpm
              pkgs.playwright
            ]
            ++ baseBuildTools
            ++ extraPackages;

            shellHook = ''
              export TUNNEL_ACCESS_TOKEN=123
              export STATIC_TOKEN=123

              export PLAYWRIGHT_BROWSERS_PATH=${pkgs.playwright.browsers}
              export PLAYWRIGHT_SKIP_VALIDATE_HOST_REQUIREMENTS=true

              echo "🎵 MoosicBox HyperChad ${name} Environment"
              echo "Rust: $(rustc --version)"
              echo "Node: $(node --version)"
              echo "Playwright browsers: $PLAYWRIGHT_BROWSERS_PATH"

              # Only exec fish if we're in an interactive shell (not running a command)
              if [ -z "$IN_NIX_SHELL_FISH" ] && [ -z "$BASH_EXECUTION_STRING" ]; then
                case "$-" in
                  *i*) export IN_NIX_SHELL_FISH=1; exec fish ;;
                esac
              fi
            '';
          };

      in
      {
        devShells = {
          # ===== MAIN SHELLS =====
          default = pkgs.mkShell {
            # Kitchen sink environment with everything
            env = gitLfsEnv;
            buildInputs = [
              rustToolchain
              pkgs.fish
            ]
            ++ baseBuildTools
            ++ audioPackages
            ++ displayServerPackages
            ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux (gtkPackages ++ fltkPackages ++ eguiPackages)
            ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isDarwin [
              pkgs.clang
              pkgs.portaudio
            ];

            packages = with pkgs; [
              cargo-watch
              cargo-edit
              cargo-audit
              git-lfs # egui reference screenshots
              postgresql
              vips
              yq-go # For YAML parsing in reproduce scripts
              ytDlp # YouTube stream extraction
            ];

            shellHook = ''
              echo "🎵 MoosicBox Full Development Environment"
              echo "Platform: ${system}"
              echo "Rust: $(rustc --version)"
              echo ""
              echo "Available environments:"
              echo "  Server: .#server, .#tunnel-server"
              echo "  Coverage: .#coverage (nightly with llvm-tools-preview)"
              echo "  Tauri: .#tauri-hyperchad-vanilla-js"
              echo "  Tauri Bundled: .#tauri-hyperchad-vanilla-js-bundled"
              echo "  GUI: .#fltk-*, .#egui-*, .#gtk-*"
              echo "  Android: .#android (builds the app), .#android-emulator"
              echo "  Full: .#tauri-full (all Tauri variants)"

              export TUNNEL_ACCESS_TOKEN=123
              export STATIC_TOKEN=123

              ${pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isLinux ''
                export LD_LIBRARY_PATH="$LD_LIBRARY_PATH:${
                  pkgs.lib.makeLibraryPath (gtkPackages ++ fltkPackages ++ eguiPackages ++ displayServerPackages)
                }"
                export GDK_BACKEND=x11,wayland
              ''}

              ${pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isDarwin ''
                export CC="${pkgs.clang}/bin/clang"
                export CXX="${pkgs.clang}/bin/clang++"
              ''}

              # Only exec fish if we're in an interactive shell (not running a command)
              if [ -z "$IN_NIX_SHELL_FISH" ] && [ -z "$BASH_EXECUTION_STRING" ]; then
                case "$-" in
                  *i*) export IN_NIX_SHELL_FISH=1; exec fish ;;
                esac
              fi
            '';
          };

          ci = mkBasicShell {
            name = "CI";
            packages = [ ];
          };

          coverage = pkgs.mkShell {
            name = "Coverage Testing";
            buildInputs = [
              rustToolchainNightly # Nightly for llvm-tools-preview
              pkgs.fish
            ]
            ++ baseBuildTools
            ++ audioPackages
            ++ displayServerPackages
            ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux (gtkPackages ++ fltkPackages ++ eguiPackages)
            ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isDarwin [
              pkgs.clang
              pkgs.portaudio
            ];

            packages = with pkgs; [
              cargo-watch
              cargo-edit
              cargo-audit
              postgresql
              vips
            ];

            shellHook = ''
              echo "🎵 MoosicBox Coverage Environment (Nightly)"
              echo "Rust: $(rustc --version)"
              echo ""
              echo "This shell uses nightly Rust with llvm-tools-preview for coverage."
              echo "All dependencies from the default shell are included."
              echo ""
              echo "Run coverage with: cargo llvm-cov"
              echo "Generate HTML report: cargo llvm-cov --html"

              export TUNNEL_ACCESS_TOKEN=123
              export STATIC_TOKEN=123

              ${pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isLinux ''
                export LD_LIBRARY_PATH="$LD_LIBRARY_PATH:${
                  pkgs.lib.makeLibraryPath (gtkPackages ++ fltkPackages ++ eguiPackages ++ displayServerPackages)
                }"
                export GDK_BACKEND=x11,wayland
              ''}

              ${pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isDarwin ''
                export CC="${pkgs.clang}/bin/clang"
                export CXX="${pkgs.clang}/bin/clang++"
              ''}

              # Only exec fish if we're in an interactive shell (not running a command)
              if [ -z "$IN_NIX_SHELL_FISH" ] && [ -z "$BASH_EXECUTION_STRING" ]; then
                case "$-" in
                  *i*) export IN_NIX_SHELL_FISH=1; exec fish ;;
                esac
              fi
            '';
          };

          # ===== SERVER COMPONENTS =====

          server = mkBasicShell {
            name = "Server";
            packages = with pkgs; [
              postgresql
              sqlite
              llvmPackages.libclang
              glibc.dev
              ytDlp # YouTube stream extraction
            ];
          };

          tunnel-server = mkBasicShell {
            name = "Tunnel Server";
            packages = [ ];
          };

          # ===== GTK-BASED APPLICATIONS =====

          gtk-marketing-site = mkGtkShell {
            name = "Marketing Site";
            extraPackages = with pkgs; [ vips ];
          };

          # ===== TAURI-BASED APPLICATIONS =====

          # Base Tauri variants (external server)
          tauri-hyperchad-vanilla-js = mkTauriShell {
            name = "HyperChad Vanilla JS";
            extraPackages = [ ];
          };

          # Bundled variants (with embedded server)
          tauri-hyperchad-vanilla-js-bundled = mkTauriShell {
            name = "HyperChad Vanilla JS Bundled";
            extraPackages = with pkgs; [
              postgresql
              sqlite
              vips
            ];
          };

          # Full Tauri development (everything)
          tauri-full = mkTauriShell {
            name = "Full Development";
            extraPackages =
              fltkPackages
              ++ eguiPackages
              ++ (with pkgs; [
                postgresql
                sqlite
                vips
                # Additional dev tools
                cargo-watch
                cargo-edit
                cargo-audit
              ]);
          };

          # ===== FLTK-BASED APPLICATIONS =====

          fltk-renderer = mkFltkShell {
            name = "FLTK Renderer";
            extraPackages = with pkgs; [ udev.dev ];
          };

          fltk-hyperchad = mkFltkShell {
            name = "Hyperchad FLTK";
            extraPackages = [ ];
          };

          # ===== EGUI-BASED APPLICATIONS =====

          egui-native = mkEguiShell {
            name = "Native App";
            extraPackages =
              with pkgs;
              [
                vulkan-loader
              ]
              ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [ amdvlk ];
          };

          # Private X11/software-GL capture; deliberately separate from GPU/dev shells.
          # It carries the Rust toolchain and build libraries so run-visual-suite can
          # build what it captures, libX11/libXtst for XTEST input (their paths are
          # exported below), headless sway plus pywayland for Wayland input through
          # the virtual pointer/keyboard protocols, and git-lfs for the stored
          # reference screenshots.
          egui-visual-test = pkgs.mkShell {
            env = gitLfsEnv // eguiVisualIme.env;
            packages = with pkgs; [
              (python3.withPackages (python: [
                python.pillow
                python.pywayland
              ]))
              xorg-server
              xauth
              xdpyinfo
              mesa-demos
              fontconfig
              dejavu_fonts
              git-lfs
              # Headless wlroots compositor for the Wayland scenarios.
              # Unwrapped: the wrapper would start a D-Bus session and fork sway.
              sway-unwrapped
            ]
            ++ eguiVisualIme.packages;
            buildInputs = [
              rustToolchain
              pkgs.libx11
              pkgs.libxtst
            ]
            ++ baseBuildTools
            ++ audioPackages
            ++ eguiPackages;
            LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath (
              eguiPackages
              ++ [
                pkgs.mesa
                pkgs.libGL
                pkgs.libxtst
              ]
            );
            LIBGL_DRIVERS_PATH = "${pkgs.mesa}/lib/dri";
            VK_ICD_FILENAMES = "${pkgs.mesa}/share/vulkan/icd.d/lvp_icd.${pkgs.stdenv.hostPlatform.parsed.cpu.name}.json";
            # libglvnd would otherwise pick the host's EGL vendor (and its Mesa) for
            # wgpu's GL backend, so captures would depend on the host driver.
            __EGL_VENDOR_LIBRARY_FILENAMES = "${pkgs.mesa}/share/glvnd/egl_vendor.d/50_mesa.json";
            # Defaults for native-screenshot.py --x11-library/--xtst-library.
            HYPERCHAD_EGUI_X11_LIBRARY = "${pkgs.libx11}/lib/libX11.so.6";
            HYPERCHAD_EGUI_XTST_LIBRARY = "${pkgs.libxtst}/lib/libXtst.so.6";
            # native-wayland.py's input client: the protocol XML its pywayland
            # bindings are generated from, and libxkbcommon for its keymap.
            # (wlroots' own copies: wlr-protocols lacks the virtual keyboard).
            HYPERCHAD_EGUI_WLR_PROTOCOLS = "${pkgs.wlroots.src}/protocol";
            HYPERCHAD_EGUI_XKBCOMMON_LIBRARY = "${pkgs.libxkbcommon}/lib/libxkbcommon.so.0";
            # Recorded in the reference screenshot environment manifest.
            HYPERCHAD_EGUI_VISUAL_MESA = "mesa-${pkgs.mesa.version}";
            HYPERCHAD_EGUI_VISUAL_FONTS = "dejavu-fonts-${pkgs.dejavu_fonts.version}";
            FONTCONFIG_FILE = pkgs.writeText "egui-visual-test-fonts.conf" ''
              <?xml version="1.0"?>
              <!DOCTYPE fontconfig SYSTEM "urn:fontconfig:fonts.dtd">
              <fontconfig>
                <dir>${pkgs.dejavu_fonts}/share/fonts</dir>
                <cachedir prefix="xdg">fontconfig</cachedir>
                <config><rescan><int>0</int></rescan></config>
              </fontconfig>
            '';
            shellHook = ''
              echo "Run packages/hyperchad/renderer/egui/scripts/run-visual-suite --help"
              echo "No desktop display is selected; each capture creates a private Xvfb."
            '';
          };

          egui-player = mkEguiShell {
            name = "Egui Player";
            extraPackages = [ ];
          };

          # ===== HYPERCHAD DEVELOPMENT =====

          hyperchad-web = mkHyperchadShell {
            name = "Web";
            extraPackages = [ ];
          };

          # ===== ANDROID DEVELOPMENT =====

          android = mkAndroidShell {
            name = "Android";
            sdk = androidPackages;
          };

          # `emulator` and `avdmanager` with an Android 16 image for the host's
          # architecture, on top of everything in the Android shell.
          android-emulator = mkAndroidShell {
            name = "Android Emulator";
            sdk = androidEmulatorPackages;
          };
        }
        // pkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isDarwin {
          # ===== IOS DEVELOPMENT =====

          # Rust for iOS devices and simulators. Xcode (from the App Store or
          # xcode-select) compiles, signs and runs the apps; this shell adds no C
          # toolchain of its own, so `cc` and `xcrun` are Xcode's.
          ios = pkgs.mkShellNoCC {
            buildInputs = [ rustToolchainIos ];
            shellHook = ''
              # Xcode, not a Nix SDK an outer shell exported, nor the Command
              # Line Tools (which have no iOS SDK).
              unset DEVELOPER_DIR SDKROOT MACOSX_DEPLOYMENT_TARGET \
                CC CXX LD AR NIX_CFLAGS_COMPILE NIX_LDFLAGS NIX_CC NIX_BINTOOLS
              DEVELOPER_DIR="$(/usr/bin/xcode-select -p 2>/dev/null)"
              case "$DEVELOPER_DIR" in
                *Xcode*.app*) ;;
                *) DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer ;;
              esac
              export DEVELOPER_DIR
              export PATH="/usr/bin:$PATH"
              if [ -z "''${MOOSICBOX_SHELL_QUIET:-}" ]; then
                echo "📱 MoosicBox iOS Environment"
                echo "Rust: $(rustc --version)"
                echo "Xcode: $(xcodebuild -version | head -1)"
              fi
            '';
          };

        };

        packages = shippedPackages // {
          default = shippedPackages.moosicbox-server;
          # The yt-dlp the server package and devShells use, on its own: the
          # nightly YouTube live tests put it on the PATH
          # (.github/workflows/youtube-live.yml).
          yt-dlp = ytDlp;
        };
      }
    )
    // {
      # The shipped executables, built with this flake's nixpkgs.
      overlays.default =
        _final: prev:
        builtins.removeAttrs self.packages.${prev.stdenv.hostPlatform.system} [
          "default"
          "yt-dlp"
        ];

      nixosModules.moosicbox-server = import ./nix/modules/moosicbox-server.nix { inherit self; };
      nixosModules.default = self.nixosModules.moosicbox-server;
    };
}
