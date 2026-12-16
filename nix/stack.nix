# Single-voter native ingestion. Only the query cache is disposable.
{
  pkgs,
  presets,
  dnvrState,
  clickhouse,
  chlive,
  openmig,
  postgresql,
  accessFile,
  postgresPort ? 54320,
  serverConfig,
  cacheDir,
  extraData ? [ ],
  chliveEnv ? { },
}:
let
  dir = n: ".dnvr/${n}";
  chClient =
    let
      config = pkgs.writeText "dirigent-clickhouse-client.xml" ''
        <config>
          <host>127.0.0.1</host>
          <user>default</user>
          <password></password>
          <secure>false</secure>
        </config>
      '';
    in
    port: "${clickhouse}/bin/clickhouse client --config-file ${config} --port ${port}";
in
{
  inherit chClient;
  processes = {
    clickhouse = {
      imports = [ presets.clickhouse ];
      package = clickhouse;
      database = "default";
      httpPort = null;
      tcpPort = null;
      dataDir = dir "clickhouse";
      timezone = "UTC";
      extraConfigXml = ''
        <access_control_path>${dir "clickhouse"}/access/</access_control_path>
      '';
    };
    migrate-clickhouse = {
      env = {
        CH_TCP_PORT = "dnvr://clickhouse/tcpPort";
        CH_HTTP_URL = "dnvr://clickhouse/httpUrl";
        CH_DATABASE = "dnvr://clickhouse/database";
      };
      command = ''
        cd "$DNVR_ROOT"
        flags=()
        if [ "''${DIRIGENT_INITIAL_OFFSET:-0}" != 0 ]; then flags+=(--allow-dirty); fi
        DIRIGENT_CLICKHOUSE_URL="''${CH_HTTP_URL/:\/\//://default:@}" \
          ${openmig}/bin/openmig -d clickhouse deploy --wait-for-db 1m "''${flags[@]}"
        ${chClient ''"$CH_TCP_PORT"''} --multiquery < ${accessFile}
        dnvr-state set ready 1
        exec tail -f /dev/null
      '';
    };
    postgres = {
      imports = [ presets.postgres ];
      package = postgresql;
      database = "dirigent";
      port = postgresPort;
      dataDir = dir "postgres";
      runAsUser = "nobody";
      settings = {
        wal_level = "logical";
        max_replication_slots = 10;
        max_wal_senders = 10;
      };
    };
    migrate-postgres = {
      env.DIRIGENT_POSTGRES_URL = "dnvr://postgres/url";
      command = ''
        cd "$DNVR_ROOT"
        ${openmig}/bin/openmig -d postgres deploy --wait-for-db 1m
        dnvr-state set ready 1
        exec tail -f /dev/null
      '';
    };
    chlive = {
      env = {
        CH_HTTP_URL = "dnvr://clickhouse/httpUrl";
        CH_TCP_PORT = "dnvr://clickhouse/tcpPort";
        CH_READY = "dnvr://migrate-clickhouse/ready";
        PG_URL = "dnvr://postgres/url";
        MIGRATED = "dnvr://migrate-postgres/ready";
      }
      // chliveEnv;
      command = ''
        cd "$DNVR_ROOT"
        port=$(dnvr-state pick-port)
        base=''${DIRIGENT_INITIAL_OFFSET:-0}
        if [ ! -s .dnvr/chlive-journal/dirigent/layout ]; then
          ${chClient ''"$CH_TCP_PORT"''} --param_base="$base" --query "SELECT throwIf(count() > 0 AND max(offset) >= {base:UInt64}, 'Unsafe initial offset: drain and set DIRIGENT_INITIAL_OFFSET above history') FROM dirigent.session_events" >/dev/null
        fi
        dnvr-state set url "ws://127.0.0.1:$port/live"
        dnvr-state set httpUrl "http://127.0.0.1:$port"
        exec ${chlive}/bin/chlive --config ${serverConfig} \
          --listen "127.0.0.1:$port" --clickhouse-url "$CH_HTTP_URL" \
          --set "ingestion.initial_offset=$base" \
          --set "security.providers.pg.url=''${PG_URL/:\/\/*@/://dirigent_chlive@}"
      '';
    };
  };
  scripts = {
    ch = {
      description = "clickhouse client connected to the local ClickHouse";
      runtimeInputs = [ dnvrState ];
      text = ''exec ${chClient ''"$(dnvr-state get clickhouse.tcpPort)"''} "$@"'';
    };
    psql = {
      description = "psql connected to the local Postgres (the dirigent database)";
      runtimeInputs = [ dnvrState ];
      text = ''exec ${postgresql}/bin/psql "$(dnvr-state get postgres.url)" "$@"'';
    };
    reset-data = {
      description = "Delete local journal, cache, database and workspace data (stop dnvr first)";
      text = ''
        rm -rf "''${DNVR_ROOT:?}/${dir "clickhouse"}" "''${DNVR_ROOT:?}/${cacheDir}" \
          "''${DNVR_ROOT:?}/${dir "chlive-journal"}" "''${DNVR_ROOT:?}/${dir "postgres"}" ${
            pkgs.lib.concatMapStringsSep " " (d: "\"\${DNVR_ROOT:?}/${d}\"") extraData
          }
        echo "removed local data; the next \`dnvr up\` starts empty"
      '';
    };
  };
}
