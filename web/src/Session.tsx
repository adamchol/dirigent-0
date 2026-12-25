// A session's log, live through chlive as the client's user, as a conversation; and what that
// user writes into it: messages, and interrupting the running turn. Its owner also says who else
// may read it (`Viewers`, in the top bar).

import { useEffect, useMemo, useRef, useState } from "react";
import { AttachmentSession, useUploads } from "./Attachments.tsx";
import type { Attachment, Queued, QueueChange } from "./events.ts";
import { Queue } from "./Queue.tsx";
import { command, modifier } from "./keys.ts";
import { priorMeter, PRIOR_USAGE_QUERY } from "./usage.ts";
import { UsagePanel } from "./UsagePanel.tsx";
import type { LiveClient } from "@chlive/client";
import { useLiveQuery } from "@chlive/client/react";
import { AnimatePresence, motion } from "motion/react";
import { DraftEditor, useDraft } from "./Draft.tsx";
import { ModelForm } from "./ModelPicker.tsx";
import { EnvironmentForm } from "./Workers.tsx";
import { ArrowUpIcon, BoxIcon, ChevronDownIcon, CpuIcon, EyeIcon, LockIcon, MessageSquareDashedIcon, SquareIcon, UnlinkIcon, UsersIcon, XIcon } from "lucide-react";
import { toast } from "sonner";

import { Alert, AlertAction, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Empty, EmptyDescription, EmptyHeader, EmptyMedia, EmptyTitle } from "@/components/ui/empty";
import { InputGroup, InputGroupAddon, InputGroupButton, InputGroupInput } from "@/components/ui/input-group";
import {
  MessageScroller,
  MessageScrollerButton,
  MessageScrollerContent,
  MessageScrollerProvider,
  MessageScrollerTop,
  MessageScrollerViewport,
} from "@/components/ui/message-scroller";
import { Popover, PopoverContent, PopoverDescription, PopoverHeader, PopoverTitle, PopoverTrigger } from "@/components/ui/popover";
import { Skeleton } from "@/components/ui/skeleton";
import * as api from "./api.ts";
import type { SessionInfo } from "./api.ts";
import {
  attached,
  ATTACHED_QUERY,
  attachedBefore,
  callStart,
  DELTAS_QUERY,
  EARLIER_QUERY,
  LOG_QUERY,
  INPUT_QUERY,
  type InputRow,
  pendingInputs,
  logStart,
  TURN_ENDS_QUERY,
  startup,
  streamed,
  timeline,
  type DeltaRow,
  type EventRow,
  type Shown,
} from "./events.ts";
import { linked } from "./Link.tsx";
import { useTitles } from "./Rename.tsx";
import { ProvideDialog, type Request } from "./Secrets.tsx";
import { Progress, Timeline } from "./Timeline.tsx";

/** Live diagnostics for the About dialog. */
export interface LiveStatus {
  /** chlive's for its log: `live`, `loading`, `error`, … */
  log: string;
  error?: string;
  /** Its player's version and where it runs, as it said attaching. */
  version?: string;
  environment?: string;
}

/** A row of the log, as chlive gives it. */
type Row = EventRow & Record<string, unknown>;

