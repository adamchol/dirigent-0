# chlive materializes committed journal rows here. Users are the deployer's.

database "dirigent" {}

# Where chlive makes its snapshots (clones of the tables): `clickhouse.snapshot_database`.
database "chlive_snapshots" {}

# Journal metadata: offset, partition and ts. The insert key keeps each session ordered.
# Keep a deduplication window for bounded retries of interrupted flushes.
table "dirigent.session_events" {
  engine = MergeTree
  column "session_id" { type = UUID }
  column "offset" { type = UInt64 }
  column "partition" { type = UInt32 }
  column "ts" { type = DateTime64(3) }
  column "id" { type = UUID }
  column "author" { type = LowCardinality(String) }
  column "kind" { type = LowCardinality(String) }
  column "data" { type = String }
  order_by = [column.session_id, column.offset]
  ttl      = "toDateTime(ts) + toIntervalDay(1) WHERE kind = 'model_delta'"
  settings = { non_replicated_deduplication_window = 1000 }
}

# chlive's reads (`clickhouse.user`): history, from the tables and their snapshots. It also needs
# SELECT on system.tables, which the deployer grants (openmig doesn't plan grants on `system`).
role "dirigent_chlive_read" {}

grant {
  privileges = [SELECT]
  on         = [database.dirigent, database.chlive_snapshots]
  to         = [role.dirigent_chlive_read]
}

# chlive's snapshots (`clickhouse.snapshot_user`): clones made with CREATE TABLE … AS and
# ATTACH PARTITION ALL FROM, and dropped when they're replaced.
role "dirigent_chlive_snapshot" {}

grant {
  privileges = [SELECT, INSERT, "CREATE TABLE", "DROP TABLE", ALTER]
  on         = [database.dirigent, database.chlive_snapshots]
  to         = [role.dirigent_chlive_snapshot]
}

grant {
  privileges = ["SYSTEM SYNC REPLICA"]
  on         = [database.dirigent]
  to         = [role.dirigent_chlive_snapshot]
}
