# An outbound worker under a dedicated account. The identity stays in the user's home.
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
in
{
  imports = [ host.renamed ];
  options.services.dirigent-worker = host.options // {
    user = lib.mkOption {
      type = lib.types.str;
      example = "adam";
      description = "The user it runs as, and its players: whose `dirigent login` it signs in with.";
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = cfg.user != "root";
        message = "Choose an unprivileged account for dirigent-worker.";
      }
    ];
    environment.etc."dirigent/worker.toml".source = host.config cfg;
    systemd.services.dirigent-worker = {
      description = "dirigent worker: runs players for your sessions";
      wantedBy = [ "multi-user.target" ];
      wants = [ "network-online.target" ];
      after = [ "network-online.target" ];
      restartTriggers = [ (host.config cfg) ];
      environment = {
        PATH = lib.mkForce (
          host.path cfg [
            "/etc/profiles/per-user/${cfg.user}/bin"
            "/run/current-system/sw/bin"
          ]
        );
        DIRIGENT_WORKER_CONFIG = "/etc/dirigent/worker.toml";
      };
      serviceConfig = {
        # its HOME is the user's: their credentials, and ~/dirigent
        User = cfg.user;
        ExecStart = "${lib.getExe cfg.package} worker run";
        Restart = "always";
        RestartSec = 5;
        # players outlive the daemon: they hold their sessions' leases
        KillMode = "process";
      };
    };
  };
}