export function Session(props: {
  id: string;
  client: LiveClient;
  who: api.Who;
  /** The session as control shows it to the user; none, it's none of theirs (once `listed`). */
  info?: SessionInfo;
  /** Whether control's list came. */
  listed: boolean;
  /** Look as another user (`declared` auth only). */
  become?: (user: string) => void;
  report: (status: LiveStatus) => void;
  /** The user, and the ChatGPT plan they linked; and how they link it again. */
  me: api.Me | null;
  connect: () => void;
  changed: () => void;
  /** How much of the log the chat shows (the user's setting). */
  shown: Shown;
}) {
  // only its owner writes to it; chlive shows anyone else without access an empty log
  const owner = props.info?.role === "owner";
  // the latest turns, live, and pages of earlier ones as the chat's scrolled up to them: a long
  // log is neither read nor shown whole
  const params = { session: props.id };
  const ends = useLiveQuery<{ offset: string | number }>(TURN_ENDS_QUERY, { params });
  // where the turns had ended as it opened, as chlive has it now (a cached list can be far behind):
  // the pages start after them, and a turn ending since doesn't move them
  const [opened, setOpened] = useState<number[] | null>(null);
  if (opened === null && (ends.status === "live" || ends.status === "error")) setOpened(ends.rows.map((r) => Number(r.offset)));
  const from = opened && logStart(opened, 0);
  const [pages, setPages] = useState(0);
  const top = opened ? logStart(opened, pages) : 0;
  const latest = useLiveQuery<Row>(LOG_QUERY, { params: { ...params, from: from ?? 0 }, enabled: from !== null });
  const earlier = useLiveQuery<Row>(EARLIER_QUERY, { params: { ...params, from: top, to: from ?? 0 }, enabled: pages > 0 });
  // the pages shown, while more of them load
  const shownEarlier = useRef<Row[]>([]);
  if (earlier.status === "live" || earlier.status === "cached") shownEarlier.current = earlier.rows;
  const earlierRows = shownEarlier.current;
  const loadingEarlier = pages > 0 && earlier.status === "loading";
  const more = () => {
    if (!loadingEarlier && earlier.status !== "error") setPages((n) => n + 1);
  };
  const log = { ...latest, status: from === null ? "loading" : latest.status };
  const rows = useMemo(() => (earlierRows.length ? [...earlierRows, ...latest.rows] : latest.rows), [earlierRows, latest.rows]);

  const [usageOpen, setUsageOpen] = useState(false);
  const attaches = useLiveQuery<Row>(ATTACHED_QUERY, { params });
  const boundary = top > 0 || loadingEarlier ? Number(rows[0]?.offset ?? top) : 0;
  const prior = useLiveQuery<Row>(PRIOR_USAGE_QUERY, {
    params: { ...params, to: boundary }, enabled: usageOpen && boundary > 0,
  });
  const complete = !boundary || (usageOpen && prior.status === "live");
  const prefix = useMemo(() => boundary ? priorMeter(complete ? prior.rows : attaches.rows.filter(r => Number(r.offset) < boundary)) : undefined,
    [boundary, complete, prior.rows, attaches.rows]);
  // A queued message may be taken many pages after it was written.
  const older = useLiveQuery<Row>("select session_id, offset, partition, ts, id, author, kind, data from session_events where session_id = {session:UUID} and kind in ('queued_message','queue_change','queue_applied','turn_started','steered') and offset < {to:UInt64} order by offset",
    { params: { ...params, to: boundary }, enabled: boundary > 0 });
  const { items, queue, openTurn, compactingSince, meter } = useMemo(() => timeline(rows, props.shown, prefix, boundary ? older.rows : undefined), [rows, props.shown, prefix, boundary, older.rows]);
  // the user's own messages, shown before chlive has them
  const sending = useMemo(() => new Set([...(log.pending ?? [])].map((r) => r.id)), [log.pending]);
  // the reply being written: the running model call's deltas, while a turn is open
  const after = useMemo(() => callStart(rows), [rows]);
  const streaming = openTurn !== undefined && compactingSince === undefined;
  const deltas = useLiveQuery<DeltaRow & Record<string, unknown>>(DELTAS_QUERY, {
    params: { session: props.id, after },
    enabled: streaming,
  });
  const writing = useMemo(() => (streaming ? streamed(deltas.rows) : []), [deltas.rows, streaming]);

  // what it waits on before its turn: its machine, its workspace, the turn's start; its player
  // may have attached before the turns shown
  const git = props.info?.spec.source?.git;
  const holder = props.info?.player ? props.info.epoch : null;
  const before = useMemo(() => attachedBefore(attaches.rows, holder, top), [attaches.rows, holder, top]);
  const inferred = useMemo(
    () => (attaches.status === "loading" ? null : startup(rows, holder, git ? api.repo(git.url) : undefined, before)),
    [attaches.status, rows, holder, git, before],
  );
  const stage = props.info?.startup;
  const { label, failure } = api.startupStatus(stage);
  const waiting = failure ? null : label ? { phase: stage, label, since: undefined }
    : stage === "ready" && inferred?.phase !== "turn" ? null : inferred;
  async function retryStartup() {
    try {
      await api.start(props.who, props.id);
      props.changed();
    } catch (e) { toast.error("Not started", { description: (e as Error).message }); }
  }
  // since when: when the log says, or, earlier, when it was seen here (the log doesn't say for
  // the machine, and a log's time can be off)
  const seen = useRef<{ key: string; at: number } | null>(null);
  const key = waiting ? `${holder}/${waiting.phase}` : "";
  if (waiting && seen.current?.key !== key) seen.current = { key, at: Date.now() };
  const since = waiting ? Math.min(waiting.since ?? Infinity, seen.current!.at) : undefined;

  const player = useMemo(() => attached(attaches.rows, holder), [attaches.rows, holder]);
  const { version, environment } = player ?? {};

  const { report } = props;
  const running = openTurn !== undefined;
  const inputs = useLiveQuery<InputRow & Record<string, unknown>>(INPUT_QUERY);
  const oldest = useMemo(() => pendingInputs(inputs.rows).get(props.id), [inputs.rows, props.id]);
  useEffect(() => {
    report({ log: log.status, error: log.error?.message, version, environment });
  }, [report, log.status, log.error?.message, version, environment]);

  // what's there when the log first comes in isn't animated in
  const first = useRef<Set<string> | null>(null);
  if (first.current === null && log.status !== "loading") first.current = new Set(items.map((i) => i.key));
  // nor is a reply that was being written: it's there already
  const wasWriting = useRef(false);
  if (wasWriting.current) for (const i of items) first.current?.add(i.key);
  wasWriting.current = writing.length > 0;
  // nor are earlier turns, coming in above
  const lastEarlier = useRef(earlierRows);
  if (lastEarlier.current !== earlierRows) for (const i of items) first.current?.add(i.key);
  lastEarlier.current = earlierRows;

  async function write(kind: string, data: unknown) {
    try {
      await props.client.insert("session_events", {
        session_id: props.id,
        id: crypto.randomUUID(),
        kind,
        data: JSON.stringify(data),
      });
      return true;
    } catch (e) {
      toast.error("Not sent", { description: (e as Error).message });
      return false;
    }
  }

  // a message is for a turn: an idle session is started for it, as a dirigent's send_message does
  async function send(text: string, attachments: Attachment[], queued: boolean) {
    return submitInput(queued ? "queued_message" : "user_message", { text, ...(attachments.length ? { attachments } : {}) });
  }

  async function submitInput(kind: string, data: unknown) {
    if (!(await write(kind, data))) return false;
    if (props.info?.player) return true;
    try {
      await api.start(props.who, props.id);
    } catch (e) {
      toast.error("Not started", { description: (e as Error).message });
    }
    return true;
  }

  // a dirigent's request for a secret: provided through control, then answered in the log
  const [providing, setProviding] = useState<Request | null>(null);
  const titles = useTitles();
  const answered = (r: Request, provided: boolean) =>
    submitInput("secret_answered", { session: r.session, name: r.name, provided, call: r.key });
  const answer = (r: Request, provided: boolean) => {
    if (r.session !== props.id && props.info?.spec.part !== "dirigent") return;
    if (provided) setProviding(r);
    else void answered(r, false);
  };

  return (
    <div className="flex h-full min-h-0 min-w-0 flex-col">
      <AnimatePresence initial={false}>
        {props.info && !owner && (
          <motion.div initial={{ height: 0, opacity: 0 }} animate={{ height: "auto", opacity: 1 }} exit={{ height: 0, opacity: 0 }}>
            <div className="mx-auto w-full max-w-[1020px] md:pl-32 px-6 pt-5">
              <Alert className="border-0 bg-panel">
                <EyeIcon />
                <AlertTitle>Viewing {props.info.owner}'s session</AlertTitle>
                <AlertDescription>Only its owner writes to it, starts and stops it.</AlertDescription>
                {props.become && (
                  <AlertAction>
                    <Button size="sm" variant="secondary" onClick={() => props.become!(props.info!.owner)}>
                      Look as {props.info.owner}
                    </Button>
                  </AlertAction>
                )}
              </Alert>
            </div>
          </motion.div>
        )}
      </AnimatePresence>
      {owner && props.info && api.provider(props.info) === "chatgpt" && props.me && !linked(props.me) && (
        <div className="mx-auto w-full max-w-[1020px] md:pl-32 px-6 pt-5">
          <Alert variant="destructive" className="border-0 bg-panel">
            <UnlinkIcon />
            <AlertTitle>{props.me.chatgpt ? "The ChatGPT link is broken" : "No ChatGPT plan is linked"}</AlertTitle>
            <AlertDescription>
              {props.me.chatgpt?.broken ?? "This session runs on your ChatGPT plan."} Its turns fail until it's linked again.
            </AlertDescription>
            <AlertAction>
              <Button size="sm" variant="secondary" onClick={props.connect}>
                Reconnect
              </Button>
            </AlertAction>
          </Alert>
        </div>
      )}

      {!props.info && props.listed && (
        <div className="mx-auto w-full max-w-[1020px] md:pl-32 px-6 pt-5">
          <Alert variant="destructive" className="border-0 bg-panel">
            <LockIcon />
            <AlertTitle>No access</AlertTitle>
            <AlertDescription>{props.who.user} may not read this session.</AlertDescription>
          </Alert>
        </div>
      )}

      <AttachmentSession.Provider key={`${props.id}:${props.who.user}`} value={{ id: props.id, who: props.who }}>
      <MessageScrollerProvider key={props.id}>
        <MessageScroller className="flex-1">
          <MessageScrollerViewport>
            <MessageScrollerContent className="mx-auto w-full max-w-[1020px] md:pl-32 gap-5 px-6 py-6">
              {log.status === "loading" && !label && !failure ? (
                <Loading />
              ) : log.status === "error" ? (
                <Alert variant="destructive" className="border-0 bg-panel">
                  <LockIcon />
                  <AlertTitle>No log</AlertTitle>
                  <AlertDescription>{log.error?.message}</AlertDescription>
                </Alert>
              ) : items.length === 0 && !label && !failure ? (
                <Empty className="my-auto">
                  <EmptyHeader>
                    <EmptyMedia variant="icon" className="bg-panel">
                      <MessageSquareDashedIcon />
                    </EmptyMedia>
                    <EmptyTitle className="text-strong">Nothing yet</EmptyTitle>
                    <EmptyDescription>
                      {owner ? "Say what to do: the session's player takes it as its first turn." : "The log is empty."}
                    </EmptyDescription>
                  </EmptyHeader>
                </Empty>
              ) : (
                <>
                  {top > 0 && (
                    <MessageScrollerTop more={more} shown={earlierRows} className="text-center text-xs text-muted-foreground">
                      {earlier.status === "error" ? `Earlier turns didn't load: ${earlier.error?.message}` : "Earlier turns…"}
                    </MessageScrollerTop>
                  )}
                  <Timeline
                    items={items}
                    running={running}
                    compactingSince={compactingSince}
                    sending={sending}
                    me={props.who.user}
                    first={first.current ?? new Set()}
                    streaming={writing}
                    answer={owner && !props.info?.archived ? answer : undefined}
                    reply={owner && !props.info?.archived ? (call, text) => submitInput("question_answered", { call, text }) : undefined}
                  />
                </>
              )}
              {waiting && (label || (log.status !== "loading" && log.status !== "error")) && <Progress label={waiting.label} since={since} />}
              {failure && <Alert variant="destructive" className="border-0 bg-panel">
                <AlertTitle>Session couldn't start</AlertTitle>
                <AlertDescription>{failure} Queued messages are kept.</AlertDescription>
                {owner && !props.info?.player && <AlertAction>
                  <Button size="sm" variant="secondary" onClick={retryStartup}>Retry</Button>
                </AlertAction>}
              </Alert>}
            </MessageScrollerContent>
          </MessageScrollerViewport>
          <MessageScrollerButton aria-label="Scroll to end" />
        </MessageScroller>
      </MessageScrollerProvider>

      {oldest !== undefined && oldest < top && (
        <Button id="earlier-requests" size="sm" variant="ghost" onClick={more} disabled={loadingEarlier}>Load earlier input requests</Button>
      )}
      <Composer
        who={props.who}
        info={props.info}
        me={props.me}
        connect={props.connect}
        changed={props.changed}
        closed={!owner ? "Only the session's owner writes to it" : props.info?.archived ? "Archived: unarchive it to write to it" : null}
        running={running}
        usage={<UsagePanel meter={meter} running={running} open={usageOpen} onOpenChange={setUsageOpen}
          pending={complete ? undefined : prior.status === "error" ? "Earlier usage unavailable" : "Loading earlier calls…"} />}
        send={send}
        queue={queue}
        change={data => write("queue_change", data)}
        interrupt={() => openTurn && write("user_interrupt", { turn: openTurn })}
      />
      </AttachmentSession.Provider>
      <ProvideDialog
        request={providing}
        title={providing ? (titles.get(providing.session)?.title ?? `session ${providing.session.slice(0, 8)}`) : ""}
        who={props.who}
        provided={(r) => answered(r, true)}
        close={() => setProviding(null)}
      />
    </div>
  );
}

