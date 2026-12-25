// Control's HTTP API (control/src/main.rs), through the web server's `/api` proxy, as `Who`
// says: in control's `declared` auth the user chosen at the top (the `dirigent-user` header), in
// its `oidc` auth whoever signed in with Google (their ID token).

import type { Named, Shown, Source } from "./events.ts";

export type Effort = "low" | "medium" | "high" | "max";
export type Part = "coder" | "dirigent";
/** Who a session's model calls are paid to: Anthropic, or its owner's ChatGPT plan. */
export type Provider = "anthropic" | "chatgpt";

export interface SessionSpec {
  model: string;
  effort: Effort | null;
  context_limit?: number;
  source?: Source | null;
  /** Absent: a coder. */
  part?: Part;
  /** Absent: Anthropic. */
  provider?: Provider;
  /** Its machine; absent, the cluster's default one. */
  resources?: Resources;
}

/** A player's machine: its cores, and its memory and workspace disk in GiB. */
export interface Resources {
  cpu: number;
  memory: number;
  disk: number;
}

/** `SessionInfo` (protocol/src/control.rs): a session as its caller sees it. */
export interface SessionInfo {
  id: string;
  spec: SessionSpec;
  epoch: number;
  /** The player holding its lease; none, the session is idle. */
  player: { subject: string; attached: boolean } | null;
  /** Who made it: the user who writes to it, starts and stops it. */
  owner: string;
  /** Who else may read it. */
  viewers: string[];
  /** The caller's. */
  role: "owner" | "viewer";
  /** When it was made, in milliseconds since the Unix epoch. */
  created: number;
  /** The names of the secrets its tools get (its own, and its owner's for all their sessions). */
  secrets?: string[];
  /** Since when it's archived (no player takes it until it's unarchived), in milliseconds since
   * the Unix epoch; none, it isn't. */
  archived?: number | null;
  /** Where its owner placed it: one of their hosts, by name; none, the cluster. */
  environment?: string | null;
  execution?: Execution;
  worker?: string;
  recovering?: boolean;
  startup?: StartupPhase;
}

const progress = {
  waiting: "Waiting for a compatible worker…",
  launching: "Launching the player…",
  acquiring: "Acquiring the session lease…",
  events: "Connecting to the event service…",
  workspace: "Preparing the workspace…",
  ready: "",
};
const failures = {
  launch_failed: "Check the worker runtime and directory permissions.",
  lease_failed: "The player couldn't acquire its lease. Check the worker's control connection.",
  events_failed: "The player couldn't open the session log. Check /live WebSocket access, TLS and event permissions.",
  workspace_failed: "Check repository access, storage and the player's log.",
};
export type StartupPhase = keyof typeof progress | keyof typeof failures;

// Control is authoritative even when the journal itself is unavailable.
export function startupStatus(phase?: StartupPhase) {
  if (!phase) return {};
  if (Object.hasOwn(failures, phase)) return { failure: failures[phase as keyof typeof failures] };
  return { label: progress[phase as keyof typeof progress] };
}

/** How control knows its callers (`GET /auth`). */
export type Auth = { mode: "declared" } | { mode: "oidc"; google_client_id: string };

/** The ChatGPT plan a user linked (through the CLI), and why it's broken, if it is. */
export interface Link {
  email: string;
  broken: string | null;
}

/** Who the caller is to control, their link, and their Anthropic key (`GET /me`). */
export interface Me {
  subject: string;
  chatgpt: Link | null;
  /** Their key's last four characters; none, they gave none. */
  anthropic?: { hint: string } | null;
}

/** A model a ChatGPT plan has. */
export interface Model {
  slug: string;
  display_name: string;
}

/** Who calls: a subject; signed in, with the token of their sign-in (control's, for it and chlive). */
export interface Who {
  user: string;
  token?: string;
}

export async function auth(): Promise<Auth> {
  const res = await fetch("/api/auth");
  if (!res.ok) throw new Error(`${res.status}: ${(await res.text()) || res.statusText}`);
  return res.json();
}

/** A chlive credential: the sign-in's token, signed in; else, in `declared` auth, one control signs. */
export async function token(who: Who): Promise<string> {
  if (who.token) return who.token;
  return (await (await call(who, "POST", "/token")).json()).token;
}

export type State = "active" | "away" | "idle";

