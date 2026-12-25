# Workers

A worker runs sessions on a computer you choose. It makes outbound connections only; it doesn't need Kubernetes, an inbound port or access to the databases. The built-in cluster runner remains available. A worker runs **containers by default**. Native execution is a separate, explicit opt-in.

## Connect a machine

Install `dirigent` (Nix, Homebrew or the CLI) and start rootless Podman or Docker. Run as your normal OS account:

```sh
dirigent worker up --url https://dirigent.example.com
```

The URL is optional. The CLI remembers the server and can enroll using your existing `dirigent login`. Otherwise it asks for the server and prints a pairing code. Paste that code under **Settings → Workers → Pair** in the web app, then verify the account and confirm in your terminal. Only approve machines you trust: a worker and its administrators can access the sessions, files and credentials sent there. Use HTTPS/WSS outside isolated development. Do not expose declared authentication on untrusted networks.

`up` installs and starts a systemd user unit on Linux or a launchd agent in your login session on macOS (with access to Xcode, the Simulator and your keychain). `dirigent worker down` removes this service; players already running hold their own leases. Alternatively run in the foreground:

```sh
dirigent worker up --foreground
dirigent worker up --temporary --once
```

`--temporary` enrolls afresh without saving a machine credential. The registration expires after about ten minutes disconnected; local files are not wiped. `--once` accepts one session and exits after its player finishes. Both imply foreground. `worker run` is the foreground entry point for service managers. For Homebrew use `brew services start dirigent` **instead of** the CLI installer, after signing in or provisioning an enrollment file.

## Unattended and shared workers

From a signed-in CLI, make a **one-use file** valid for ten minutes. Transfer it securely to the worker. Never put it in a repository or Nix store.

```sh
dirigent worker grant ./enrollment.json
# On the worker:
dirigent worker up --enrollment-file ./enrollment.json
```

Add `--shared` to `grant` for a worker offered to everyone on this installation. Control requires the enrolling subject in `DIRIGENT_WORKER_ADMINS` (comma-separated full subjects, empty by default). Only trusted operators should have this permission. Shared workers cannot advertise native execution. Use a dedicated unprivileged account, rootless engine, trusted image and an appropriate network policy. A container shares its engine's kernel; it is not a VM.

The credential lives in `worker.json` beside the CLI credentials (0600), not in the service command or player arguments. Control stores only its digest. Sign-out of your personal account does not revoke a worker. `worker list` shows IDs; `worker drain ID` rejects new work without interrupting existing sessions; `worker resume ID` reopens it. `worker revoke ID` invalidates the identity and its player leases. Stop the service and `worker logout` to clear the local credential before re-enrolling. `worker status` inspects local services, players and logs. A disconnected registration is still listed in Settings.

## Sessions

Choose **Environment** when creating a session, or use the machine button in the composer to move an idle managed session. A pinned worker never silently falls back to another machine. Automatic container placement considers compatible platforms, labels, available slots, CPU, memory, disk, local workspaces and cached images. It never schedules a native player. Containers use a plain Linux image with Nix and project tooling from your flake. CPU and memory are engine limits; disk is a scheduling budget with periodic checks of the mounted workspace, not a hard filesystem quota. The writable container layer is disposable.

Managed workspaces live under `<root>/<session-id>/workspace`. The worker keeps state and logs alongside them and only reuses or forgets session directories marked for that server, account and sharing scope. If you repurpose a worker, choose fresh roots or move the old directories aside. On moves, the file mirror follows the session. Ignored and oversized files do not move via the mirror; a trusted worker can also be configured with a Kopia token file. See [Workspaces](workspaces.md).

A dropped player can reclaim its lease during the grace period. After expiry, control retries a lost worker session when compatible capacity is available. A pinned laptop can sleep and return; recovery waits for that laptop. Explicit stop, normal lease release and archive cancel recovery. This is best effort, not process migration: interrupted commands may have had effects and are not guaranteed to finish. Inspect the log and files before retrying them.

## Native execution

```sh
# Personal worker, native only, managed workspaces plus any existing project directory
dirigent worker up --native --no-container --allow-all
# Or restrict which existing directories can be selected:
dirigent worker up --native --allow "$HOME/src" --allow "$HOME/work"
```

`--native` alone enables managed native sessions. Without an existing directory, each session gets a managed workspace. An absolute existing path must resolve into an allowed tree or be permitted by `--allow-all`. It cannot overlap managed storage. Native sessions can run concurrently in different directories; a directory is locked during use. An existing directory is never cloned into, mirrored, checkpointed, restored or deleted by workspace management, and its session stays pinned. Tool calls can of course change its files.

**Native means full OS-user access.** Directory selection is not a sandbox. No CPU, RAM or disk limits apply to native sessions. Set up tools, signing and permissions on the computer itself. Only the installed service reuses its installation flags. Foreground and one-shot flags apply to that invocation alone. To turn native off, remove it from `worker.toml` and run `dirigent worker up` without native flags. Already running players keep their leases until stopped or revoked.

## Configuration

`~/.config/dirigent/worker.toml` (`$DIRIGENT_WORKER_CONFIG` overrides). All fields are optional. Example:

```toml
url = "https://dirigent.example.com"
name = "studio"
roots = ["~/dirigent"]
slots = 3
labels = ["xcode"]
# control_grpc = "http://dirigent-control:8091" # optional direct route on a trusted tailnet
# chlive = "wss://events.example.com/live" # direct event path
# engine = "podman"                       # otherwise Podman, then Docker
# image = "registry.example.com/dirigent-runtime:VERSION"
# cpu = 8                                 # container scheduling capacity
# memory = 16                             # GiB
# disk = 100                              # GiB
# native = true
# allow = ["~/src"]                      # or allow_all = true
# no_container = true
# enrollment_file = "/run/secrets/worker-grant"
# kopia_token_file = "/run/secrets/kopia"
```

`url` gives the API at `/api`, worker control and player leases at `/connect`, and chlive events at `/live`. The latter two use separate WebSockets. The same HTTP/1.1 web proxy works for both; no public gRPC route is required. Upgrade web, control, the CLI and the worker runtime together. To keep direct gRPC, set `control_grpc` (`controlGrpc` in Home Manager or NixOS); the old `players` name remains an alias. Remove the override to use WebSocket. A direct override never silently falls back to another control endpoint. Each player connects to chlive independently. With an explicit direct chlive address and a web API, the player tries the web proxy instead if direct TCP connection fails at startup. Both routes must serve the same install. Make sure the addresses work **from inside containers**, where loopback is not the worker. The stock runtime image is `ghcr.io/adamchol/dirigent-runtime` with the CLI release tag (`master` in development); `nix build .#runtime-image` builds it locally.

For declarative setup import `dirigent.homeManagerModules.dirigent-worker` or `dirigent.nixosModules.dirigent-worker` and configure `services.dirigent-worker`. On NixOS set `user` and provision the account's engine (including subordinate IDs and delegated cgroups where required). `enrollmentFile` is a path string, never a secret literal. The modules also accept `package`, `path`, `playerArgs`, `environment`, `native`, `noContainer`, `allow`, `allowAll`, `kopiaTokenFile`, the endpoint names, `engine`, `image`, `slots`, `cpu`, `memory`, `disk`, `labels`, `roots` and `name`.

```nix
services.dirigent-worker = {
  enable = true;
  user = "builder"; # NixOS only
  enrollmentFile = "/run/secrets/worker-grant";
  slots = 2;
};
```
