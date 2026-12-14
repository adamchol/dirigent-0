// A session's timeline (events.ts) as a conversation: the user's messages as bubbles, the model's
// text as Markdown, its thinking and tool calls as a trace, turns and the player's doings as
// markers. Entries arriving after the first render come in with a short animation.

import { memo, useEffect, useMemo, useRef, useState } from "react";
import { AnimatePresence, motion, useReducedMotion } from "motion/react";
import { changes, summarize, type Step, type ToolStep } from "./changes.ts";
import {
  BanIcon,
  BrainIcon,
  CameraIcon,
  CheckIcon,
  ClockIcon,
  FolderGitIcon,
  HistoryIcon,
  ImportIcon,
  InfoIcon,
  KeyRoundIcon,
  LayersIcon,
  MinimizeIcon,
  PlugIcon,
  RefreshCwIcon,
  TriangleAlertIcon,
  UnplugIcon,
  XIcon,
} from "lucide-react";

import { Bubble, BubbleContent } from "@/components/ui/bubble";
import { Button } from "@/components/ui/button";
import { Marker, MarkerContent, MarkerIcon } from "@/components/ui/marker";
import { Message, MessageContent, MessageHeader } from "@/components/ui/message";
import { MessageScrollerItem } from "@/components/ui/message-scroller";
import { Spinner } from "@/components/ui/spinner";
import {
  Trace,
  TraceCollapsible,
  TraceCollapsibleContent,
  TraceCollapsibleTrigger,
  TraceDescription,
  TraceIcon,
  TraceLine,
  TraceTitle,
} from "@/components/ui/trace";
import type { Item, Streamed, Tone } from "./events.ts";
import type { Totals } from "./usage.ts";
import { TurnUsage } from "./UsagePanel.tsx";
import type { Request } from "./Secrets.tsx";
import { Questions, type Reply } from "./Questions.tsx";
import { Markdown } from "./Markdown.tsx";
import { describe, ToolDetail } from "./Tools.tsx";
import { Gallery } from "./Attachments.tsx";

/** What the timeline shows, its model's thinking and tool calls in a row together. */
type Block = Exclude<Item, Step> | { t: "steps"; key: string; steps: Step[] };

function blocks(items: readonly Item[]): Block[] {
  const out: Block[] = [];
  for (const item of items) {
    if (item.t === "question" && (item.answered || (!item.requestId && !item.result?.isError))) continue;
    if (item.t === "thinking" || item.t === "tool") {
      const last = out[out.length - 1];
      if (last?.t === "steps") last.steps.push(item);
      else out.push({ t: "steps", key: item.key, steps: [item] });
    } else out.push(item);
  }
  return out;
}

const ARRIVE = { opacity: 0, y: 6 };
const SETTLED = { opacity: 1, y: 0 };
const EASE = [0.23, 1, 0.32, 1] as const;