export function state(s: SessionInfo): State {
  return s.recovering ? "away" : !s.player ? "idle" : s.player.attached ? "active" : "away";
}

export function part(s: SessionInfo): Part {
  return s.spec.part ?? "coder";
}

export function provider(s: SessionInfo): Provider {
  return s.spec.provider ?? "anthropic";
}

export function authHeaders(who: Who): Record<string, string> {
  return who.token ? { authorization: `Bearer ${who.token}` } : { "dirigent-user": who.user };
}

async function call(who: Who, method: string, path: string, body?: unknown): Promise<Response> {
  const headers = authHeaders(who);
  if (body !== undefined) headers["content-type"] = "application/json";
  const res = await fetch(`/api${path}`, {
    method,
    headers,
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (!res.ok) throw new Error(`${res.status}: ${(await res.text()) || res.statusText}`);
  return res;
}

export async function me(who: Who): Promise<Me> {
  return (await call(who, "GET", "/me")).json();
}

/** The models `who`'s ChatGPT plan has. */
export async function models(who: Who): Promise<Model[]> {
  return (await call(who, "GET", "/links/chatgpt/models")).json();
}

/** The sessions `who` owns or views. */
export async function sessions(who: Who): Promise<SessionInfo[]> {
  return (await call(who, "GET", "/sessions")).json();
}

/** Make the session `id`, `who`'s (or find it, with the same spec): on their host `environment`,
 * or the cluster. */
export async function put(who: Who, id: string, spec: Partial<SessionSpec>, start: boolean, placement?: Placement) {
  await call(who, "PUT", `/sessions/${id}`, { ...spec, start, ...placement });
}

/** A session's model, effort and provider: what of its spec can change while it lives. */
export interface ModelSettings {
  model: string;
  effort: Effort | null;
  context_limit?: number;
  provider: Provider;
}

export function settingsOf(s: SessionInfo): ModelSettings {
  return { model: s.spec.model, effort: s.spec.effort, provider: provider(s), context_limit: s.spec.context_limit };
}

/** One line of them: "claude-sonnet-5 · high, on a ChatGPT plan". */
export function settingsLine(s: ModelSettings): string {
  const on = s.provider === "chatgpt" ? ", on a ChatGPT plan" : "";
  return `${s.model}${s.effort ? ` · ${s.effort}` : " · no thinking"}${on}${s.context_limit ? ` · ${s.context_limit.toLocaleString()} token cap` : ""}`;
}

/** Switch the session to `settings`: a running player takes them before its next model call. */
export async function setModel(who: Who, id: string, settings: ModelSettings) {
  await call(who, "PUT", `/sessions/${id}/model`, settings);
}

/** The session's machine is `resources` from now on: whether it moves to it (an active one,
 * once its turn is done), or just starts on it next. */
export async function setMachine(who: Who, id: string, resources: Partial<Resources>): Promise<boolean> {
  return (await call(who, "PUT", `/sessions/${id}/machine`, resources)).status === 202;
}

/** Place the session on `who`'s host `host` (none: the cluster), for its next start. */
export async function placeOn(who: Who, id: string, { environment, execution }: Placement) {
  await call(who, "PUT", `/sessions/${id}/environment`, { host: environment, execution });
}

export async function start(who: Who, id: string) {
  await call(who, "POST", `/sessions/${id}/start`);
}

/** `now`: cancel the running turn instead of letting it finish. */
export async function stop(who: Who, id: string, now: boolean) {
  await call(who, "POST", `/sessions/${id}/stop`, { now });
}

/** Delete the session (archived): control removes it, and what it left, for good. */
export async function deleteSession(who: Who, id: string) {
  await call(who, "DELETE", `/sessions/${id}`);
}

/** Archive the session (`on`; it must be idle), or unarchive it. */
export async function archive(who: Who, id: string, on: boolean) {
  await call(who, "POST", `/sessions/${id}/${on ? "archive" : "unarchive"}`);
}

export async function addViewer(who: Who, id: string, viewer: string) {
  await call(who, "PUT", `/sessions/${id}/viewers/${encodeURIComponent(viewer)}`);
}

export async function removeViewer(who: Who, id: string, viewer: string) {
  await call(who, "DELETE", `/sessions/${id}/viewers/${encodeURIComponent(viewer)}`);
}

/** A git URL's repository as `owner/name`, or the URL without its scheme. */
export function repo(url: string): string {
  const path = url.replace(/^[a-z+]+:\/\/|^git@/, "").replace(/\.git$/, "");
  const parts = path.split(/[/:]/).filter(Boolean);
  return parts.length >= 3 ? parts.slice(-2).join("/") : path;
}

/** What a session is called: its title, once it has one, or else `place`'s. */
export function title(s: SessionInfo, named?: Named): string {
  return named?.title || place(s);
}

/** Where a session works: its repository (and ref), or what it is without one. */
export function place(s: SessionInfo): string {
  if (part(s) === "dirigent") return "Dirigent";
  if (s.execution?.directory) return s.execution.directory.split("/").filter(Boolean).at(-1) ?? "/";
  const git = s.spec.source?.git;
  if (!git) return "Empty workspace";
  return git.ref ? `${repo(git.url)}@${git.ref}` : repo(git.url);
}

/** Give `who`'s Anthropic API key (control checks it with Anthropic first): its hint. */
export async function setAnthropicKey(who: Who, key: string): Promise<{ hint: string }> {
  return (await call(who, "PUT", "/links/anthropic", { key })).json();
}

export async function removeAnthropicKey(who: Who) {
  await call(who, "DELETE", "/links/anthropic");
}

/** Where secrets live: all `who`'s sessions (none), or one session's (its id). */
function secretsPath(session?: string): string {
  return session ? `/sessions/${session}/secrets` : "/secrets";
}

/** The names of the secrets, all sessions' or `session`'s own. */
export async function secrets(who: Who, session?: string): Promise<string[]> {
  return (await call(who, "GET", secretsPath(session))).json();
}

export async function setSecret(who: Who, name: string, value: string, session?: string) {
  await call(who, "PUT", `${secretsPath(session)}/${name}`, { value });
}

export async function removeSecret(who: Who, name: string, session?: string) {
  await call(who, "DELETE", `${secretsPath(session)}/${name}`);
}

/** Whether `name` may name a secret (control's rule): an environment variable's name. */
export function secretName(name: string): boolean {
  return /^[A-Z_][A-Z0-9_]{0,63}$/.test(name);
}

/** Whether control has a GitHub App, and the accounts whose installations of it `who` connected. */
export type GithubLink = { app: boolean; accounts: string[] };

export async function githubLink(who: Who): Promise<GithubLink> {
  return (await call(who, "GET", "/links/github")).json();
}

/** Where `who`'s browser goes to connect GitHub: installing the App, or (`existing`) authorizing it
 * for installations made already. GitHub sends it back to control, then here (`?github=…`). */
export async function connectGithub(who: Who, existing: boolean): Promise<string> {
  return (await call(who, "POST", "/links/github/start", { existing })).json().then((r) => r.url);
}

export async function unlinkGithub(who: Who) {
  await call(who, "DELETE", "/links/github");
}

/** Whether `who`'s sessions can read a repository, and how: `repo` is null for one not on GitHub;
 * `via` null for none, `why` saying what GitHub refused; `app`, whether there's an App to connect. */
export type Access = {
  repo: string | null;
  via?: "public" | "token" | "app" | null;
  why?: string | null;
  app: boolean;
};

export async function githubAccess(who: Who, url: string): Promise<Access> {
  return (await call(who, "GET", `/github/access?url=${encodeURIComponent(url)}`)).json();
}

/** Whether `url` is a repository on github.com (as control parses them). */
export function onGithub(url: string): boolean {
  return /^(https?:\/\/(www\.)?github\.com\/|git@github\.com:|ssh:\/\/git@github\.com\/)[\w.-]+\/[\w.-]+?(\.git)?\/?$/.test(url.trim());
}

/** `who`'s settings, as control keeps them (`control/src/settings.rs`). */
export type Settings = {
  /** How much of a session's log the chat shows. */
  events: Shown;
  /** Their sessions' default machine, where users have their own (`Machines.per_user`): what's
   * left out is the cluster's. */
  machine?: Partial<Resources>;
};

export async function settings(who: Who): Promise<Settings> {
  return (await call(who, "GET", "/settings")).json();
}

/** Keep `s` as `who`'s settings, all of them: control's answer. */
export async function saveSettings(who: Who, s: Settings): Promise<Settings> {
  return (await call(who, "PUT", "/settings", s)).json();
}

/** The system the players' VMs run: the image's stock one, unless the cluster has a configuration of
 * its own (the chart's `player.nixos`), built ahead of time. */
export type PlayerSystem = {
  configured: boolean;
  state?: "building" | "ready" | "failed" | "broken";
  store_path?: string;
  error?: string;
};

export async function playerSystem(who: Who): Promise<PlayerSystem> {
  return (await call(who, "GET", "/system")).json();
}

/** The players' machines (`control/src/machines.rs`): the cluster's default one, the most a
 * session's may have (absent: no limit), whether users have their own defaults, and how many VMs
 * are kept booted (per active user, with `per_user`). */
export type Machines = {
  defaults: Resources;
  limits: Partial<Resources>;
  per_user: boolean;
  warm: number;
};

export async function machines(who: Who): Promise<Machines> {
  return (await call(who, "GET", "/machines")).json();
}

export type Execution = { runtime: "native" | "container"; directory?: string; arch?: string; labels?: string[] };
export type Placement = { environment?: string | null; execution?: Execution };
export interface Worker {
  id: string;
  name: string;
  online: boolean;
  mine: boolean;
  shared: boolean;
  draining: boolean;
  temporary: boolean;
  busy: number;
  os?: string;
  arch?: string;
  labels?: string[];
  slots?: number;
  native?: boolean;
  container?: boolean;
  directories?: boolean;
  version?: string;
  free?: Resources;
  once?: boolean;
}

export interface Environments {
  cluster: Machines | null;
  workers: Worker[];
  admin: boolean;
}

export function placementKey(p: Placement) {
  return p.execution ? `${p.execution.runtime}:${p.environment ?? ""}` : "cluster";
}

export function placements(env: Environments) {
  const options: { value: string; label: string; placement: Placement }[] = [];
  if (env.cluster) options.push({ value: "cluster", label: "Cluster", placement: {} });
  const online = env.workers.filter(w => w.online && !w.draining);
  if (online.some(w => w.container)) {
    options.push({ value: "container:", label: "Container · Automatic", placement: { execution: { runtime: "container" } } });
  }
  for (const w of online) {
    for (const runtime of ["container", "native"] as const) {
      if (!w[runtime] || (runtime === "native" && (!w.mine || w.shared))) continue;
      const placement = { execution: { runtime }, environment: w.id };
      const duplicate = online.some(other => w.id !== other.id && w.name === other.name);
      const name = duplicate ? `${w.name} (${w.id.slice(0, 6)})` : w.name;
      const label = `${runtime === "native" ? "Native" : "Container"} · ${name}${w.shared ? " (shared)" : ""}`;
      options.push({ value: placementKey(placement), label, placement });
    }
  }
  return options;
}

export async function environments(who: Who): Promise<Environments> {
  return (await call(who, "GET", "/workers")).json();
}

export async function approveWorker(who: Who, proof: string) {
  await call(who, "POST", "/workers/grants", { proof });
}

export async function updateWorker(who: Who, id: string, draining: boolean | null) {
  if (draining === null) await call(who, "DELETE", `/workers/${id}`);
  else await call(who, "PUT", `/workers/${id}`, { draining });
}

/** One of the install's pods (in Kubernetes), as `GET /about` tells it. */
export interface Pod {
  name: string;
  /** Its `app.kubernetes.io/component` (or `app.kubernetes.io/name`, or `app`) label, else its name. */
  component: string;
  images: string[];
  phase: string;
  ready: boolean;
  restarts: number;
  started?: string;
}

/** What runs (`GET /about`): control, the players' VM image and system, the databases' versions
 * and, in Kubernetes, the install's pods; what control couldn't read is null, `errors` say why. */
export interface About {
  control: { version: string; started: string; runner: string | null };
  players: { vm: string; system: PlayerSystem | null };
  postgres: string | null;
  clickhouse: string | null;
  pods: Pod[] | null;
  errors: string[];
}

export async function about(who: Who): Promise<About> {
  return (await call(who, "GET", "/about")).json();
}

/** The web server's version (its `/version`): the app's, built with it. */
export async function webVersion(): Promise<string> {
  const res = await fetch("/version");
  if (!res.ok) throw new Error(`${res.status}: ${res.statusText}`);
  return ((await res.json()) as { version: string }).version;
}
