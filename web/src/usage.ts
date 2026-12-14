import type { Event, EventRow, Usage } from "./events.ts";
import type { ModelSettings } from "./api.ts";

// Standard API USD per million tokens: input, output, cache hit, cache write.
// https://developers.openai.com/api/docs/pricing
// https://platform.claude.com/docs/en/about-claude/pricing (5-minute writes)
type Rates = [number, number, number, number?];
const prices = new Map<string, Rates>([
  ["claude-sonnet-5", [2, 10, 0.2, 2.5]], ["claude-sonnet-5-5", [2, 10, 0.1, 2.5]],
  ["claude-opus-5", [5, 25, 0.5, 6.25]], ["claude-opus-5-5", [4, 20, 0.2, 5]],
  ["claude-haiku-5-5", [0.1, 0.5, 0.01, 0.125]], ["claude-haiku-4-5", [1, 5, 0.1, 1.25]],
  ["claude-sonnet-4-6", [3, 15, 0.3, 3.75]], ["claude-sonnet-4-5", [3, 15, 0.3, 3.75]],
  ["claude-opus-4-8", [5, 25, 0.5, 6.25]], ["claude-opus-4-7", [5, 25, 0.5, 6.25]],
  ["claude-opus-4-6", [5, 25, 0.5, 6.25]], ["claude-opus-4-5", [5, 25, 0.5, 6.25]],
  ["gpt-5.5", [5, 30, 0.5]], ["gpt-5.4", [2.5, 15, 0.25]],
  ["gpt-5.4-mini", [0.75, 4.5, 0.075]], ["gpt-5.4-nano", [0.2, 1.25, 0.02]],
  ["gpt-5.3-codex", [1.75, 14, 0.175]], ["gpt-5.2", [1.75, 14, 0.175]],
  ["gpt-5.6-sol", [5, 30, 0.5, 6.25]], ["gpt-5.6-terra", [2, 12, 0.2, 2.5]],
  ["gpt-5.6-luna", [0.2, 1.2, 0.02, 0.25]], ["gpt-6-astra", [10, 50, 1, 12.5]],
  ["gpt-6-sol", [2, 10, 0.2, 2.5]], ["gpt-6.1-sol", [2, 10, 0.1, 2.5]],
  ["gpt-6.2-sol", [2, 10, 0.1, 2.5]], ["gpt-6.1-terra", [1, 5, 0.05, 1.25]],
  ["gpt-6.2-astra", [8, 40, 0.4, 10]], ["gpt-6.3-astra", [8, 40, 0.4, 10]],
  ["gpt-6-luna", [0.1, 0.5, 0.01, 0.125]],
]);

export type CallInfo = {
  model: string; context_window: number; compact_at?: number;
  window_source?: "provider" | "override" | "fallback" | "mock";
  uncapped_window?: number;
};
export const prompt = (u: Usage) => u.input + u.cache_read + u.cache_write;

// Price each request before summing: repeated prefixes and long-context tiers
// depend on that request, never on a turn's cumulative input.
export function cost(model: string, usage: Usage): number | undefined {
  const id = model.replace(/-\d{4}-?\d{2}-?\d{2}$/, "");
  const rates = prices.get(id);
  if (!rates) return;
  const [input, output, read, write] = rates;
  if (!write && usage.cache_write) return;
  const long = prompt(usage) > 272_000 && /^(gpt-5\.[45]|gpt-5\.6-.+|gpt-6.*)$/.test(id);
  const haiku = id === "claude-haiku-5-5" && prompt(usage) > 100_000;
  const incoming = usage.input * input + usage.cache_read * read + usage.cache_write * (write ?? 0);
  return (incoming * (long ? 2 : 1) + usage.output * output * (long ? 1.5 : 1)) * (haiku ? 5 : 1) / 1e6;
}

export function totals() {
  return { input: 0, output: 0, cache_read: 0, cache_write: 0, calls: 0, compactions: 0, usd: 0, unpriced: 0 };
}
export type Totals = ReturnType<typeof totals>;

function accumulate(total: Totals, u: Usage, usd: number | undefined, summary: boolean) {
  total.calls++;
  if (summary) total.compactions++;
  total.input += u.input;
  total.output += u.output;
  total.cache_read += u.cache_read;
  total.cache_write += u.cache_write;
  if (usd === undefined) total.unpriced++;
  else total.usd += usd;
}

export interface Context {
  model: string;
  used: number;
  window?: number;
  compactAt?: number;
  source?: CallInfo["window_source"];
  uncapped?: number;
  assumed: boolean;
}

// One pass as the timeline is decoded. A summary is a paid call but its input
// describes the discarded conversation, not the context left afterwards.
export class Meter {
  session = totals();
  turn = totals();
  context?: Context;
  settings?: ModelSettings;

  constructor(prior?: Meter) {
    if (prior) {
      this.session = { ...prior.session };
      this.settings = prior.settings;
      this.context = prior.context;
    }
  }

  observe(e: Event) {
    switch (e.kind) {
      case "player_attached":
      case "model_changed":
        this.settings = e.data.settings;
        break;
      case "imported":
        this.context = undefined;
        break;
      case "turn_started":
        this.turn = totals();
        break;
      case "assistant_message":
      case "compacted": {
        const { usage: u, call } = e.data;
        const summary = e.kind === "compacted";
        const model = call?.model ?? this.settings?.model ?? "";
        const valid = u && [u.input, u.output, u.cache_read, u.cache_write].every(n => Number.isSafeInteger(n) && n >= 0);
        const used = valid ? prompt(u) + u.output : 0;
        const usd = used ? cost(model, u) : undefined;
        const usage = valid ? u : totals();
        accumulate(this.session, usage, usd, summary);
        accumulate(this.turn, usage, usd, summary);
        if (summary) this.context = undefined;
        else if (used) {
          // Older players used fixed provider budgets and an 85% trigger. Don't reprice
          // their context against today's model catalog or a later session setting.
          const window = call?.context_window ?? (this.settings && (this.settings.provider === "chatgpt" ? 272_000 : 200_000));
          this.context = {
            model, used, window, assumed: !call,
            source: call?.window_source, uncapped: call?.uncapped_window,
            compactAt: call?.compact_at ?? (window && Math.floor(window / 100) * 85),
          };
        }
        break;
      }
    }
  }
}

// For a paged session request only the older model events, and only while open.
export const PRIOR_USAGE_QUERY =
  "select offset, kind, data from session_events where session_id = {session:UUID} " +
  "and kind in ('assistant_message','compacted','player_attached','model_changed','imported') and offset < {to:UInt64} order by offset";

export function priorMeter(rows: readonly Pick<EventRow, "kind" | "data">[]) {
  const meter = new Meter();
  for (const row of rows) {
    try { meter.observe({ kind: row.kind, data: JSON.parse(row.data) } as Event); }
    catch { meter.session.unpriced++; meter.session.calls++; }
  }
  return meter;
}

export function tokens(n: number) {
  return n >= 1e6 ? `${(n / 1e6).toFixed(2)}M` : n >= 10000 ? `${Math.round(n / 1000)}k` : n >= 1000 ? `${(n / 1000).toFixed(1)}k` : `${n}`;
}

export function dollars(t: Totals) {
  if (t.calls === t.unpriced) return "Unavailable";
  return (t.unpriced ? "Partial · " : "") + (t.usd < 0.01 ? "<$0.01" : `$${t.usd.toFixed(2)}`);
}
