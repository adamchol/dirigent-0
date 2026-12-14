import { useEffect, useRef, useState } from "react";
import { command } from "./keys.ts";
import { authHeaders, type Who } from "./api.ts";

// A single writer per mounted composer. If typing continues during a save, only the newest
// edit follows it. Keep the compare-and-set base until the server confirms the write.
export function useDraft(who: Who, id?: string) {
  const [text, setText] = useState("");
  const [warning, setWarning] = useState("");
  const user = useRef(who);
  user.current = who;
  const update = useRef<(value: string, immediate: boolean) => void>(() => {});
  useEffect(() => {
    if (!id) return;
    const path = `/api/sessions/${encodeURIComponent(id)}/draft`;
    let saved = "";
    let latest: string | undefined;
    let timer: number | undefined;
    let writing = false;
    let loading = true;
    let disposed = false;
    async function flush() {
      clearTimeout(timer);
      if (writing || loading || latest === undefined || latest === saved) return;
      writing = true;
      const value = latest;
      const body = JSON.stringify({ before: saved, text: value });
      try {
        const res = await fetch(path, {
          method: "PUT", headers: { ...authHeaders(user.current), "content-type": "application/json" },
          body, keepalive: new Blob([body]).size < 64000,
        });
        if (!res.ok) {
          setWarning(res.status === 409 ? "Draft changed elsewhere. Copy your edits before reloading." : "Draft not saved");
          return;
        }
        saved = value;
        setWarning("");
      } catch {
        setWarning("Draft not saved");
      } finally {
        writing = false;
        if (latest !== value) void flush();
      }
    }
    update.current = (value, immediate) => {
      latest = value;
      clearTimeout(timer);
      if (immediate) void flush();
      else timer = window.setTimeout(flush, 500);
    };
    async function load() {
      try {
        const res = await fetch(path, { headers: authHeaders(user.current), cache: "no-store" });
        if (!res.ok) throw new Error();
        const value = await res.json();
        if (typeof value !== "string") throw new Error();
        if (latest !== undefined && value && value !== latest) {
          setWarning("Draft changed elsewhere. Copy your edits before reloading.");
          return;
        }
        saved = value;
        if (!disposed && latest === undefined) setText(saved);
      } catch {
        if (!disposed) setWarning("Could not load draft");
      } finally {
        loading = false;
        void flush();
      }
    }
    void load();
    const hidden = () => { if (document.hidden) void flush(); };
    window.addEventListener("pagehide", flush);
    document.addEventListener("visibilitychange", hidden);
    return () => {
      disposed = true;
      window.removeEventListener("pagehide", flush);
      document.removeEventListener("visibilitychange", hidden);
      void flush();
    };
  }, [id, who.user]);
  return { text, warning, change(value: string) { setText(value); update.current(value, value === ""); } };
}

// Keep native selection, undo, IME and mobile keyboards. The mirror only changes paint, not
// character widths, so the textarea remains the sole editable and accessible element.
function highlight(text: string) {
  return text.split(/(```[^]*?```|`[^`\n]+`|\*\*[^*\n]+\*\*|~~[^~\n]+~~|^#{1,6} .+$)/gm).map((part, i) => {
    if (i % 2 === 0) return part;
    const style = part.startsWith("`") ? "rounded bg-primary/10 text-primary-text" : part.startsWith("~") ? "line-through text-muted-foreground" : "text-strong [text-shadow:0.35px_0_currentColor]";
    return <span key={i} className={style}>{part}</span>;
  });
}

export function DraftEditor(props: { text: string; change: (text: string) => void; busy: boolean; running: boolean; submit: (e: React.KeyboardEvent) => void }) {
  const mirror = useRef<HTMLDivElement>(null);
  const box = useRef<HTMLTextAreaElement>(null);
  useEffect(() => {
    if (matchMedia("(pointer:fine)").matches && !document.querySelector('[role="dialog"]')) box.current?.focus();
  }, []);
  return (
    <div className="isolate grid grid-cols-1 text-base leading-6 md:text-[15px]">
      <div aria-hidden ref={mirror} className="draft-text pointer-events-none z-10 overflow-hidden text-foreground select-none">{highlight(props.text)}{"\n"}</div>
      <textarea id="message" aria-label="Message" rows={1} ref={box} readOnly={props.busy} value={props.text}
        className="draft-text relative block min-h-8 w-full resize-none overflow-y-auto bg-transparent text-transparent caret-strong outline-none field-sizing-content placeholder:text-dim md:min-h-14"
        placeholder={props.running ? "Steer the running turn…" : "Message the session…"}
        onScroll={e => { if (mirror.current) mirror.current.scrollTop = e.currentTarget.scrollTop; }}
        onChange={e => props.change(e.target.value)}
        onKeyDown={e => {
          if (e.nativeEvent.isComposing) return;
          if (e.key === "Escape") { e.preventDefault(); e.currentTarget.blur(); }
          if (e.key !== "Enter" || e.shiftKey || e.altKey) return;
          if (command(e) || (!e.ctrlKey && !e.metaKey && !matchMedia("(pointer:coarse)").matches)) props.submit(e);
        }} />
    </div>
  );
}