export function Timeline(props: {
  items: readonly Item[];
  /** The turn running, if one is. */
  running: boolean;
  compactingSince?: number;
  /** The user's own messages chlive doesn't have yet. */
  sending: ReadonlySet<string>;
  /** Who looks: their messages aren't labelled. */
  me: string;
  /** Keys shown at first: these don't animate in. */
  first: ReadonlySet<string>;
  /** The reply being written, as its deltas have it so far. */
  streaming: readonly Streamed[];
  /** Answer a dirigent's request for a secret: its owner's only. */
  answer?: (request: Request, provided: boolean) => void;
  reply?: Reply;
}) {
  const reduce = useReducedMotion();
  const list = useMemo(() => blocks(props.items), [props.items]);
  const last = list[list.length - 1];
  // the model's working when the turn's last shown thing isn't still running
  const thinking =
    props.running &&
    props.streaming.length === 0 &&
    !(last?.t === "steps" && last.steps.some((s) => s.t === "tool" && !s.result));
  return (
    <>
      {list.map((block, i) => (
        <MessageScrollerItem key={block.key}>
          <motion.div
            className="relative"
            initial={reduce || props.first.has(block.key) ? false : ARRIVE}
            animate={SETTLED}
            transition={{ duration: 0.2, ease: EASE }}
          >
            {(block.t === "text" || block.t === "steps" || block.t === "question" || block.t === "request") &&
              (!i || !["steps", "text", "question", "request"].includes(list[i - 1]!.t)) && (
                <span className="absolute top-0.5 right-full mr-6 hidden text-sm text-subtle md:block">Dirigent</span>
              )}
            <Entry block={block} running={props.running} sending={props.sending} me={props.me} answer={props.answer} reply={props.reply} />
          </motion.div>
        </MessageScrollerItem>
      ))}
      {props.streaming.length > 0 && (
        <MessageScrollerItem key="streaming">
          <motion.div initial={reduce ? false : ARRIVE} animate={SETTLED} transition={{ duration: 0.16, ease: EASE }}>
            <Writing blocks={props.streaming} />
          </motion.div>
        </MessageScrollerItem>
      )}
      {props.compactingSince !== undefined ? (
        <Progress label="Compacting context…" since={props.compactingSince} />
      ) : thinking && <Progress label="Working…" />}
    </>
  );
}

export function Progress(props: { label: string; since?: number }) {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    if (props.since === undefined) return;
    setNow(Date.now());
    const tick = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(tick);
  }, [props.since]);
  const secs = props.since === undefined ? undefined : Math.max(0, Math.floor((now - props.since) / 1000));
  return (
    <MessageScrollerItem>
      <motion.div initial={{ opacity: 0 }} animate={{ opacity: 1 }} transition={{ delay: 0.15 }}>
        <Trace>
          <TraceLine status="running">
            <TraceIcon>
              <Spinner />
            </TraceIcon>
            <TraceTitle>{props.label}</TraceTitle>
            {secs !== undefined && (
              <TraceDescription className="tabular-nums">
                {Math.floor(secs / 60)}:{String(secs % 60).padStart(2, "0")}
              </TraceDescription>
            )}
          </TraceLine>
        </Trace>
      </motion.div>
    </MessageScrollerItem>
  );
}

/** The reply being written: its text as it comes, its thinking's latest lines, the tool calls it
 * forms; replaced by the reply once it's whole. */
function Writing({ blocks }: { blocks: readonly Streamed[] }) {
  // its thinking and tool calls in a row together, as the timeline's steps
  const groups: Streamed[][] = [];
  for (const b of blocks) {
    const last = groups[groups.length - 1];
    if (last && b.t !== "text" && last[0]!.t !== "text") last.push(b);
    else groups.push([b]);
  }
  return (
    <div className="flex flex-col gap-6">
      {groups.map((group) =>
        group[0]!.t === "text" ? (
          <Message key={group[0]!.key}>
            <MessageContent>
              <Bubble variant="ghost" className="w-full">
                <BubbleContent className="w-full">
                  <Markdown text={group[0]!.text} />
                </BubbleContent>
              </Bubble>
            </MessageContent>
          </Message>
        ) : (
          <Trace key={group[0]!.key}>
            {group.length > 2 && (
              <TraceLine>
                <TraceIcon><LayersIcon /></TraceIcon>
                <TraceTitle>{group.length - 2} earlier {group.length === 3 ? "step" : "steps"}</TraceTitle>
              </TraceLine>
            )}
            {group.slice(-2).map((b) =>
              b.t === "thinking" ? (
                <TraceCollapsible key={b.key} defaultOpen>
                  <TraceCollapsibleTrigger>
                    <TraceLine status="running">
                      <TraceIcon>
                        <BrainIcon />
                      </TraceIcon>
                      <TraceTitle>Thinking</TraceTitle>
                    </TraceLine>
                  </TraceCollapsibleTrigger>
                  <TraceCollapsibleContent>
                    {/* its latest lines, the earlier fading out above */}
                    <div className="flex max-h-32 flex-col-reverse overflow-hidden mask-t-from-60%">
                      <p className="text-sm whitespace-pre-wrap">{b.text}</p>
                    </div>
                  </TraceCollapsibleContent>
                </TraceCollapsible>
              ) : b.t === "tool" ? (
                <TraceLine key={b.key} status="running">
                  <TraceIcon>
                    <Spinner />
                  </TraceIcon>
                  <TraceTitle>{describe(b.name, b.input, true).title}</TraceTitle>
                </TraceLine>
              ) : null,
            )}
          </Trace>
        ),
      )}
    </div>
  );
}

