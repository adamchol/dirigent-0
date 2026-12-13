import { useState } from "react";
import { Button } from "@/components/ui/button";
import type { Item } from "./events.ts";

export type Reply = (call: string, text: string) => Promise<boolean>;

export function Questions({ item, reply }: { item: Extract<Item, { t: "question" }>; reply?: Reply }) {
  const [picked, setPicked] = useState<number[][]>([]);
  const [custom, setCustom] = useState<string[]>([]);
  const [busy, setBusy] = useState(false);
  if (item.result?.isError) return <p className="text-destructive">{item.result.content}</p>;
  if (!item.requestId || item.answered) return null;
  const values = item.questions.map((q, i) => {
    const labels = (picked[i] ?? []).map(j => q.options![j]!.label);
    if (custom[i]?.trim()) labels.push(custom[i]!.trim());
    return labels.join(", ");
  });
  async function submit(skip: boolean) {
    if (!reply || !item.requestId || busy || (!skip && !values.every(Boolean))) return;
    const text = item.questions.map((q, i) => `${q.question}\n${skip ? "Skipped by the user (no approval)." : values[i]}`).join("\n\n");
    setBusy(true);
    if (!(await reply(item.requestId, text))) setBusy(false);
  }
  return (
    <form className="flex flex-col gap-4 rounded-xl border bg-panel p-4 text-sm focus-within:border-primary/60" onSubmit={e => { e.preventDefault(); void submit(false); }}
      onKeyDown={e => {
        if (e.nativeEvent.isComposing || !reply || busy) return;
        const target = e.target as HTMLElement;
        if (e.key === "Escape") { e.preventDefault(); document.getElementById("message")?.focus(); return; }
        if ((e.ctrlKey || e.metaKey) && e.key === "Enter") { e.preventDefault(); void submit(false); return; }
        if ((e.ctrlKey || e.metaKey) && e.key === "Backspace" && !(target instanceof HTMLTextAreaElement)) {
          e.preventDefault(); e.currentTarget.querySelector<HTMLButtonElement>("[data-skip]")?.focus(); return;
        }
        if (e.altKey || e.metaKey || e.ctrlKey || target instanceof HTMLTextAreaElement) return;
        const field = target.closest("fieldset");
        if (!field) return;
        const fields = Array.from(e.currentTarget.querySelectorAll("fieldset"));
        const next = fields[fields.indexOf(field) + 1];
        const focusNext = () => (next?.querySelector<HTMLElement>("input, textarea") ?? e.currentTarget.querySelector<HTMLButtonElement>("button[type=submit]"))?.focus();
        if (/^[1-8]$/.test(e.key)) {
          const choice = field.querySelectorAll("input")[Number(e.key) - 1];
          if (choice) { e.preventDefault(); choice.focus(); choice.click(); if (choice.type === "radio" && next) focusNext(); }
        } else if (e.key === "Enter") {
          e.preventDefault();
          if (next) focusNext(); else void submit(false);
        } else if (e.key === "0") { e.preventDefault(); field.querySelector("textarea")?.focus(); }
      }}>
      {item.questions.map((q, i) => (
        <fieldset key={i} data-answer={reply && !busy ? "" : undefined} className="flex min-w-0 flex-col gap-1" disabled={!reply || busy}>
          <legend className="mb-2 font-medium wrap-anywhere text-strong">{q.question}</legend>
          {q.options?.map((option, j) => (
            <label key={j} className="flex cursor-pointer items-start gap-2 rounded-md p-2 hover:bg-accent">
              <input className="mt-1" type={q.multiple ? "checkbox" : "radio"} name={`question-${i}`}
                checked={picked[i]?.includes(j) ?? false}
                onChange={e => {
                  const next = [...picked];
                  const chosen = picked[i] ?? [];
                  next[i] = !q.multiple ? [j] : e.target.checked ? [...chosen, j] : chosen.filter(k => k !== j);
                  setPicked(next);
                  if (!q.multiple) { const other = [...custom]; other[i] = ""; setCustom(other); }
                }} />
              <kbd className="ml-auto hidden rounded border px-1 text-xs text-dim md:order-last md:block">{j + 1}</kbd>
              <span className="wrap-anywhere">{option.label}{option.recommended && <span className="text-primary-text"> · Recommended</span>}
                {option.description && <span className="block text-xs text-muted-foreground">{option.description}</span>}
              </span>
            </label>
          ))}
          {reply && <textarea aria-label={`Your answer: ${q.question}`} rows={2} maxLength={4000}
            className="w-full rounded-md border bg-background px-3 py-2 text-base md:text-sm" placeholder={q.options?.length ? "Other answer…" : "Your answer…"}
            value={custom[i] ?? ""} onChange={e => {
              const next = [...custom]; next[i] = e.target.value; setCustom(next);
              if (!q.multiple && e.target.value.trim()) { const choices = [...picked]; choices[i] = []; setPicked(choices); }
            }} />}
        </fieldset>
      ))}
      {reply ? <>
        <p className="text-xs text-muted-foreground">Answers are saved in chat. Never enter secrets here.</p>
        <div className="flex gap-2">
          <Button type="submit" size="sm" disabled={busy || !values.every(Boolean)}>Submit <kbd className="hidden text-xs md:inline">{/Mac/.test(navigator.platform) ? "⌘" : "Ctrl+"}↵</kbd></Button>
          <Button type="button" data-skip size="sm" variant="ghost" disabled={busy} onClick={() => submit(true)}>Skip{item.questions.length > 1 ? " all" : ""}</Button>
        </div>
      </> : <p className="text-muted-foreground">Waiting for the owner.</p>}
    </form>
  );
}
