# Changelog

dirigent's releases: the chart and the images, both at the chart's version (`chart/dirigent/Chart.yaml`).

## 0.2.1 (2026-12-25)

### Workers
- External workers and players now use binary WebSockets through the web's `/connect` by default. Keep `hosts.expose` off. Events still use `/live` independently. Direct gRPC is optional via `controlGrpc` in Nix or `control_grpc` in TOML; `players` still works as an alias. Upgrade web and control before switching workers and their runtime image. No re-enrollment required from 0.2.0.
- Startup no longer waits indefinitely for the first event write or history. Stop interrupts startup even when the journal cannot be reached. The web and CLI report the failing stage over the control connection. Retry uses the input already in the log.
- Worker status now shows connection, runtime, capacity and startup issues; `--verbose` adds service paths and logs. Worker listing supports JSON. Terminal reports and connection diagnostics are clearer.
- Add `dnvr worker-faults` and run real-process fault scenarios in the release stack job.

## 0.2.0 (2026-12-22)

### Workers and execution environments
- Connect a machine with `dirigent worker up`. Pair through Settings or provision a one-use enrollment file. Workers have their own revocable credentials, can drain and resume, and support foreground, temporary and one-session operation.
- Run a Nix container on an automatically selected or pinned worker using Podman or Docker. The runtime image supports Linux/amd64 and Linux/arm64. The cluster's KubeVirt runner remains available.
- Personal workers can explicitly enable native execution. Use managed workspaces or authorized existing directories. Existing directories stay pinned, with no automatic cloning, mirroring, checkpoints, restoration or deletion. Native commands have the OS user's access and no machine limits.
- Choose an environment in New session or change it in the composer while idle. Players can use a direct chlive route, with the web proxy as a startup fallback. Control retries lost worker leases after sleep or disconnection.

