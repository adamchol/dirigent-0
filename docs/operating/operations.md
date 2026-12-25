# Operations

Upgrading, watching, backing up and troubleshooting an install.

## Native cutover

**Not a rolling upgrade.** The chart deploys one experimental chlive voter. Its PVC is the
only copy of acknowledged but unflushed rows. Use durable storage, a fixed ClickHouse endpoint
and a maintenance window. Rehearse on an isolated backup first.

1. Block new sessions, imports and browser writes. Stop players (including hosts), wait for
   detach, stop old chlive and fence all producers. Keep the old sink running until drained.
   Verify every partition against broker end offsets, sink progress, failed/dead-letter records
   and the destination. Back up ClickHouse, Postgres, Secrets and object storage. Stop and fence
   Connect, recovery and all other writers. Do not rely on Helm's removal order.
2. Record `SELECT maxOrNull(offset) FROM dirigent.session_events` across **all** partitions.
   Choose a decimal string greater than every old offset and any outstanding historical cursor
   (also check broker watermarks: deleted or expired rows may not be in ClickHouse). Example:
   for last offset 84999 set `chlive.journal.initialOffset: "85000"`. Set it **before first boot**.
   Start with a new journal PVC and empty query caches. For dev use `DIRIGENT_INITIAL_OFFSET`
   and a clean local stack with restored history. Do not migrate old cursor caches.
3. Remove the `kafka` and `ingestion` sections from your values. Review the rendered chart;
   use fresh values, not `--reuse-values`. The native ClickHouse baseline uses a separate
   `dirigent_native_migrations.history` and preserves `session_events` in place. Existing tables
   must match the current schema including the deduplication window. Never reset migration history.
   Retain old broker data and Keeper state offline until the cutover is verified. If removing Keeper
   from the same ClickHouse server, first stop all migration jobs and old ingestion processes.
   While Keeper is still available, inventory `system.tables` for `engine = 'KeeperMap'`.
   Permanently detach the retired `dirigent.dirigent_sink_session_events_state` and
   `dirigent_migrations.lock` **only if they are KeeperMap tables and no longer in use**.
   Otherwise ClickHouse cannot load their metadata without Keeper. Keep Keeper enabled if any
   other table or service depends on it. Retire obsolete sink users and Secrets after verification.
   Without Keeper, openmig cannot take a migration lock: run only one deploy at a time.
4. Upgrade with traffic still fenced. Verify `/readyz`, replay a known session and check a canary
   write, its timestamp, and its flushed offset in ClickHouse. New partition assignments may differ;
   the first native offset must exceed the old maximum. Restart chlive with the same PVC, check
   the canary appears exactly once and only then reopen traffic. If native writes have begun,
   recover forward with that journal; reverting to Kafka risks lost or interleaved rows.

## Upgrading

```sh
helm upgrade dirigent oci://ghcr.io/adamchol/charts/dirigent --version <new> \
  -n dirigent -f my-values.yaml --timeout 20m --wait --wait-for-jobs
```

Read the [changelog](../../CHANGELOG.md) first: it says what each release changes for operators.

- **Migrations** run by themselves: control's `migrate` init container applies Postgres' and
  ClickHouse's before control starts, on every start (a no-op when there's nothing new).
- **control** is replaced (one replica, `Recreate`): for a few seconds no session can start, and
  players lose their connection. They keep their sessions for a short grace and reconnect; running
  turns go on.
- **Warm VMs** are replaced. **Running sessions' VMs** keep their old player until the session
  stops; the next start gets the new one.
- **The players' system** (`player.nixos`) is rebuilt only if the VM image changed.
- **chlive** reopens the existing journal. Never change its immutable layout or replace its PVC.

The chart's version and its images' always match: `images.tag` empty means the chart's
appVersion.

## Status and logs

| What | Where |
|---|---|
| control | `kubectl -n dirigent logs deploy/dirigent-control` (`RUST_LOG` through `control.env`). Its init containers: `-c secrets`, `-c migrate`. |
| chlive | `kubectl -n dirigent logs deploy/dirigent-chlive` |
| The web | `kubectl -n dirigent logs deploy/dirigent-web` |
| A player | Its VM's serial console, which has the guest's journal: `kubectl -n dirigent logs <virt-launcher pod> -c guest-console-log`. More detail: `player.env: {RUST_LOG: dirigent_player=debug}`. |
| Players' VMs | `kubectl -n dirigent get vmi` (`player-…`, `warm-…`, `build-…`) |
| The players' system | `kubectl -n dirigent describe configmap dirigent-player-nixos` (Events), or `GET /api/system` |
| Versions and health | The web's account menu → **About and debug info**, `dirigent version`, or `GET /api/about`: every part's version, and the install's pods with their images, readiness and restarts. |
| Native ingestion | `kubectl -n dirigent logs deploy/dirigent-chlive`; `/readyz` checks write readiness. Monitor disk space, flush lag and pending intents via private authenticated `POST /admin/ingestion/metrics`. |
| A session's log | In ClickHouse: `SELECT ts, kind, author, data FROM dirigent.session_events WHERE session_id = '<id>' ORDER BY offset` |

control deletes VMs that powered off or failed, and VMs whose player never took its lease within
`control.startup`, every 30 seconds.

## Data and retention

