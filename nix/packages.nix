# One package per shipped executable. Each builds a single binary from the
# workspace (`cargo build -p <crate> --bin <bin>`), versioned from its crate's
# Cargo.toml.
{
  pkgs,
  rustPlatform,
  ytDlp,
  audioPackages,
  eguiPackages,
  gitRev ? "",
}:
let
  inherit (pkgs) lib;

  root = ../.;

  # Only what Cargo reads, so editing docs, specs or these Nix files doesn't
  # rebuild every package.
  src = lib.fileset.toSource {
    inherit root;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../.cargo
      ../packages
      # gpipe embeds the CI matrix scripts it runs.
      ../.github/clippier/run-matrix
    ];
  };

  workspaceVersion = (lib.importTOML ../Cargo.toml).workspace.package.version;

  # A crate's version, or the workspace's when it has `version.workspace = true`.
  crateVersion =
    dir:
    let
      version = (lib.importTOML (root + "/${dir}/Cargo.toml")).package.version;
    in
    if builtins.isString version then version else workspaceVersion;

  # Every crate in Cargo.lock, fetched once and shared by all the packages.
  # importCargoLock can't vendor this lock: bmux crates are in it twice, from
  # crates.io and from git, at the same versions. Update the hash whenever
  # Cargo.lock changes (build any package; the mismatch error prints it).
  cargoDeps = rustPlatform.fetchCargoVendor {
    inherit src;
    name = "moosicbox-cargo";
    hash = "sha256-Ijx5vZCFz3Gv9bhK7exNBg6R1WBeS4T6jc3GL5eLcUo=";
  };

  # The Swagger UI release utoipa-swagger-ui (Cargo.lock) embeds for the
  # OpenAPI docs.
  swaggerUi = pkgs.fetchurl {
    url = "https://github.com/swagger-api/swagger-ui/archive/refs/tags/v5.32.6.zip";
    sha256 = "151km8lb7vziw99zkwg3jrpqkwhqzjqpwm367y1rmdar2l4pxh5k";
  };

  # Build tools for crates that compile C/C++ dependencies from source.
  nativeTools = with pkgs; [
    cmake
    gnumake
    autoconf
    automake
    libtool
    perl
  ];

  mkBinary =
    {
      pname,
      dir,
      crate,
      bin ? pname,
      description,
      features ? [ ],
      defaultFeatures ? true,
      nativeBuildInputs ? [ ],
      buildInputs ? [ pkgs.openssl ],
      preBuild ? "",
      postInstall ? "",
    }:
    rustPlatform.buildRustPackage {
      inherit
        pname
        src
        cargoDeps
        buildInputs
        preBuild
        postInstall
        ;
      version = crateVersion dir;
      env = {
        # utoipa-swagger-ui's build script downloads this unless pointed at a
        # local copy (the build has no network).
        SWAGGER_UI_DOWNLOAD_URL = "file://${swaggerUi}";
        # The commit the build reports (there is no .git to ask).
        MOOSICBOX_GIT_HASH = gitRev;
      };
      cargoBuildFlags = [
        "-p"
        crate
        "--bin"
        bin
      ];
      buildFeatures = features;
      buildNoDefaultFeatures = !defaultFeatures;
      nativeBuildInputs = [ pkgs.pkg-config ] ++ nativeBuildInputs;
      doCheck = false;
      # cargo-auditable runs `cargo metadata` with the package's features at the
      # workspace root, where they don't exist.
      auditable = false;
      # cmake is here for -sys crates; it is not the build system.
      dontUseCmakeConfigure = true;
      meta = {
        inherit description;
        homepage = "https://github.com/MoosicBox/MoosicBox";
        license = lib.licenses.mpl20;
        mainProgram = bin;
      };
    };

  # Libraries the native app loads at run time rather than links.
  appRuntimeLibs = lib.optionals pkgs.stdenv.hostPlatform.isLinux (
    with pkgs;
    [
      vulkan-loader
      libGL
      libxkbcommon
      wayland
      libx11
      libxcursor
      libxrandr
      libxi
    ]
  );