function Loading() {
  return (
    <div className="flex flex-col gap-5">
      <div className="flex flex-col gap-1.5">
        <Skeleton className="h-3 w-20 bg-panel" />
        <Skeleton className="h-10 w-full bg-panel" />
      </div>
      <Skeleton className="h-3 w-1/3 bg-panel" />
      <Skeleton className="h-3 w-2/5 bg-panel" />
      <div className="flex flex-col gap-2">
        <Skeleton className="h-4 w-4/5 bg-panel" />
        <Skeleton className="h-4 w-3/5 bg-panel" />
      </div>
    </div>
  );
}

/** The message box; `closed`, why it takes none. */
function Composer(props: {
  who: api.Who; info?: SessionInfo; closed: string | null; running: boolean;
  usage: React.ReactNode;
  me: api.Me | null; connect: () => void; changed: () => void;
  send: (text: string, attachments: Attachment[], queued: boolean) => Promise<boolean>; interrupt: () => void;
  queue: Queued[]; change: (data: QueueChange) => Promise<boolean>;
}) {
  const [picker, setPicker] = useState<"model" | "machine" | null>(null);
  const draft = useDraft(props.who, props.closed ? undefined : props.info?.id);
  const uploads = useUploads(props.closed !== null);
  const disabled = props.closed !== null || uploads.busy || (!draft.text.trim() && !uploads.attached);
  if (!props.info) return null;
  if (props.closed) return <><Queue messages={props.queue} running={props.running} /><div className="flex items-center justify-center gap-2 p-4 text-muted-foreground">{props.closed}{props.usage}</div></>;
  const { spec, execution } = props.info;
  const machine = props.info.recovering ? "Resuming" : execution?.runtime === "native" ? "Native" : execution ? "Container" : spec.resources ? `${spec.resources.cpu} vCPU` : "Machine";
  const popup = "w-[min(22rem,calc(100vw-1.5rem))] max-h-(--available-height) overflow-y-auto overscroll-contain rounded-xl p-4 shadow-xl";

  async function submit(e: React.SyntheticEvent, queued = false) {
    e.preventDefault();
    if (disabled) return;
    if (await uploads.send(refs => props.send(draft.text.trim(), refs, queued))) draft.change("");
  }

  return (
    <div {...uploads.handlers} className="mx-auto w-full max-w-[1020px] shrink-0 px-2 pb-[max(0.5rem,env(safe-area-inset-bottom))] md:px-6 md:pb-5 md:pl-32">
      <div className="rounded-2xl border bg-card p-2 shadow-sm transition-colors focus-within:border-muted-foreground/50 md:p-2.5">
        <Queue messages={props.queue} running={props.running} change={props.change} />
        {uploads.previews}
        <div className="px-1.5 pt-1"><DraftEditor text={draft.text} change={draft.change} running={props.running} busy={uploads.busy} submit={e => submit(e, props.running && command(e))} /></div>
        {draft.warning && <p role="status" className="px-2 py-1 text-xs text-destructive">{draft.warning}</p>}
        <div className="flex items-center gap-1 text-xs text-muted-foreground max-md:flex-wrap">
          <Popover open={picker === "model"} onOpenChange={open => setPicker(open ? "model" : null)}>
            <PopoverTrigger id="model" aria-label="Change model" title={api.settingsLine(api.settingsOf(props.info))}
              className="flex min-w-0 items-center gap-1.5 rounded-md px-2 py-2 hover:bg-accent hover:text-strong aria-expanded:bg-accent max-md:flex-1">
              <BoxIcon className="size-3.5 shrink-0" />
              <span className="truncate">{spec.model}{spec.effort && <span className="hidden sm:inline"> · {spec.effort}</span>}</span>
              <ChevronDownIcon className="size-3 shrink-0" />
            </PopoverTrigger>
            <PopoverContent side="top" align="start" sideOffset={8} className={popup}>
              <ModelForm info={props.info} who={props.who} me={props.me} connect={props.connect} changed={props.changed} close={() => setPicker(null)} />
            </PopoverContent>
          </Popover>
          <Popover open={picker === "machine"} onOpenChange={open => setPicker(open ? "machine" : null)}>
            <PopoverTrigger id="machine" aria-label="Change machine" title={machine}
              className="flex max-w-36 shrink-0 items-center gap-1.5 rounded-md px-2 py-2 enabled:hover:bg-accent enabled:hover:text-strong aria-expanded:bg-accent">
              <CpuIcon className="size-3.5 shrink-0" />
              <span className="hidden truncate sm:inline">{machine}</span>
              <ChevronDownIcon className="size-3" />
            </PopoverTrigger>
            <PopoverContent side="top" align="start" sideOffset={8} className={popup}>
              <EnvironmentForm info={props.info} who={props.who} changed={props.changed} close={() => setPicker(null)} />
            </PopoverContent>
          </Popover>
          <span className="hidden flex-1 md:block" />
          {props.usage}
          {uploads.button}
          {props.running && (draft.text.trim() || uploads.attached) && (
            <div className="flex shrink-0 items-center gap-1.5 max-md:order-last max-md:w-full max-md:justify-end max-md:border-t max-md:pt-1.5 md:mr-1">
              <Button type="button" variant="outline" size="sm" disabled={disabled} onClick={e => submit(e, true)} title={`New turn after this one (${modifier}Enter)`}>
                Queue <kbd className="hidden opacity-65 md:inline">{modifier}↵</kbd>
              </Button>
              <Button type="button" size="sm" disabled={disabled} onClick={e => submit(e)} title="Guide this turn (Enter)">
                Steer <kbd className="hidden opacity-65 md:inline">↵</kbd>
              </Button>
            </div>
          )}
          {props.running ? (
            <Button key="stop" id="interrupt" type="button" onClick={props.interrupt} aria-label="Stop" title={`Interrupt this turn (${modifier}.)`} size="icon-sm" className="size-8 rounded-full">
              <SquareIcon className="size-3 fill-current" />
            </Button>
          ) : (
            <Button key="send" type="button" onClick={e => submit(e)} aria-label="Send" title="Send (Enter)" size="icon-sm" className="size-8 rounded-full" disabled={disabled}><ArrowUpIcon /></Button>
          )}
        </div>
      </div>
    </div>
  );
}