| What | Where | Kept |
|---|---|---|
| Sessions' events | Journal PVC, then ClickHouse `dirigent.session_events` | Journal: one day after flush by default. ClickHouse: until the session is deleted; streamed deltas (`model_delta`) one day. |
| Sessions, access, users' keys, secrets, settings | Postgres (`dirigent-postgres`) | Until deleted. Keys and secrets are encrypted with the link key. |
| Workspace checkpoints | kopia repository in S3 (`checkpoints.s3.bucket`) | Until the session is deleted. |
| The players' Nix cache | S3 (`nix.cache.bucket`) | Built systems; not pruned. |
| The shared Nix store | Volume `dirigent-nix-store` | `nix.shared.keep` generations. |

### Deleting a session

Deleting an (archived) session removes, in the background: its VMs, its directory on a host, its
checkpoints, then (after a grace period and a journal flush barrier) its events in ClickHouse,
then its row in Postgres (with its secrets). Batches stay in the journal until reclaimed, and in chlive's snapshot
tables until they're replaced.

### Secrets to keep

control makes these Secrets at its first start and never replaces a value. They have no owner, so
they survive `helm uninstall`. **Back them up**: losing some makes data unreadable.

| Secret | Holds | Lost, you lose |
|---|---|---|
| `dirigent-link-key` | The key that encrypts users' API keys, ChatGPT links and secrets | All of them (users must add them again) |
| `dirigent-kopia-password` | The kopia repository's password | Every checkpoint |
| `dirigent-signing-key` | control's token signing key | Nothing lasting: sign-ins and tokens are reissued |
| `dirigent-nix-signing` | The Nix cache's signing key | The cache's trust (systems are rebuilt) |
| `dirigent-control-postgres`, `dirigent-chlive-postgres` | Postgres roles' passwords | Recreated with new passwords |
| `dirigent-clickhouse`, `dirigent-chlive-admin` | ClickHouse passwords and private journal admin token | Recreated on the next start |
| `dirigent-garage` | Garage's key (with `checkpoints.garage.enabled`) | Access to Garage's data |
| `dirigent-kopia` | The players' kopia token (made by a hook Job) | Remade by the next upgrade |

### Backups

The chart doesn't back up its Postgres (configure CloudNativePG's backups on the `dirigent-postgres`
Cluster if you need them), and ClickHouse and the journal PVC need coordinated backups. What's worth keeping, in order:

1. The Secrets above.
2. Postgres: sessions, who may use them, users' keys and secrets.
3. ClickHouse's `dirigent.session_events` and the matching journal volume. Fence writers, drain flushes and stop chlive before taking a consistent copy of both.
4. The S3 buckets: checkpoints (workspaces can mostly be rebuilt from the log; ignored files and
   files over 50 MB can't).

## Troubleshooting

**A session stays "Starting a machine…".** Its VM is booting, or pulling the image (first start on
a node). `kubectl get vmi` and the launcher pod's events show which. A player that doesn't take its
lease within `control.startup` (600 s) is given up and another is started.

**A session's turn fails at once.** The chat shows why: usually no Anthropic key ("no Anthropic API
key: …"), a refused key (`API error 401`), a broken ChatGPT link, or a plan's usage limit.

**Events stop arriving or flushing.** Check chlive logs, journal free space and ClickHouse grants.
Keep chlive's HTTP listener private; only proxy `/live` to users. The admin token also permits
reconciliation: never expose it to clients. A stalled or ambiguous flush can require manual
[recovery](https://github.com/dialohq/chlive/blob/bdf7be845eb2bf38376786bc96c0d26ac5cb86d4/docs/native.md#ambiguous-destination-writes).
Verify the entire pending range and fence writers before intervention. Never delete WAL files.

**Players are refused: "control leases sessions only to the players it started".** A player without
a valid lease token tried to take a session: an older release's player (0.1.9 changed leases), or a
VM booted into a players' system built with an older player. Upgrading replaces them as sessions
restart.

**A session's command hangs, and the VM won't stop.** With the shared Nix store, the VM's
virtiofsd (its pod's `virtiofs-dirigent-nix` container) may have run out of memory:
`kubectl -n dirigent get pod <virt-launcher pod>` shows `OOMKilled`, and the VM's console
`task … blocked for more than … seconds`. Whatever reads the store in that VM then hangs for good,
and can't be killed. A stop still ends the turn (the command is left behind), but the VM's own
shutdown hangs too, until `player.stopGrace` is up. Delete its launcher pod with
`--grace-period=0 --force`, and give virtiofsd more (`nix.shared.virtiofs.resources`): new VMs
get it.

**The players' system is broken.** See [Machines and
systems](machines-and-systems.md#the-clusters-own-system): the Events say why, and the stock system
runs until the configuration changes.

**A worker doesn't appear.** See [Workers](../guides/hosts.md#configuration): the worker must reach
the web's `/connect` WebSocket (or an explicit `control_grpc` address), have a valid machine
credential and advertise an enabled runtime. Check the enrolling account or shared scope.

**A worker is online but a session cannot start.** Run `dirigent worker status --verbose` and check
`<root>/<session-id>/player.log`. Lease acquisition uses `/connect` (or direct gRPC); opening the
session log uses a separate `/live` WebSocket from the player, even when the browser works. Check
that path from the worker or container, including TLS trust and proxy upgrade rules. The player
bounds event attachment and initial history at 30 seconds; Stop can interrupt it. After fixing the
route, retry the same session rather than resending the message.

## Uninstalling

```sh
helm uninstall dirigent -n dirigent
```

This leaves the Secrets control made, `dirigent-kopia`, the shared store's volume, Garage's volume,
the journal PVC, and everything in your ClickHouse and S3. Reuse the retained PVC on reinstall.
