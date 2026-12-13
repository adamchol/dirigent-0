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
    if (!reply || !item.requestId || busy) return;
    const text = item.questions.map((q, i) => `${q.question}\n${skip ? "Skipped by the user (no approval)." : values[i]}`).join("\n\n");
    setBusy(true);
    if (!(await reply(item.requestId, text))) setBusy(false);
  }
  return (
    <form className="flex flex-col gap-4 rounded-lg border bg-panel p-4 text-sm" onSubmit={e => { e.preventDefault(); void submit(false); }}>
      {item.questions.map((q, i) => (
        <fieldset key={i} className="flex min-w-0 flex-col gap-1" disabled={!reply || busy}>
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
              <span className="wrap-anywhere">{option.label}{option.recommended && <span className="text-primary-text"> · Recommended</span>}
                {option.description && <span className="block text-xs text-muted-foreground">{option.description}</span>}
              </span>
            </label>
          ))}
          {reply && <textarea aria-label={`Your answer: ${q.question}`} rows={2} maxLength={4000}
            className="w-full rounded-md border bg-background px-3 py-2" placeholder={q.options?.length ? "Other answer…" : "Your answer…"}
            value={custom[i] ?? ""} onChange={e => {
              const next = [...custom]; next[i] = e.target.value; setCustom(next);
              if (!q.multiple && e.target.value.trim()) { const choices = [...picked]; choices[i] = []; setPicked(choices); }
            }} />}
        </fieldset>
      ))}
      {reply ? <>
        <p className="text-xs text-muted-foreground">Answers are saved in chat. Never enter secrets here.</p>
        <div className="flex gap-2">
          <Button type="submit" size="sm" disabled={busy || !values.every(Boolean)}>Submit</Button>
          <Button type="button" size="sm" variant="ghost" disabled={busy} onClick={() => submit(true)}>Skip{item.questions.length > 1 ? " all" : ""}</Button>
        </div>
      </> : <p className="text-muted-foreground">Waiting for the owner.</p>}
    </form>
  );
}
