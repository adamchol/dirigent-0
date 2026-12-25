# What the host's modules share (`dirigent worker`: home-manager's for your user, NixOS's for a
# user of the machine): their options, the config they write (worker.toml, as the CLI
# reads it), and what the daemon runs.
{
  lib,
  pkgs,
  self,
}:
let
  inherit (lib) mkOption types;
  nullOr =
    t:
    mkOption {
      type = types.nullOr t;
      default = null;
    };
in
{
  renamed =
    lib.mkRenamedOptionModule
      [ "services" "dirigent-worker" "players" ]
      [ "services" "dirigent-worker" "controlGrpc" ];
  options = {
    enable = lib.mkEnableOption "dirigent worker: this machine runs players for your sessions placed on it";
    package = mkOption {
      type = types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.cli;
      defaultText = lib.literalExpression "dirigent's cli";
      description = "dirigent's CLI, which runs the host and its players.";
    };
    url = nullOr types.str // {
      description = "dirigent's address, the web's: its API at /api, chlive at /live, and control at /connect. By default, the signed-in API's.";
    };
    api = nullOr types.str // {
      description = "Control's API, where it isn't at `url`.";
    };
    chlive = nullOr types.str // {
      description = "chlive's WebSocket, where it isn't at `url`.";
    };
    controlGrpc = nullOr types.str // {
      description = "Optional direct gRPC origin for worker control and player leases, e.g. on a tailnet. Defaults to WebSocket at /connect.";
    };
    name = nullOr types.str // {
      description = "The host's name, how sessions are placed on it. By default, the machine's.";
    };
    roots = mkOption {
      type = types.listOf types.str;
      default = [ ];
      description = "Where sessions' directories go (`~` is your home). By default ~/dirigent.";
    };
    slots = nullOr types.ints.positive // {
      description = "How many players it runs at once (2 by default).";
    };
    labels = mkOption {
      type = types.listOf types.str;
      default = [ ];
      description = "Words for what it has (e.g. xcode), shown with it.";
    };
    native = lib.mkEnableOption "unsandboxed native sessions as this user (personal workers only)";
    allowAll = lib.mkEnableOption "native sessions in any existing directory outside managed storage";
    allow = mkOption {
      type = types.listOf types.str;
      default = [ ];
      description = "Allowed existing native workspace trees.";
    };
    noContainer = lib.mkEnableOption "native-only operation without a container engine";
    engine = nullOr (
      types.enum [
        "podman"
        "docker"
      ]
    );
    image = nullOr types.str;
    cpu = nullOr types.ints.positive;
    memory = nullOr types.ints.positive;
    disk = nullOr types.ints.positive;
    enrollmentFile = nullOr types.str // {
      description = "Path outside the Nix store to a private one-use enrollment file.";
    };
    kopiaTokenFile = nullOr types.str;
    environment = nullOr types.lines // {
      description = "What the players' system prompt says of this machine, besides its system and user.";
    };
    playerArgs = mkOption {
      type = types.listOf types.str;
      default = [ ];
      description = "More of the players' arguments (`dirigent __player --help`).";
    };
    path = mkOption {
      type = types.listOf types.package;
      default = with pkgs; [
        git
        bash
        coreutils
      ];
      defaultText = lib.literalExpression "with pkgs; [ git bash coreutils ]";
      description = "On the players' PATH, before the profiles': the tools their sessions use.";
    };
  };

  # worker.toml, of the options set
  config =
    cfg:
    (pkgs.formats.toml { }).generate "worker.toml" (
      lib.filterAttrs (_: v: v != null && v != [ ]) {
        inherit (cfg)
          url
          api
          chlive
          name
          roots
          slots
          labels
          environment
          ;
        inherit (cfg)
          native
          allow
          engine
          image
          cpu
          memory
          disk
          ;
        control_grpc = cfg.controlGrpc;
        allow_all = cfg.allowAll;
        no_container = cfg.noContainer;
        enrollment_file = cfg.enrollmentFile;
        kopia_token_file = cfg.kopiaTokenFile;
        player_args = cfg.playerArgs;
      }
    );

  # the players' PATH: the tools asked for, then `profiles` (bin directories)
  path = cfg: profiles: lib.concatStringsSep ":" ([ (lib.makeBinPath cfg.path) ] ++ profiles);
}