in
{
  moosicbox-server = mkBinary {
    pname = "moosicbox-server";
    dir = "packages/server";
    crate = "moosicbox_server";
    description = "MoosicBox music server";
    nativeBuildInputs = nativeTools ++ [ pkgs.makeWrapper ];
    buildInputs =
      with pkgs;
      [
        openssl
        libiconv
        lua5_4
      ]
      ++ audioPackages;
    # The server finds yt-dlp on its PATH (the YouTube provider's default
    # `SYSTEM` provisioning).
    postInstall = ''
      wrapProgram "$out/bin/moosicbox-server" \
        --prefix PATH : ${lib.makeBinPath [ ytDlp ]}
    '';
  };

  moosicbox-tunnel-server = mkBinary {
    pname = "moosicbox-tunnel-server";
    dir = "packages/tunnel_server";
    crate = "moosicbox_tunnel_server";
    description = "MoosicBox tunnel server, relaying clients to servers behind NAT";
    nativeBuildInputs = nativeTools;
    # The server compiles in its access token (packages/tunnel_server/src/auth.rs),
    # so there is no token-free build. Supply one, knowing it ends up in the
    # world-readable Nix store:
    #   moosicbox-tunnel-server.overrideAttrs (old: {
    #     env = old.env // { TUNNEL_ACCESS_TOKEN = "..."; };
    #   })
    preBuild = ''
      if [ -z "''${TUNNEL_ACCESS_TOKEN:-}" ]; then
        echo "moosicbox-tunnel-server needs TUNNEL_ACCESS_TOKEN at build time; see nix/packages.nix" >&2
        exit 1
      fi
    '';
  };

  moosicbox-lb = mkBinary {
    pname = "moosicbox-lb";
    dir = "packages/load_balancer";
    crate = "moosicbox_load_balancer";
    description = "MoosicBox load balancer";
    nativeBuildInputs = nativeTools;
  };

  moosicbox-app-native = mkBinary {
    pname = "moosicbox-app-native";
    dir = "packages/app/native";
    crate = "moosicbox_app_native";
    description = "MoosicBox native desktop app";
    # The egui (wgpu) renderer, as in packages/app/native/README.md.
    defaultFeatures = false;
    features = [
      "dev"
      "egui-wgpu"
      "all-decoders"
      "all-sources"
      "cpal"
    ];
    nativeBuildInputs = nativeTools ++ [ pkgs.makeWrapper ];
    buildInputs = [ pkgs.openssl ] ++ audioPackages ++ eguiPackages;
    postInstall = lib.optionalString (appRuntimeLibs != [ ]) ''
      wrapProgram "$out/bin/moosicbox-app-native" \
        --prefix LD_LIBRARY_PATH : ${lib.makeLibraryPath appRuntimeLibs}
    '';
  };

  clippier = mkBinary {
    pname = "clippier";
    dir = "packages/clippier";
    crate = "clippier";
    description = "Rust workspace CI tooling: feature matrices, affected packages, linting";
    nativeBuildInputs = nativeTools;
  };

  gpipe = mkBinary {
    pname = "gpipe";
    dir = "packages/gpipe";
    crate = "gpipe";
    description = "Generic Pipelines: run CI/CD workflows locally";
    features = [ "runtime" ];
  };

  bloaty = mkBinary {
    pname = "bloaty";
    dir = "packages/bloaty";
    crate = "bloaty";
    description = "Measure what Cargo features cost in binary size";
  };

  switchy-migrate = mkBinary {
    pname = "switchy-migrate";
    dir = "packages/switchy/schema/cli";
    crate = "switchy_schema_cli";
    description = "Run SQL schema migrations against SQLite, PostgreSQL, MySQL, DuckDB and Turso";
    nativeBuildInputs = nativeTools;
  };

  openport = mkBinary {
    pname = "openport";
    dir = "packages/openport";
    crate = "openport";
    description = "Find a free unused port";
    features = [
      "cli"
      "rand"
    ];
    buildInputs = [ ];
  };

  moosicbox-log-watch = mkBinary {
    pname = "moosicbox-log-watch";
    dir = "packages/log_watch";
    crate = "moosicbox_log_watch";
    description = "Watch and filter logs, with an optional TUI";
    features = [
      "cli"
      "tui"
    ];
  };

  switchy-relay = mkBinary {
    pname = "switchy-relay";
    dir = "packages/switchy/relay";
    crate = "switchy_relay";
    description = "An iroh relay server for switchy_p2p and switchy_connect peers";
    features = [ "bin" ];
  };

  switchy-share-relay = mkBinary {
    pname = "switchy-share-relay";
    dir = "packages/switchy/share-relay";
    crate = "switchy_share_relay";
    description = "A public relay for links to apps on machines that dial it";
    features = [ "bin" ];
  };
}