### Breaking changes and upgrade
- Upgrade control, web and CLI together. Stop legacy host sessions and services first. Replace `dirigent-host` modules and `host.toml` with [worker configuration](docs/guides/hosts.md), enroll again and reselect the environment of old host sessions. Old directories are not adopted or removed automatically.
- Worker placement now uses an identity and an explicit runtime, not a hostname. See the [HTTP API](docs/reference/http-api.md). The chart runs the new Postgres migration on upgrade.
- Upgrading from before 0.1.26 still requires the [offline journal cutover](docs/operating/operations.md#native-cutover).

### Fixed
- Update chlive to `bdf7be845eb2` for journal event timestamps.

## 0.1.26 (2026-12-16)

### Breaking deployment change
- chlive now commits to its own persistent journal and flushes directly to ClickHouse. No Kafka, Connect, pause server or ingestion Keeper required. Existing installations must [drain and fence the old pipeline and set the initial offset](docs/operating/operations.md#native-cutover) **before** upgrading. Do not roll back across the cutover after native writes.

### Fixed
- Compaction preserves the redacted session notes prefix so the summary call can reuse cached context.
- Players retry ambiguous journal writes with stable receipts and stop on failed appends. Control waits for committed events to flush before deleting session history.

## 0.1.25 (2026-12-14)

### Changed
- ChatGPT requests send stable session and thread headers alongside the prompt cache key. The usage panel shows the percentage of input served from reported cache reads.
- ChatGPT Auto can compact early after three large prompts with low cache reuse. Set a fixed context budget to opt out.
- Read, Bash and Grep return shorter results. Edit reports the first affected line instead of repeating code. Compaction asks for a shorter handoff.

### Fixed
- Grep applies the file type and glob together instead of returning files matching either filter.

## 0.1.24 (2026-12-14)

### Added
- Queue messages for separate turns or steer the running turn. Edit, cancel or promote queued messages before the player takes them. The queue survives restarts.
- The context panel shows where the window came from and whether a session cap lowered it.

### Changed
- Auto prefers the linked plan's maximum context window. GPT-6.3 Astra falls back to 1.05M tokens and compacts at 90% of the smaller of the working budget and its 922k input limit.
- User messages have distinct bubbles. Stop replaces the Send arrow during a turn. Tool activity updates in short batches and attached images animate in.

### Fixed
- Apple shortcuts leave Control free for text navigation. Selected drafts remain readable, expanded notes align with their headers, and search previews and summaries render Markdown.

## 0.1.23 (2026-12-13)

### Added
- Coders can ask questions and request secrets. The session waits for an answer and resumes when the owner responds.
- The web app saves private drafts, searches sessions with ⌘/Ctrl+K and shows keyboard shortcuts with ⌘/Ctrl+/.
- The context ring shows the last measured reply and compaction threshold. Turn and session breakdowns estimate equivalent API costs, including on ChatGPT plans.

### Changed
- The player discovers each model's context window and compacts at 90% of it. Owners can set a lower budget in the model picker. A timer shows when compaction is running.
- The redesigned chat groups tool activity, previews file diffs and keeps model and machine controls next to the composer on desktop and phones.
- File reads default to 300 lines. Search, fetch and edit results are shorter, and repeated compactions retain a bounded list of recent files.

### Fixed
- Context estimates no longer reuse measurements from imported agents or count omitted images as full visual input. Switching to a smaller window no longer risks overrunning the fallback transcript.

## 0.1.22 (2026-12-12)

### Fixed
- `ShareFile` and `ViewImage` accept an empty unused path or attachment ID. `ShareFile` checks all sources before uploading a batch.
- E2E now reports failures in either stack suite. Kubernetes CI fetches the VM disk alongside other image builds, cluster setup and test compilation.

## 0.1.21 (2026-12-12)

### Added
- Paste, drop or pick up to eight PNG, JPEG or WebP images per message in the web app. Coders can inspect images with `Read` or `ViewImage` and find earlier attachments with `ListAttachments`, even after compaction.
- Coders can deliver images and other files with `ShareFile`. Session viewers can browse images and download originals. Attachments are stored once per session by content hash in Garage or S3.
- Player VMs include `agent-browser` 0.45.0 and headless Chromium for testing local web apps. Each player gets its own browser session on demand, with screenshots and downloads in scratch.

## 0.1.20 (2026-12-12)

### Added
- Coders have disposable scratch space and session notes outside the workspace. Notes follow the session between players through independent `memory_changed` bundles; `MEMORY.md` reloads after compaction.
- `WebFetch` reads public web documents without a browser or API key. The player keeps the original response and HTML's Markdown conversion in scratch for further reading.
- Optional `WebSearch` through Brave Search. Set `search.brave.existingSecret` to a Secret with the API token under `apiKey`; only control receives it.

### Fixed
- Web sign-ins renew without Postgres reporting ambiguous duration arithmetic.

## 0.1.19 (2026-12-01)

### Added
- `postgres.parameters`: PostgreSQL parameters for the chart's Postgres, over the chart's own.
- Control's `GET /health`: `503` while Postgres is unavailable, for monitoring.

### Changed
- The chart's Postgres invalidates a replication slot that holds more than a quarter of its volume in WAL (`max_slot_wal_keep_size`), so a stuck or gone chlive can no longer fill it and take control down. chlive then makes its slot again and reloads the grants.
- The chart's Postgres no longer forces a WAL switch every 5 minutes (CloudNativePG's `archive_timeout`, as the chart archives nowhere): each was a whole 16MB segment however little was written, about 1GB of WAL a day for a few small writes.
- A web sign-in's expiry is pushed on at most once a day rather than with every token, about every 9 minutes for each open tab.

### Fixed
- Control no longer exits when its Postgres connection drops: it connects again on the next use (backing off to 30 s), and meanwhile answers `503` "Postgres is unavailable", with why. Running players keep their leases, and chlive control's keys. Starting, it waits a minute for Postgres before it exits saying so.
- chlive's replication slot follows the WAL written outside the grants: it moved only on commits to the published tables, so Postgres kept everything else until the volume filled. chlive now also warns when its slot falls far behind, and makes it again when it's invalidated or gone (chlive `0249639`).
- The players, the CLI and the web reconnect to chlive with growing, jittered waits when it refuses their credential, instead of every half second.

## 0.1.18 (2026-11-19)

### Fixed
- Custom NixOS system builds fall back to building when an unsigned cache entry is rejected and verify the published closure before reporting it ready.
- Workspace snapshots, imports and restores preserve file contents verbatim, including credentials. Existing secret markers stay literal. Only tool output is redacted.

## 0.1.17 (2026-11-18)

### Added
- GPT-6.2 Astra and Sol (`gpt-6.2-astra`, `gpt-6.2-sol`) on a ChatGPT plan: with no thinking asked, they run at low effort, as OpenAI refuses `none` for them. So do the earlier Astra and Sol models, whose no-thinking calls were refused (GPT-6 Astra's among them).

### Changed
- The images are built with nix2container, in layers that stay the same from one release to the next unless what's in them changed (the players' VM's disk, Bun, kopia, the tools), so a cluster pulling a new release fetches only what changed.
- The players' Nix cache is written with zstd rather than xz, so a cluster's system (after its NixOS configuration changes) and what a session built is much faster to put there; what's in it already stays readable.
- The players' VM image's disk is a compressed qcow2, so it's smaller to pull.

## 0.1.16 (2026-11-16)

### Fixed
- With the shared Nix store, a build reading much of it could kill the VM's virtiofsd (KubeVirt gives it 80M), after which anything reading the store in that VM hung for good, the session's turn with it. The chart now gives it 1Gi and a core (`nix.shared.virtiofs.resources`).
- A command that left a process holding its output (in the background, or one that couldn't be killed) kept its Bash call, and so its turn, from ever ending: an interrupt or a stop was taken but did nothing. Once a command ends, times out or is cut, Bash waits for its output a moment only, and an interrupted turn ends within seconds whatever its tools do.

## 0.1.15 (2026-11-16)

### Added
- A session's machine (cores, memory, disk) can be changed after it's made: **Machine** in the web's session menu, or `PUT /sessions/{id}/machine`. An idle session starts on it next; an active one moves, its player stopping once its turn is done and the next starting on the new machine at once. The disk only grows. A session on a host keeps the host's.

### Changed
- The dirigent's `switch_model` is now `update_session`, which also changes a session's machine: a model, effort, provider, cores, memory and disk, each optional, and it reports each part (one refused doesn't undo the other).

### Fixed
- The web was slow on a long session (an imported one, say): it read and drew the whole log. A session now opens on its last 20 turns, and scrolling to the top loads 20 more at a time.
- A session on Anthropic could fail every call after a release changed its tools (or its system prompt): newer models bind thinking to the conversation it was made in, and accounts made since 2026-08-31 have calls replaying older thinking refused. Refused so, the player goes on without the thinking so far, once and from then on; what it thinks afterwards goes back as before.

## 0.1.14 (2026-11-16)

### Fixed
- The CLI didn't build on macOS (Homebrew, and the Cachix build of its Nix package): the player's new VM hook called `sethostname` with Linux's length type. 0.1.13's images are fine; its CLI wasn't published.

## 0.1.13 (2026-11-15)

### Added
- A session's model, effort and provider can be switched while it lives: **Model** in the web's session menu, the dirigent's `switch_model` tool, or `PUT /sessions/{id}/model`. A running session takes them from its next model call (the call running finishes as it began); an idle one starts with them. The conversation goes on whole, compacted first if it no longer fits the new model's window; thinking goes back only to the provider that made it. The log records it (`model_changed`, and `player_attached` now says what its player runs), and the chat shows it. The first call after a switch reads the conversation without the provider's cache, once.
- A players' VM's system knows its session while it runs: `/run/dirigent/session/env` (its id, part, repository), its secrets as files in `/run/dirigent/session/secrets/` (root's, kept as they change), the hostname `dirigent-<id>`, and `dirigent-session.target`, started then and stopped when the session ends. The cluster's own configuration (`player.nixos.files`) hangs units on it; the machines guide has a recipe that puts each session on your tailnet with NixOS's Tailscale module and a `TS_AUTHKEY` secret.

## 0.1.12 (2026-11-15)

### Added
- Versions and debug info: the web's account menu has **About and debug info**, and the CLI `dirigent version` (`--json`). Both show the web's, control's and the CLI's versions, control's runner, the players' VM image and system, Postgres's and ClickHouse's versions, the install's pods in Kubernetes (images, readiness, restarts), and your hosts' versions; the web also shows the open session's player, and copies it all as JSON. control serves it as `GET /about` and lists its namespace's pods for it: its Role gains `list` on pods.
- `dirigent whoami` tells the dirigent's version and the CLI's; the web's status bar, the session's player's.
- `dirigent host status` tells what of the host runs here, and where: its service (whichever installed it: `host install`, Homebrew, home-manager, NixOS), its pid, user, last exit and log; whether dirigent has it connected; the sessions running here (pid, uptime, repository, directory) and the directories kept; the last warnings and errors in its log. `--json` too.

### Changed
- A host is always a user's, signed in with that user's own `dirigent login`, never root. On macOS it's a launchd agent in your login session, where Xcode's keychain and the Simulator are (a locked screen doesn't stop it; for restarts, automatic login); on Linux a systemd user unit that `host install` makes linger, so it runs from boot.
  - **Removed**: `dirigent host install --system` (with `--user`, `--credentials`), `host run --system`, and the nix-darwin module (`darwinModules.dirigent-host`). A system daemon left from them shows in `host status`, with how to remove it; the hosts guide has the steps.
  - The NixOS module needs `user` and uses their credentials and `~/dirigent`; `credentialsFile` is gone.

### Fixed
- `dirigent import`, `dirigent sync` and hosts' players panicked connecting to chlive over `wss://` ("Could not automatically determine the process-level CryptoProvider"): two TLS backends were built in. Only one is now.

## 0.1.11 (2026-11-15)

### Added
- The chart's Services take annotations: `control.service.annotations`, `chlive.service.annotations`, `web.service.annotations`, e.g. to put control's players' service (for hosts) and the web on a tailnet with the Tailscale operator. The installing guide has the recipe.

### Fixed
- The web's chat opened sessions partway up their history, and jumped while a reply streamed. It now keeps to the bottom while you're there, and stays where you scroll to otherwise.

## 0.1.10 (2026-11-15)

### Added
- Documentation: a README, and `docs/` on using dirigent (the web, sessions, the agent, dirigents, accounts and secrets, workspaces, hosts, importing), running it (installing, configuration, machines and systems, operations), references (CLI, HTTP API, events, control) and its architecture.
- Releases' CLI is in the `dirigent.cachix.org` Nix cache (x86_64 and aarch64 Linux, Apple silicon macOS), which the flake names: `nix profile install github:adamchol/dirigent-0/v<version>#cli` downloads it.

### Fixed
- A session that came back to a host it had run on worked on the files the host kept, without what it did elsewhere meanwhile, and mirrored them into the log as its latest. Its player now brings them up to the session's latest files.

## 0.1.9 (2026-11-15)

### Added
- `dirigent import claude-code|codex [<id>]` makes another agent's session a dirigent session that goes on from where it was. Without an id, it takes the last session of the current directory.
  - The conversation goes into the new session's log: turns, replies, tool calls and results, compactions and the title. Thinking is kept to read but never sent to a model again. Tools dirigent doesn't have stay in the history as they were called.
  - The workspace is the project's git remote and branch, with the project's files as they are on your machine on top: uncommitted changes and untracked files too, not ignored ones.
  - What looks like a key or token is redacted, in the conversation and in the files git doesn't have as committed. `--no-redact` keeps it.
  - `--dry-run` shows what would be imported. Importing the same session again says where it went; `--again` makes another session.
  - The session isn't started: your next message starts it.
- Codex sessions are read from Codex's rollout format, which hasn't been tried on a real Codex session yet.
- Hosts: your own machines run your sessions (`dirigent host`).
  - The host connects to dirigent as you, and runs a player for each session you place on it, in a directory of its own under its roots. It's listed while it's connected; nothing about it is stored.
  - In the web: a new session's "Runs on", an idle session's "Runs on" menu, and your hosts in Settings. Through the API: `PUT /sessions/{id}/environment` and `GET /environments`.
  - Its config is `~/.config/dirigent/host.toml`: `url`, `name`, `roots`, `slots`, `labels`, `environment` (added to the players' system prompt, which describes the host's system and user in place of the cluster's NixOS VMs).
  - As a service: `dirigent host install` (a launchd agent on macOS, a systemd user unit on Linux), or `sudo dirigent host install --system [--user <name>]` (a launchd daemon, a systemd system unit). There are modules too: `homeManagerModules`, `nixosModules` and `darwinModules.dirigent-host`.
  - Homebrew: `brew install adamchol/dirigent/dirigent`, built from source; `brew services start dirigent` runs the host.
  - With `hosts.expose`, the chart routes control's players' service (gRPC) at the web's address, so a host needs only `url`. Otherwise, give hosts its address (`players`), e.g. on a tailnet.
- A session moving between the cluster and a host keeps its files: a player that finds the workspace gone, with no checkpoint to restore, gets the files the log has (all but those .gitignore leaves out, and those over 50 MB). The conversation notes the move.

### Fixed
- On ClickHouse before 26.x, 0.1.8's ingestion dropped every event: the message times' UTC text (`2026-11-14T23:37:12.111Z`) is read only with `date_time_input_format=best_effort`, which the pipeline's inserts now set. With `ingestion.enabled: false`, add it to your connector's `clickhouseSettings`. Events lost meanwhile can be ingested again from the topic, while it has them.

### Changed
- Leases are taken with a token: control gives one to each player it starts, for that session alone. A player's id, which a session's log shows, no longer lets anything that reaches control's players' service take the lease. Players and VMs of earlier releases can't take leases from this control (`--reserved-only`, which the chart sets).
- The player is a library too: the CLI runs players itself (`dirigent __player`), so one binary is all a host needs.
- The player's logging target is `dirigent_player` (e.g. `RUST_LOG=dirigent_player=debug`).

### Notes
- An imported session's rows carry the time of the import. The web marks where the imported conversation ends, with the dates it really had.

## 0.1.8 (2026-11-14)

### Changed
- The player comes on its own small disk (image `player`), beside the VM's NixOS disk. A release that changes only dirigent leaves the VM image as it was, so nodes pull a few MB instead of the whole disk.
- A cluster's own system for the VMs is rebuilt only when the VM image changes, not on every dirigent release.
- A failed model call says what the provider said: `API error 400: <its message> (<its code>)`, in place of the raw response.
- A session with no thinking runs at low effort on models that can't stop thinking (Claude Opus 5.5, Sonnet 5.5, Fable), where it failed before.

### Fixed
- Message times in ClickHouse were saved as 9999-12-31 on ClickHouse 26.8, which reads a bare number as seconds. The pipeline now stores them as UTC text, which every version reads the same. This broke the web's message times, its ordering of sessions by activity, and the TTL on `model_delta` rows.
- On a ChatGPT plan, a turn ended early when the model called several tools at once: only the first was run. All of them run now.
- On a ChatGPT plan with GPT-5.6 and later, calls were refused for asking for explicit prompt caching. The session is now the prompt cache key.
- Compaction:
  - The summary quoted the compaction instructions as the user's latest request.
  - After a compaction, Claude's newer models (Haiku, Sonnet and Opus 5.5, and Fable) refused the kept turns' thinking on accounts made on or after 2026-08-31. Kept turns now go without it.
  - Compaction could keep a large tool result and drop almost nothing, then retry after every reply.
  - A reply that isn't a summary (a refusal, or an answer to the user) is no longer taken as one.
- Warm VMs:
  - The pool is refilled once a warm VM is taken, and emptied when none are wanted.
  - Warm VMs are told `DIRIGENT_WARM=true`, which their player accepts.
- A VM booting into a cluster's system mounts the shared store before looking for the system in it.
- Shared-store paths a generation's writer missed are retried, up to 3 times.
- A deleted VM's turn finishes before its shared-store mount goes.
- The tools image's Nix finds its CA bundle, so shared-store writers reach cache.nixos.org.

### Notes
- Warm VMs, per-session machines, booting into a cluster's own system and the shared store have now been tested on a cluster (k3s with KubeVirt).
- If you run ClickHouse 26.8, rows ingested before this release keep the 9999 timestamp. They can be repaired from the topic's message timestamps while the topic still has them (90 days by default). The chart's new pipeline config applies on upgrade; with `ingestion.enabled: false`, add the `ts` transform yourself (see `ingestion.pipelines` in `values.yaml`).

## 0.1.7 (2026-11-12)

### Added
- Each session has its own machine: cores, memory and workspace disk, chosen when it's made in the new-session form's "Machine" section, or by a dirigent's `create_session`. A session that asks for none gets the default machine as it is when the session starts.
- The default machine is the chart's (`player.cpu`, `memory` and `workspaceSize`). With `player.defaultsPerUser`, each user sets their own in Settings, and what they leave out is the chart's.
- `player.limits` caps what a session's machine may have. It has no limits by default.
- Warm VMs (`player.warm.count`, 0 by default) are booted ahead of time, so a starting session on their machine skips the boot:
  - without per-user defaults, that many on the default machine;
  - with them, that many for each user who made a session lately (`player.warm.activeWithin`), on their own machine.

  A session on any other machine, or with none waiting, gets a VM of its own. Warm VMs are replaced on an upgrade, a new default machine, a new players' system or a new shared-store generation.

### Notes
- Warm VMs and per-session machines haven't been verified on a cluster yet.

## 0.1.6 (2026-11-12)

### Added
- The players' VMs come with common tools on the agent's PATH: coreutils and friends, archives, curl, wget, ssh, ripgrep, fd, jq, git, gh, gcc, make, pkg-config and Python. `nixpkgs#…` and `<nixpkgs>` are pinned to the image's nixpkgs. The root disk has about 24 GB for the Nix store.
- The system prompt describes the environment: root on NixOS, `nix shell` for anything missing, `nix develop` for a project's flake, and a venv for Python.
- A cluster's own NixOS configuration for the VMs (`player.nixos.files`):
  - Control builds it in a VM, once per configuration and dirigent version, signs it, and puts it in a new S3 Nix cache (`nix.cache`, bucket `dirigent-nix`).
  - Sessions' VMs boot into it with kexec, kernel and all.
  - While it's building, or after it failed, sessions run the stock system. A system no VM comes up with is marked broken.
  - Progress shows as Events on ConfigMap `dirigent-player-nixos` and at `GET /system`, and the web's Settings say which system new sessions get.
- An optional Nix store all VMs share (`nix.shared`, off by default):
  - What sessions add to their store is put into read-only generations on a shared volume, which later VMs mount under their own.
  - `promote: upstream` takes only upstream-signed paths; `all` takes everything, with a warning in the values about leaks.
  - It needs KubeVirt's `EnableVirtioFsStorageVolumes` feature gate and uses Nix's experimental local-overlay store.

### Fixed
- Files over 50 MB are restored with the workspace. Kopia had a size cap that left them out of checkpoints; it now has none. Files `.gitignore` excludes stay out.

### Notes
- Booting into a cluster's own system and sharing through the shared store haven't been verified end to end on a cluster yet.

## 0.1.5 (2026-11-11)

### Added
- Per-user settings, kept by control. The first is which events the chat shows: the conversation, its activity, or everything.
- A message sent to an idle session starts it.

## 0.1.4 (2026-11-11)

### Added
- Private GitHub repositories, cloned either with the user's `GITHUB_TOKEN` secret or through an optional GitHub App (`github.app`). Users connect the App in the web's account menu. Each session gets a token for its own repository alone, renewed hourly.
- A starting session shows what it's waiting on.

### Changed
- Web sign-ins are held in a cookie-backed session.

## 0.1.3 (2026-11-11)

### Added
- Sessions can be archived and deleted. Deleting removes the session's events from ClickHouse and its checkpoints.
- The log records each player's version. Logs saved at each release are tested to still load.

## 0.1.2 (2026-11-11)

### Fixed
- Tool calls in OpenAI replies that completed are run, and an empty model stream fails the turn.

### Added
- The CLI is a Nix package of its own.

## 0.1.1 (2026-11-11)

### Fixed
- ClickHouse's role DDL no longer names a user directory.

### Changed
- A release tag must match the chart's version, and images are tagged from its appVersion.

## 0.1.0 (2026-11-10)

The first release.

- **Players**:
  - headless coding agents on Anthropic's API (prompt caching, retries with backoff), or on a ChatGPT plan linked through the `dirigent` CLI;
  - read output capped, and the context compacted near the window or on overflow.
- **The log**: every session event goes to Kafka, then to one ClickHouse table ordered by Kafka offset. chlive serves it live.
- **Control**:
  - leases sessions to players, with grants, writing through chlive;
  - starts, stops and restarts players, who hold sessions over a gRPC lease and hand them over when stopped.
- **Sessions**:
  - a spec of model, effort and git source, cloned into the workspace;
  - a generated title and description, which owners can rename and hold;
  - dirigents: sessions that start and steer other sessions.
- **Workspaces**:
  - checkpointed to kopia on S3 after every turn, and restored when gone;
  - mirrored into the log as git bundles after each tool call, which `dirigent sync` follows locally.
- **Access**:
  - Google sign-in with control-signed tokens;
  - per-user Anthropic keys, and sessions' secrets requested by the dirigent, sent on the lease and redacted from the log.
- **Web UI**: watch sessions live, start, stop and message them, with streamed replies, sorted by activity.
- **Kubernetes**:
  - players as KubeVirt VMs, installed by a Helm chart;
  - an optional single-node Garage for S3, and an optional Gateway API HTTPRoute;
  - secrets made at runtime by `control ensure-secrets`;
  - ClickHouse and Postgres migrations by openmig.
- **CI**: images built on nixbuild.net and pushed, with the chart, to ghcr.
