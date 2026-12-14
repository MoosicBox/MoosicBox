# NixOS module for the MoosicBox server.
#
#     services.moosicbox-server = {
#       enable = true;
#       openFirewall = true;
#     };
#
# The server keeps its database, config and caches under
# `$HOME/.local/moosicbox/server` and reads an optional config file from
# `$HOME/.config/moosicbox/server` (see packages/config). The service sets
# HOME to `dataDir`, so everything it writes lives under that directory.
{ self }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.moosicbox-server;
  defaultDataDir = "/var/lib/moosicbox";
in
{
  options.services.moosicbox-server = {
    enable = lib.mkEnableOption "the MoosicBox music server";

    package = lib.mkOption {
      type = lib.types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.moosicbox-server;
      defaultText = lib.literalExpression "moosicbox.packages.\${system}.moosicbox-server";
      description = "The MoosicBox server package to run.";
    };

    port = lib.mkOption {
      type = lib.types.port;
      default = 8000;
      description = "The port the server listens on (passed as the server's `PORT`).";
    };

    bindAddress = lib.mkOption {
      type = lib.types.str;
      default = "0.0.0.0";
      example = "127.0.0.1";
      description = "The address the server binds to (passed as the server's `BIND_ADDR`).";
    };

    dataDir = lib.mkOption {
      type = lib.types.path;
      default = defaultDataDir;
      description = ''
        The server's home directory. Its database, config and caches go under
        `.local/moosicbox` and `.config/moosicbox` in it. When left at the
        default it is managed by systemd (`StateDirectory`); otherwise it is
        created for `user` if it does not exist.
      '';
    };

    user = lib.mkOption {
      type = lib.types.str;
      default = "moosicbox";
      description = ''
        The user the server runs as. When left at the default, a system user
        is created for it. To read a music library, it needs read access to it.
      '';
    };

    group = lib.mkOption {
      type = lib.types.str;
      default = "moosicbox";
      description = "The group the server runs as. When left at the default, it is created.";
    };

    openFirewall = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Whether to open `port` in the firewall.";
    };

    environment = lib.mkOption {
      type = lib.types.attrsOf lib.types.str;
      default = { };
      example = {
        RUST_LOG = "moosicbox=debug";
      };
      description = "Extra environment variables for the server.";
    };

    extraArgs = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      description = "Extra command-line arguments for the server.";
    };
  };

  config = lib.mkIf cfg.enable {
    users.users = lib.mkIf (cfg.user == "moosicbox") {
      moosicbox = {
        isSystemUser = true;
        group = cfg.group;
        home = cfg.dataDir;
        description = "MoosicBox server";
      };
    };

    users.groups = lib.mkIf (cfg.group == "moosicbox") { moosicbox = { }; };

    networking.firewall.allowedTCPPorts = lib.mkIf cfg.openFirewall [ cfg.port ];

    systemd.tmpfiles.settings.moosicbox-server = lib.mkIf (cfg.dataDir != defaultDataDir) {
      ${cfg.dataDir}.d = {
        inherit (cfg) user group;
        mode = "0750";
      };
    };

    systemd.services.moosicbox-server = {
      description = "MoosicBox server";
      wantedBy = [ "multi-user.target" ];
      wants = [ "network-online.target" ];
      after = [ "network-online.target" ];

      environment = {
        HOME = cfg.dataDir;
        PORT = toString cfg.port;
        BIND_ADDR = cfg.bindAddress;
        # No desktop session to put a tray icon in.
        MOOSICBOX_TRAY = "off";
      }
      // cfg.environment;

      serviceConfig = {
        ExecStart = lib.escapeShellArgs ([ (lib.getExe cfg.package) ] ++ cfg.extraArgs);
        User = cfg.user;
        Group = cfg.group;
        WorkingDirectory = cfg.dataDir;
        StateDirectory = lib.mkIf (cfg.dataDir == defaultDataDir) "moosicbox";
        StateDirectoryMode = "0750";
        ReadWritePaths = lib.mkIf (cfg.dataDir != defaultDataDir) [ cfg.dataDir ];
        Restart = "on-failure";
        RestartSec = 5;

        # Hardening. The server needs the network, its data directory, read
        # access to music libraries elsewhere, and (for local playback) audio
        # devices.
        CapabilityBoundingSet = "";
        AmbientCapabilities = "";
        NoNewPrivileges = true;
        PrivateTmp = true;
        ProtectSystem = "strict";
        ProtectHome = "read-only";
        ProtectClock = true;
        ProtectControlGroups = true;
        ProtectHostname = true;
        ProtectKernelLogs = true;
        ProtectKernelModules = true;
        ProtectKernelTunables = true;
        ProtectProc = "invisible";
        RestrictAddressFamilies = [
          "AF_UNIX"
          "AF_INET"
          "AF_INET6"
          "AF_NETLINK"
        ];
        RestrictNamespaces = true;
        RestrictRealtime = false;
        RestrictSUIDSGID = true;
        LockPersonality = true;
        MemoryDenyWriteExecute = false;
        SystemCallArchitectures = "native";
        SystemCallFilter = [
          "@system-service"
          "~@privileged"
        ];
        SupplementaryGroups = [ "audio" ];
        UMask = "0027";
      };
    };
  };
}
