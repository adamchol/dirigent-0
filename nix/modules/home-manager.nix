# `dirigent worker` as your service: a launchd agent on macOS (in your login session, where Xcode's
# keychain and the Simulator are; a locked screen doesn't stop it, logging out does), a systemd user
# unit on Linux (for it from boot: `loginctl enable-linger`). A login or a one-use
# enrollment file bootstraps the worker's own identity.
{ self }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.dirigent-worker;
  host = import ./host.nix { inherit lib pkgs self; };
  configFile = "${config.xdg.configHome}/dirigent/worker.toml";
  env = {
    PATH = host.path cfg [
      "${config.home.profileDirectory}/bin"
      "/etc/profiles/per-user/${config.home.username}/bin"
      "/run/current-system/sw/bin"
      "/nix/var/nix/profiles/default/bin"
      "/usr/local/bin"
      "/usr/bin"
      "/bin"
    ];
    DIRIGENT_WORKER_CONFIG = configFile;
    DIRIGENT_CREDENTIALS = "${config.xdg.configHome}/dirigent/credentials.json";
  };
  exe = lib.getExe cfg.package;
in
{
  imports = [ host.renamed ];
  options.services.dirigent-worker = host.options;

  config = lib.mkIf cfg.enable (
    lib.mkMerge [
      {
        home.packages = [ cfg.package ];
        xdg.configFile."dirigent/worker.toml".source = host.config cfg;
      }
      (lib.mkIf pkgs.stdenv.hostPlatform.isLinux {
        systemd.user.services.dirigent-worker = {
          Unit = {
            Description = "dirigent worker: runs players for your sessions";
            X-Restart-Triggers = [ (host.config cfg) ];
          };
          Service = {
            ExecStart = "${exe} worker run";
            Environment = lib.mapAttrsToList (k: v: "${k}=${v}") env;
            Restart = "always";
            RestartSec = 5;
            # players outlive the daemon: they hold their sessions' leases
            KillMode = "process";
          };
          Install.WantedBy = [ "default.target" ];
        };
      })
      (lib.mkIf pkgs.stdenv.hostPlatform.isDarwin {
        launchd.agents.dirigent-worker = {
          enable = true;
          config = {
            ProgramArguments = [
              exe
              "worker"
              "run"
            ];
            EnvironmentVariables = env;
            RunAtLoad = true;
            KeepAlive = true;
            # players outlive the daemon: they hold their sessions' leases
            AbandonProcessGroup = true;
            StandardOutPath = "${config.home.homeDirectory}/Library/Logs/dirigent-worker.log";
            StandardErrorPath = "${config.home.homeDirectory}/Library/Logs/dirigent-worker.log";
          };
        };
      })
    ]
  );
}
