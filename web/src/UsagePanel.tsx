import { ChevronRightIcon } from "lucide-react";
import { Popover, PopoverContent, PopoverTitle, PopoverTrigger } from "@/components/ui/popover";
import { dollars, prompt, tokens, type Meter, type Totals } from "./usage.ts";

const panel = "w-[min(21rem,calc(100vw-1.5rem))] max-h-(--available-height) overflow-y-auto overscroll-contain rounded-xl p-4 text-xs tabular-nums shadow-xl";
const number = (n: number) => n.toLocaleString("en-US");
const calls = (u: Totals) => `${u.calls} model call${u.calls === 1 ? "" : "s"}`;

function Breakdown({ usage: u }: { usage: Totals }) {
  return (
    <div className="space-y-2">
      <dl className="grid grid-cols-[1fr_auto] gap-y-1.5 text-subtle [&_dd]:text-right [&_dd]:text-foreground">
        <dt>Input across {calls(u)}</dt><dd>{number(prompt(u))}</dd>
        <dt className="pl-3">Uncached</dt><dd>{number(u.input)}</dd>
        <dt className="pl-3">Cache reads{prompt(u) > 0 && ` · ${Math.round(100 * u.cache_read / prompt(u))}% of input`}</dt><dd>{number(u.cache_read)}</dd>
        {u.cache_write > 0 && <><dt className="pl-3">Cache writes</dt><dd>{number(u.cache_write)}</dd></>}
        <dt>Output</dt><dd>{number(u.output)}</dd>
        {u.compactions > 0 && <><dt>Compactions included</dt><dd>{number(u.compactions)}</dd></>}
      </dl>
      {u.unpriced > 0 && <p className="text-subtle">Missing model, rate or usage for {u.unpriced} of {u.calls} calls.</p>}
    </div>
  );
}

function EstimateNote() {
  return <p className="border-t pt-2.5 leading-relaxed text-subtle">
    Each call counts its prompt again, including cached tokens. Estimated at standard <a className="underline" href="https://developers.openai.com/api/docs/pricing" target="_blank" rel="noreferrer">OpenAI</a> or <a className="underline" href="https://platform.claude.com/docs/en/about-claude/pricing" target="_blank" rel="noreferrer">Anthropic</a> API rates. Not a ChatGPT charge. Excludes titles and unreported calls.
  </p>;
}

export function TurnUsage({ usage }: { usage: Totals }) {
  return (
    <Popover>
      <PopoverTrigger className="inline-flex cursor-pointer items-center gap-1 rounded hover:text-foreground aria-expanded:text-foreground">
        {calls(usage)} · {usage.calls === usage.unpriced ? "Usage" : `Est. ${dollars(usage)}`} <ChevronRightIcon className="size-3" />
      </PopoverTrigger>
      <PopoverContent className={panel} side="top" align="start" sideOffset={8}>
        <PopoverTitle className="flex justify-between">This turn · API estimate <span>{dollars(usage)}</span></PopoverTitle>
        <Breakdown usage={usage} />
        <EstimateNote />
      </PopoverContent>
    </Popover>
  );
}

export interface PanelProps {
  meter: Meter;
  running: boolean;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  pending?: string;
}

export function UsagePanel({ meter, running, open, onOpenChange, pending }: PanelProps) {
  const { context: c, turn, session } = meter;
  const ratio = c?.window ? c.used / c.window : undefined;
  const label = ratio === undefined ? (c ? tokens(c.used) : "—") : `${Math.round(ratio * 100)}%`;
  const color = c?.compactAt && c.used >= c.compactAt ? "text-destructive" : "text-primary-text";
  return (
    <Popover open={open} onOpenChange={onOpenChange}>
      <PopoverTrigger aria-label={`Usage and cost · Context ${label}`} title={`Usage and cost · Context ${label}`}
        className="inline-flex shrink-0 cursor-pointer items-center gap-1.5 rounded-md p-2 text-xs text-subtle tabular-nums hover:bg-accent aria-expanded:bg-accent">
        <svg aria-hidden className={`size-4 ${color}`} viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="2.5">
          <circle cx="10" cy="10" r="8" opacity="0.24" />
          <circle cx="10" cy="10" r="8" transform="rotate(-90 10 10)" pathLength="100" strokeDasharray={`${Math.min(100, (ratio ?? 0) * 100)} 100`} className="motion-safe:transition-[stroke-dasharray]" />
        </svg>
        <span className="hidden sm:inline">Context {label}</span>
      </PopoverTrigger>
      <PopoverContent className={panel} side="top" align="end" sideOffset={8}>
        <PopoverTitle className="flex justify-between">Context · last reply <span className={color}>{label}</span></PopoverTitle>
        {c ? <div className="space-y-2 text-subtle">
          {ratio !== undefined && <div className="relative h-1.5 overflow-hidden rounded-full bg-accent">
            <div className={`h-full rounded-full bg-current ${color}`} style={{ width: `${Math.min(100, ratio * 100)}%` }} />
            {c.window && c.compactAt && <span className="absolute inset-y-0 w-px bg-foreground/80" style={{ left: `${100 * c.compactAt / c.window}%` }} />}
          </div>}
          <p>{number(c.used)}{c.window ? ` / ${number(c.window)}` : ""} tokens{c.model && ` · ${c.model}`}</p>
          {c.source && <p className="text-muted-foreground">
            {c.uncapped && `Session cap · ${number(c.uncapped)} before cap · `}
            {c.source === "fallback" ? "Fallback · provider window unavailable" : c.source === "override" ? "Operator override" : c.source === "mock" ? "Mock" : "Provider"}
          </p>}
          <p>Last prompt + output, before new tool results. {c.window && c.compactAt && `Normal compaction threshold: ${number(c.compactAt)} tokens (${Math.round(100 * c.compactAt / c.window)}%${c.assumed ? ", legacy default" : ""}).`}</p>
          {meter.settings?.provider === "chatgpt" && !meter.settings.context_limit && <p className="text-muted-foreground">Auto may compact earlier after three large prompts with low reported cache reuse.</p>}
        </div> : <p className="text-subtle">Waiting for a measured reply{session.compactions ? " after compaction" : ""}.</p>}
        <div className="space-y-2 border-t pt-3">
          <div className="flex justify-between text-sm font-medium">Session · API estimate <span>{pending ? "—" : dollars(session)}</span></div>
          {pending ? <p className="text-subtle">{pending}</p> : <Breakdown usage={session} />}
        </div>
        <details className="group rounded-lg bg-secondary px-3 py-2.5">
          <summary className="flex cursor-pointer list-none items-center gap-1.5 rounded-sm font-medium focus-visible:outline-1 focus-visible:outline-offset-4 focus-visible:outline-primary-text">
            <ChevronRightIcon className="size-3.5 transition-transform group-open:rotate-90" /> {running ? "Current" : "Last"} turn
            <span className="ml-auto">{dollars(turn)}</span>
          </summary>
          <div className="pt-2"><Breakdown usage={turn} /></div>
        </details>
        <EstimateNote />
      </PopoverContent>
    </Popover>
  );
}