function Entry(props: {
  block: Block;
  running: boolean;
  sending: ReadonlySet<string>;
  me: string;
  answer?: (request: Request, provided: boolean) => void;
  reply?: Reply;
}) {
  const b = props.block;
  switch (b.t) {
    case "shared":
      return <Gallery files={b.attachments} />;
    case "user": {
      const sending = props.sending.has(b.key);
      return (
        <Message>
          <MessageContent className="ml-auto w-fit max-w-[94%] gap-1.5 rounded-2xl rounded-br-md border border-primary/15 bg-primary/10 px-4 py-3 md:max-w-[85%]">
            <MessageHeader className="gap-1.5 px-0 font-normal text-dim">
              <span className="text-sm text-subtle">{b.via ? (
                <span>
                  Dirigent{" "}
                  <a className="font-mono underline-offset-3 hover:underline" href={`#${b.via}`}>
                    {b.via.slice(0, 8)}
                  </a>
                </span>
              ) : b.author.startsWith("import:") ? (
                "Imported"
              ) : b.author === props.me ? (
                "You"
              ) : (
                b.author.replace(/^user:/, "")
              )}</span>
              <span>·</span>
              {sending ? (
                <span className="flex items-center gap-1">
                  <Spinner className="size-3" /> Sending
                </span>
              ) : b.queued ? (
                <span className="flex items-center gap-1">
                  <ClockIcon className="size-3" /> Queued · {time(b.ts)}
                </span>
              ) : (
                time(b.ts)
              )}
            </MessageHeader>
            <Gallery files={b.attachments} />
            {b.text && <div className="min-w-0 wrap-anywhere text-strong [&_p]:whitespace-pre-wrap"><Markdown text={b.text} /></div>}
          </MessageContent>
        </Message>
      );
    }
    case "update":
      return (
        <Message>
          <MessageContent>
            <MessageHeader className="gap-1">
              <HistoryIcon className="size-3.5" />
              Session
              <a className="font-mono underline-offset-3 hover:underline" href={`#${b.session}`}>
                {b.session.slice(0, 8)}
              </a>
              · {b.what}
              {b.queued && <span className="text-muted-foreground/70"> · queued</span>}
            </MessageHeader>
            {b.reply && (
              <Bubble variant="tinted">
                <BubbleContent>
                  <Markdown text={b.reply} />
                </BubbleContent>
              </Bubble>
            )}
          </MessageContent>
        </Message>
      );
    case "text":
      return (
        <Message>
          <MessageContent>
            <Bubble variant="ghost" className="w-full">
              <BubbleContent className="w-full">
                <Markdown text={b.text} />
              </BubbleContent>
            </Bubble>
          </MessageContent>
        </Message>
      );
    case "steps":
      return <Activity steps={b.steps} running={props.running} />;
    case "turn":
      return <TurnMarker reason={b.reason} interrupted={b.interrupted} usage={b.usage} />;
    case "question":
      return <Questions item={b} reply={props.reply} />;
    case "request":
      return <SecretRequest request={b} answer={props.answer} />;
    case "note":
      return <Note kind={b.kind} tone={b.tone} text={b.text} detail={b.detail} markdown={b.markdown} />;
  }
}

