-- New baseline: the legacy history includes a KeeperMap and cannot be replayed
-- on a Keeper-free server. Adopt the existing MergeTree in place on cutover.
CREATE ROLE IF NOT EXISTS `dirigent_chlive_read`;
CREATE ROLE IF NOT EXISTS `dirigent_chlive_snapshot`;
CREATE DATABASE IF NOT EXISTS `chlive_snapshots` ENGINE = Atomic;
CREATE DATABASE IF NOT EXISTS `dirigent` ENGINE = Atomic;
CREATE TABLE IF NOT EXISTS `dirigent`.`session_events`
(
    `session_id` UUID,
    `offset` UInt64,
    `partition` UInt32,
    `ts` DateTime64(3),
    `id` UUID,
    `author` LowCardinality(String),
    `kind` LowCardinality(String),
    `data` String
)
ENGINE = MergeTree
ORDER BY (session_id, offset)
TTL toDateTime(ts) + toIntervalDay(1) WHERE kind = 'model_delta'
SETTINGS `index_granularity` = 8192, `non_replicated_deduplication_window` = 1000;
GRANT SELECT ON `chlive_snapshots`.* TO `dirigent_chlive_read`;
GRANT SELECT ON `dirigent`.* TO `dirigent_chlive_read`;
GRANT ALTER, CREATE TABLE, DROP TABLE, INSERT, SELECT ON `chlive_snapshots`.* TO `dirigent_chlive_snapshot`;
GRANT ALTER, CREATE TABLE, DROP TABLE, INSERT, SELECT, SYSTEM SYNC REPLICA ON `dirigent`.* TO `dirigent_chlive_snapshot`;