/** The session's viewers, which its owner adds and removes. */
export function Viewers(props: { info: SessionInfo; who: api.Who; changed: () => void }) {
  const [draft, setDraft] = useState("");
  const act = async (f: () => Promise<void>) => {
    try {
      await f();
    } catch (e) {
      toast.error("Viewers not changed", { description: (e as Error).message });
    }
    props.changed();
  };
  function add(e: React.FormEvent) {
    e.preventDefault();
    const viewer = draft.trim();
    if (!viewer) return;
    setDraft("");
    act(() => api.addViewer(props.who, props.info.id, viewer));
  }
  const n = props.info.viewers.length;
  return (
    <Popover>
      <PopoverTrigger render={<Button id="viewers" variant="ghost" size="sm" className="h-7 gap-1.5 px-2 text-muted-foreground" />}>
        <UsersIcon />
        {n > 0 && <span className="tabular-nums">{n}</span>}
        <span className="sr-only">Viewers</span>
      </PopoverTrigger>
      <PopoverContent align="end" className="w-80">
        <PopoverHeader>
          <PopoverTitle>Viewers</PopoverTitle>
          <PopoverDescription>They read the session; only you write to it.</PopoverDescription>
        </PopoverHeader>
        <div className="flex flex-wrap gap-1.5">
          <AnimatePresence initial={false}>
            {props.info.viewers.map((v) => (
              <motion.span key={v} layout initial={{ opacity: 0, scale: 0.8 }} animate={{ opacity: 1, scale: 1 }} exit={{ opacity: 0, scale: 0.8 }}>
                <Badge variant="secondary" className="gap-1 pr-1">
                  {v}
                  <button
                    type="button"
                    className="rounded-full p-0.5 hover:bg-foreground/10"
                    onClick={() => act(() => api.removeViewer(props.who, props.info.id, v))}
                  >
                    <XIcon className="size-3" />
                    <span className="sr-only">Remove {v}</span>
                  </button>
                </Badge>
              </motion.span>
            ))}
          </AnimatePresence>
          {n === 0 && <span className="text-sm text-muted-foreground">No one else.</span>}
        </div>
        <form onSubmit={add}>
          <InputGroup>
            <InputGroupInput placeholder="user:someone@example.com" value={draft} onChange={(e) => setDraft(e.target.value)} spellCheck={false} />
            <InputGroupAddon align="inline-end">
              <InputGroupButton type="submit" disabled={!draft.trim()}>
                Add
              </InputGroupButton>
            </InputGroupAddon>
          </InputGroup>
        </form>
      </PopoverContent>
    </Popover>
  );
}