// Keep the full history behind one disclosure, but never bury work that's still running.
// Sample bursts instead of animating every intermediate state or delaying actual work.
function usePacedSteps(live: Step[], immediate: boolean) {
  const [snapshot, setSnapshot] = useState(live);
  const latest = useRef(live);
  useEffect(() => { latest.current = live; }, [live]);
  const pending = live !== snapshot;
  useEffect(() => {
    if (!pending) return;
    if (immediate) { setSnapshot(latest.current); return; }
    const timer = window.setTimeout(() => setSnapshot(latest.current), 360);
    return () => clearTimeout(timer);
  }, [pending, immediate, snapshot]);
  return immediate ? live : snapshot;
}

const Activity = memo(function Activity({ steps: live, running }: { steps: Step[]; running: boolean }) {
  const [open, setOpen] = useState(false);
  const reduce = useReducedMotion();
  const steps = usePacedSteps(live, !running || open || !!reduce);
  const { calls, active, files, failed, latest } = summarize(steps, running);
  const stacked = steps.length > 2;
  const visible = !stacked ? steps : open ? [] : [...(latest ? [latest] : []), ...active.slice(0, 2)];
  const slide = {
    initial: reduce ? false as const : { opacity: 0, height: 0, y: 4 },
    animate: { opacity: 1, height: "auto", y: 0 },
    exit: reduce ? undefined : { opacity: 0, height: 0, y: -4 },
    transition: { duration: reduce ? 0 : 0.24, ease: EASE },
  };
  return (
    <Trace>
      <AnimatePresence initial={false}>
        {stacked && (
          <motion.div key="history" className="min-w-0 overflow-hidden" {...slide}>
            <TraceCollapsible open={open} onOpenChange={setOpen}>
              <TraceCollapsibleTrigger title="Activity, newest first">
                <TraceLine className="flex-1 flex-wrap gap-y-0">
                  <TraceIcon><LayersIcon /></TraceIcon>
                  <TraceTitle className="shrink-0 font-medium tabular-nums">
                    {calls ? `${calls} tool call${calls === 1 ? "" : "s"}` : `${steps.length} thoughts`}
                  </TraceTitle>
                  {files > 0 && (
                    <span className={`text-dim ${failed || active.length ? "max-sm:sr-only" : ""}`}>
                      · {files} {files === 1 ? "file" : "files"} changed
                    </span>
                  )}
                  {failed > 0 && <TraceDescription className="text-destructive">{failed} failed</TraceDescription>}
                  {active.length > 0 && <TraceDescription className="ml-auto text-primary-text">{active.length} running</TraceDescription>}
                </TraceLine>
              </TraceCollapsibleTrigger>
              <TraceCollapsibleContent className="max-h-[min(40dvh,22rem)] overflow-y-auto overscroll-contain pl-2">
                <History steps={steps} running={running} />
              </TraceCollapsibleContent>
            </TraceCollapsible>
          </motion.div>
        )}
        {visible.map(s => (
          <motion.div key={s.key} className="min-w-0 overflow-hidden" {...slide}>
            {s.t === "thinking" ? <Thought text={s.text} /> : <Tool step={s} running={running} peek={s === latest} />}
          </motion.div>
        ))}
      </AnimatePresence>
    </Trace>
  );
});

// Only mount rows when the stack is opened, with the most recent work in reach.
function History({ steps, running }: { steps: Step[]; running: boolean }) {
  return steps.toReversed().map(s => s.t === "thinking"
    ? <Thought key={s.key} text={s.text} />
    : <Tool key={s.key} step={s} running={running} peek={false} />);
}

function Thought({ text }: { text: string }) {
  return (
    <TraceCollapsible>
      <TraceCollapsibleTrigger>
        <TraceLine>
          <TraceIcon>
            <BrainIcon />
          </TraceIcon>
          <TraceTitle>Thought</TraceTitle>
          <TraceDescription>{text.split(/\s+/).length} words</TraceDescription>
        </TraceLine>
      </TraceCollapsibleTrigger>
      <TraceCollapsibleContent>
        <p className="text-sm whitespace-pre-wrap">{text}</p>
      </TraceCollapsibleContent>
    </TraceCollapsible>
  );
}

