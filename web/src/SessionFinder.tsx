import { useEffect, useMemo, useRef, useState } from "react";
import { useLiveQuery } from "@chlive/client/react";
import { SearchIcon } from "lucide-react";
import { Dialog, DialogContent, DialogTitle } from "@/components/ui/dialog";
import { cn } from "@/lib/utils";
import * as api from "./api.ts";
import { previewText, score, type Excerpt } from "./search.ts";
import { Markdown } from "./Markdown.tsx";
import { useTitles } from "./Rename.tsx";
import { StateDot, useByActivity, usePendingInputs } from "./Sessions.tsx";

// Only while the finder is open. Look up the latest offsets first, not entire conversation logs.
const kinds = "('user_message', 'question_answered', 'assistant_message')";
const headsQuery = `select session_id, kind, max(offset) as latest from session_events where kind in ${kinds} group by session_id, kind`;

function useExcerpts() {
  const heads = useLiveQuery<{ session_id: string; kind: string; latest: number | string }>(headsQuery);
  const offsets = useMemo(() => {
    const latest = new Map<string, number>();
    for (const row of heads.rows) {
      const key = row.session_id + (row.kind === "assistant_message" ? ":assistant" : ":user");
      latest.set(key, Math.max(latest.get(key) ?? 0, Number(row.latest)));
    }
    return latest;
  }, [heads.rows]);
  const ids = [...new Set(offsets.values())];
  const messages = useLiveQuery<Excerpt>(`select session_id, offset, kind, data from session_events where kind in ${kinds} and offset in (${ids.join(",") || 0})`, { enabled: ids.length > 0 });
  const texts = useMemo(() => {
    const map = new Map<string, string>();
    for (const row of messages.rows) {
      const key = row.session_id + (row.kind === "assistant_message" ? ":assistant" : ":user");
      if (Number(row.offset) === offsets.get(key)) map.set(key, previewText(row));
    }
    return map;
  }, [messages.rows, offsets]);
  return { texts, failed: !!(heads.error || messages.error), loading: heads.status === "loading" || (ids.length > 0 && messages.status === "loading") };
}

export function SessionFinder(props: { list: api.SessionInfo[]; select: (id: string) => void; close: () => void }) {
  const pending = usePendingInputs();
  const sorted = useByActivity(props.list);
  const titles = useTitles();
  const { texts, loading, failed } = useExcerpts();
  const [query, setQuery] = useState("");
  const [cursor, setCursor] = useState("");
  const input = useRef<HTMLInputElement>(null);
  const active = useRef<HTMLButtonElement>(null);
  const matches = useMemo(() => sorted.map(s => {
    const named = titles.get(s.id);
    const title = api.title(s, named);
    const place = api.place(s);
    const user = texts.get(s.id + ":user") ?? "";
    const assistant = texts.get(s.id + ":assistant") ?? "";
    const description = named?.description ?? "";
    return { s, title, place, description, user, assistant, rank: score(query, [title, place, description, user, assistant]) };
  }).filter(m => m.rank >= 0).sort((a, b) => b.rank - a.rank || Number(a.s.archived) - Number(b.s.archived)), [sorted, titles, texts, query]);
  const index = Math.max(0, matches.findIndex(m => m.s.id === cursor));
  const current = matches[index];
  useEffect(() => {
    active.current?.scrollIntoView({ block: "nearest" });
  }, [index, current?.s.id]);
  return (
    <Dialog open onOpenChange={open => { if (!open) props.close(); }}>
      <DialogContent initialFocus={input} className="flex h-[min(74dvh,640px)] flex-col gap-0 overflow-hidden bg-panel p-0 sm:max-w-[min(94vw,1024px)]">
        <DialogTitle className="sr-only">Find a session</DialogTitle>
        <div className="flex items-center gap-3 border-b px-5 pr-12">
          <SearchIcon className="size-4 text-muted-foreground" />
          <input ref={input} role="combobox" aria-expanded aria-controls="session-results" aria-activedescendant={current && `match-${index}`} aria-label="Find a session"
            className="h-14 min-w-0 flex-1 text-base outline-none" placeholder="Search sessions, repositories and recent messages…" value={query}
            onChange={e => { setQuery(e.target.value); setCursor(""); }}
            onKeyDown={e => {
              if (e.nativeEvent.isComposing || !current) return;
              if (e.key === "Enter") { e.preventDefault(); props.select(current.s.id); return; }
              if (e.ctrlKey || e.metaKey || e.altKey) return;
              const step = e.key === "ArrowDown" ? 1 : e.key === "ArrowUp" ? -1 : 0;
              if (step) { e.preventDefault(); setCursor(matches[(index + step + matches.length) % matches.length]!.s.id); }
            }} />
        </div>
        <div className="grid min-h-0 flex-1 grid-rows-[55%_45%] md:grid-cols-[39%_61%] md:grid-rows-1">
          <div id="session-results" role="listbox" aria-label="Sessions" className="overflow-y-auto p-2">
            {matches.map(({s, title, place}, i) => <button key={s.id} ref={i === index ? active : undefined} role="option" id={`match-${i}`} aria-selected={i === index} tabIndex={-1}
              className={cn("flex w-full items-center gap-3 rounded-md px-3 py-2 text-left", i === index ? "bg-accent text-strong" : "text-subtle hover:bg-muted")}
              onPointerMove={e => { if (e.pointerType === "mouse") setCursor(s.id); }} onClick={() => props.select(s.id)}>
              <StateDot info={s} pending={pending.has(s.id)} />
              <span className="min-w-0"><span className="block truncate">{title}</span><span className="block truncate text-xs text-muted-foreground">{s.archived && "Archived · "}{place}</span></span>
            </button>)}
            {!current && <p className="p-4 text-muted-foreground">{loading ? "Searching…" : "No matching sessions"}</p>}
          </div>
          <div key={current?.s.id} className="overflow-y-auto border-t bg-background p-5 wrap-anywhere md:border-t-0 md:border-l md:p-7">
            {current && <>
              <h3 className="text-base font-medium text-strong">{current.title}</h3>
              <p className="mt-1 text-xs text-muted-foreground">{current.place} · {pending.has(current.s.id) ? "Input needed" : api.state(current.s)}</p>
              {current.user && <div className="my-6 border-l-2 border-primary/60 pl-3 [&_p]:whitespace-pre-wrap"><Markdown text={current.user} /></div>}
              <div className="mt-4 text-subtle">
                {current.assistant || current.description
                  ? <Markdown text={current.assistant || current.description} />
                  : !current.user && !loading && "No messages yet"}
              </div>
            </>}
          </div>
        </div>
        <div className="flex gap-4 border-t px-4 py-2 text-xs text-muted-foreground"><span className="mr-auto">{failed ? "Messages unavailable" : loading ? "Searching…" : `${matches.length} sessions`}</span><span>↑ ↓ Navigate</span><span>↵ Open</span><span>Esc Close</span></div>
      </DialogContent>
    </Dialog>
  );
}
