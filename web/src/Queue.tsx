import { useState } from "react";
import { ArrowUpRightIcon, PencilIcon, XIcon } from "lucide-react";
import type { Queued, QueueChange } from "./events.ts";
import { Button } from "@/components/ui/button";

export function Queue({ messages, running, change }: {
  messages: Queued[]; running: boolean; change?: (action: QueueChange) => Promise<boolean>;
}) {
  const [edit, setEdit] = useState<{ input: string; text: string }>();
  const [busy, setBusy] = useState(false);
  async function send(action: QueueChange) {
    if (!change || busy) return;
    setBusy(true);
    try { if (await change(action)) setEdit(undefined); }
    finally { setBusy(false); }
  }
  if (!messages.length) return null;
  return <section aria-label="Queued messages" className="mx-1 mb-1 max-h-[min(22dvh,14rem)] overflow-y-auto overscroll-contain rounded-xl border bg-card px-3 py-1 text-xs">
    <div className="py-1 text-muted-foreground">Queued · {messages.length} · one turn each</div>
    {messages.map(({ key: input, text, attachments }, i) => <div key={input} className="flex items-center gap-1 border-t py-1">
      <span className="mr-1 text-dim tabular-nums">{i + 1}</span>
      {change && edit?.input === input ? <form className="flex min-w-0 flex-1 flex-wrap items-center justify-end gap-1"
        onSubmit={e => { e.preventDefault(); void send({ action: "edit", input, text: edit.text.trim() }); }}>
        <textarea autoFocus aria-label="Edit queued message" className="w-full resize-none rounded-md bg-background p-2 text-base md:text-sm"
          value={edit.text} disabled={busy} onChange={e => setEdit({ input, text: e.target.value })}
          onKeyDown={e => { if (e.key === "Escape" && !e.nativeEvent.isComposing) setEdit(undefined); }} />
        <Button size="xs" variant="ghost" type="button" disabled={busy} onClick={() => setEdit(undefined)}>Discard</Button>
        <Button size="xs" type="submit" disabled={busy || (!edit.text.trim() && !attachments?.length)}>Save</Button>
      </form> : <>
        <span className="min-w-0 flex-1 truncate" title={text}>{attachments?.length ? `📎 ${attachments.length} ` : ""}{text}</span>
        {change && <>
          {running && <Button size="xs" variant="ghost" disabled={busy} onClick={() => send({ input, action: "steer" })}><ArrowUpRightIcon />Steer now</Button>}
          <Button size="icon-xs" variant="ghost" disabled={busy} aria-label={`Edit queued message ${i + 1}`} onClick={() => setEdit({ input, text })}><PencilIcon /></Button>
          <Button size="icon-xs" variant="ghost" disabled={busy} aria-label={`Cancel queued message ${i + 1}`} onClick={() => send({ input, action: "cancel" })}><XIcon /></Button>
        </>}
      </>}
    </div>)}
  </section>;
}