function Tool({ step, running, peek }: { step: ToolStep; running: boolean; peek: boolean }) {
  const [open, setOpen] = useState(false);
  const status = step.result?.isError ? "error" : !step.result && running ? "running" : undefined;
  const view = describe(step.name, step.input, status === "running");
  const input = step.input as Record<string, unknown> | undefined;
  const before = step.name === "Edit" ? input?.old_string : step.before;
  const after = step.name === "Edit" ? input?.new_string : input?.content;
  const diff = useMemo(() => peek && typeof after === "string"
    ? changes(typeof before === "string" ? before : undefined, after) : null, [peek, before, after]);
  return (
    <TraceCollapsible open={open} onOpenChange={setOpen}>
      <TraceCollapsibleTrigger className={diff ? "items-start" : undefined}>
        <span className="min-w-0 flex-1">
          <TraceLine status={status} className="w-full">
            <TraceIcon>{status === "running" ? <Spinner /> : view.icon}</TraceIcon>
            <TraceTitle>{view.title}</TraceTitle>
            {status === "error" && <TraceDescription>failed</TraceDescription>}
            {!step.result && !running && <TraceDescription>cancelled</TraceDescription>}
            {diff && <TraceDescription className="ml-auto flex gap-1.5">
              {diff.added > 0 && <span className="text-success">+{diff.added}</span>}
              {diff.removed > 0 && <span className="text-destructive">−{diff.removed}</span>}
            </TraceDescription>}
          </TraceLine>
          {(step.name === "Edit" || step.name === "Write") && (
            <span aria-hidden className="change-peek" data-visible={!open && !!diff?.preview.length}>
              <span className="overflow-hidden">
                <span className="mt-1.5 mb-1 block overflow-hidden rounded-sm font-mono text-xs leading-5">
                  {diff?.preview.map(({ kind, text }, i) => (
                    <span key={i} className={`block truncate px-2 whitespace-pre ${kind === "added" ? "bg-success/10 text-success" : kind === "removed" ? "bg-destructive/10 text-destructive" : "bg-panel text-subtle"}`}>
                      {kind === "added" ? "+ " : kind === "removed" ? "− " : "  "}{text}
                    </span>
                  ))}
                </span>
              </span>
            </span>
          )}
        </span>
      </TraceCollapsibleTrigger>
      <TraceCollapsibleContent className="text-foreground">
        <Gallery files={step.result?.attachments} />
        <ToolDetail name={step.name} input={step.input} result={step.result} before={step.before} />
      </TraceCollapsibleContent>
    </TraceCollapsible>
  );
}

function TurnMarker(props: { reason: string; interrupted: boolean; usage: Totals }) {
  const failed = props.reason === "failed";
  const icon = props.interrupted || props.reason === "aborted" ? <BanIcon /> : failed ? <XIcon /> : <CheckIcon />;
  const what = props.interrupted ? "Interrupted" : props.reason === "completed" ? "Done" : props.reason === "aborted" ? "Aborted" : "Failed";
  const u = props.usage;
  return (
    <Marker className={failed ? "text-destructive" : undefined}>
      <MarkerIcon className={props.reason === "completed" ? "text-success" : undefined}>{icon}</MarkerIcon>
      <MarkerContent className="text-xs tabular-nums">
        {what}{u.calls > 0 && <> · <TurnUsage usage={u} /></>}
      </MarkerContent>
    </Marker>
  );
}

const NOTE_ICONS: Record<string, React.ReactNode> = {
  player_attached: <PlugIcon />,
  player_detached: <UnplugIcon />,
  workspace_ready: <FolderGitIcon />,
  workspace_restored: <RefreshCwIcon />,
  checkpoint: <CameraIcon />,
  compacted: <MinimizeIcon />,
  imported: <ImportIcon />,
};

function Note(props: { kind: string; tone: Tone; text: string; detail?: string; markdown?: boolean }) {
  const icon = props.tone === "error" ? <TriangleAlertIcon /> : (NOTE_ICONS[props.kind] ?? <InfoIcon />);
  const tone = props.tone === "error" ? "text-destructive" : "text-muted-foreground/80";
  if (!props.detail)
    return (
      <Marker className={`justify-center text-xs ${tone}`}>
        <MarkerIcon className="size-3.5 [&_svg]:size-3.5">{icon}</MarkerIcon>
        <MarkerContent>{props.text}</MarkerContent>
      </Marker>
    );
  return (
    <Trace>
      <TraceCollapsible>
        <TraceCollapsibleTrigger className={`text-xs ${tone}`}>
          <TraceLine status={props.tone === "error" ? "error" : undefined} className="text-xs">
            <TraceIcon className="size-3.5 [&_svg]:size-3.5">{icon}</TraceIcon>
            <TraceTitle>{props.text}</TraceTitle>
          </TraceLine>
        </TraceCollapsibleTrigger>
        <TraceCollapsibleContent className="ml-[18px] pl-[15px]">
          <div className="max-h-80 overflow-auto wrap-anywhere">
            {props.markdown ? <div className="text-subtle"><Markdown text={props.detail} /></div>
              : <div className="text-xs whitespace-pre-wrap">{props.detail}</div>}
          </div>
        </TraceCollapsibleContent>
      </TraceCollapsible>
    </Trace>
  );
}

/** A row's timestamp (the client's parsed one, or ClickHouse's DateTime64 text, UTC) as local
 * time. */
function time(ts: string | Date): string {
  const d = ts instanceof Date ? ts : new Date(ts.includes("T") ? ts : `${ts.replace(" ", "T")}Z`);
  return isNaN(d.getTime()) ? String(ts) : d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
}

/** A dirigent's request for a secret: what it's for, and, to the owner, providing or declining
 * it, until they have (or control refused the request). */
function SecretRequest(props: { request: Request; answer?: (request: Request, provided: boolean) => void }) {
  const r = props.request;
  const refused = r.result?.isError;
  return (
    <div className="flex flex-col gap-2 rounded-lg border bg-panel px-4 py-3 text-[13px]">
      <div className="flex items-center gap-2">
        <KeyRoundIcon className="size-4 shrink-0 text-muted-foreground" />
        <span className="min-w-0">
          Session{" "}
          <a className="font-mono underline-offset-3 hover:underline" href={`#${r.session}`}>
            {r.session.slice(0, 8)}
          </a>{" "}
          needs <code className="font-mono text-[12px] text-strong">{r.name}</code>
        </span>
      </div>
      {r.why && <p className="text-muted-foreground">{r.why}</p>}
      {refused ? (
        <p className="text-destructive">{r.result!.content}</p>
      ) : r.answer ? (
        <p className="flex items-center gap-1.5 text-muted-foreground">
          {r.answer === "provided" ? <CheckIcon className="size-3.5" /> : <XIcon className="size-3.5" />}
          {r.answer === "provided" ? "Provided" : "Declined"}
        </p>
      ) : !r.result || (!r.requestId && r.result.awaitRequest) ? (
        <p className="text-muted-foreground">Request not active.</p>
      ) : props.answer ? (
        <div className="flex gap-2" onKeyDown={e => {
          if (e.key === "Escape") document.getElementById("message")?.focus();
          if (e.key === "ArrowLeft" || e.key === "ArrowRight") {
            e.preventDefault();
            e.currentTarget.querySelectorAll("button")[e.key === "ArrowLeft" ? 0 : 1]?.focus();
          }
        }}>
          <Button data-answer size="sm" onClick={() => props.answer!(r, true)}>
            <KeyRoundIcon /> Provide
          </Button>
          <Button size="sm" variant="ghost" onClick={() => props.answer!(r, false)}>
            Decline
          </Button>
        </div>
      ) : (
        <p className="text-muted-foreground">Waiting for its owner.</p>
      )}
    </div>
  );
}
