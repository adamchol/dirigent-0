import { command as isCommand } from "./keys.ts";
import { useEffect } from "react";
import { Dialog, DialogContent, DialogTitle } from "@/components/ui/dialog";

function click(selector: string) {
  document.querySelector<HTMLElement>(selector)?.click();
}

function answer() {
  const requests = Array.from(document.querySelectorAll<HTMLElement>("[data-answer]"));
  const active = document.activeElement?.closest<HTMLElement>("[data-answer]");
  const next = requests[active ? (requests.indexOf(active) + 1) % requests.length : 0];
  if (!next) return click("#earlier-requests");
  (next.querySelector<HTMLElement>("input, textarea") ?? next).focus({ preventScroll: true });
  next.scrollIntoView({ block: "center" });
}

export function Shortcuts(props: {
  open: boolean; setOpen: (open: boolean) => void; modifier: string; finding: boolean;
  find: () => void; sidebar: () => void; create: () => void; settings: () => void;
}) {
  const commands: [string, string, () => void][] = [
    ["K", "Find a session", props.find], ["B", "Toggle sidebar", props.sidebar],
    ["Shift+O", "New session", props.create], [",", "Settings", props.settings],
    ["/", "Keyboard shortcuts", () => props.setOpen(!props.open)],
    ["Shift+E", "Session actions", () => click("#session-menu")],
    ["Shift+Y", "Manage viewers", () => click("#viewers")],
    ["Shift+S", "Start idle session", () => click("#start-session")],
    ["Shift+J", "Jump to latest message", () => click('main button[aria-label="Scroll to end"]')],
    ["J", "Focus message", () => document.getElementById("message")?.focus()],
    ["Shift+M", "Choose model", () => click("#model")],
    ["Shift+L", "Choose machine", () => click("#machine")],
    ["Shift+U", "Attach images", () => click('#attachments')],
    [".", "Interrupt turn", () => click("#interrupt")],
    ["Shift+A", "Focus next question or secret request", answer],
  ];
  useEffect(() => {
    function shortcut(e: KeyboardEvent) {
      if (e.defaultPrevented || e.repeat || e.isComposing || e.altKey) return;
      const modified = isCommand(e);
      if (!modified && (e.ctrlKey || e.metaKey)) return;
      if (!modified && (e.target !== document.body || !/^[a-z?]$/i.test(e.key))) return;
      if (modified && e.key === "Enter") {
        const form = (e.target as HTMLElement).closest<HTMLFormElement>('[role="dialog"] form');
        if (form) {
          const button = form.querySelector<HTMLButtonElement>('button[type="submit"]:enabled');
          if (button) { e.preventDefault(); button.click(); }
        }
        return;
      }
      const key = !modified && e.key === "?" ? "/" : (modified && e.shiftKey ? "Shift+" : "") + e.key.toUpperCase();
      if (props.finding ? key !== "K" : props.open ? key !== "/" : document.querySelector('[role="dialog"], [role="menu"], [role="listbox"]')) return;
      const command = commands.find(([binding]) => binding === key || (!modified && binding === `Shift+${key}`));
      if (!command) return;
      e.preventDefault();
      command[2]();
    }
    window.addEventListener("keydown", shortcut);
    return () => window.removeEventListener("keydown", shortcut);
  });
  const keys = [...commands.map(([key, name]) => [props.modifier + key, name]),
    ["Enter", "Send or steer · desktop"], ["Shift+Enter", "New line"], ["↑ ↓ / Enter", "Navigate and open a match"],
    ["1–8 / 0", "Pick an option / custom answer"], [props.modifier + "Enter", "Queue next turn · otherwise send or submit"],
    [props.modifier + "Backspace", "Focus Skip from a choice"], ["← →", "Provide or decline a secret"],
    ["Tab / Space", "Move between actions / activate"], ["Esc", "Close or leave editor"]];
  return <Dialog open={props.open} onOpenChange={props.setOpen}>
    <DialogContent className="max-h-[80dvh] overflow-y-auto sm:max-w-md">
      <DialogTitle>Keyboard shortcuts</DialogTitle>
      <div>{keys.map(([key, label]) => <div key={label} className="flex items-center justify-between gap-3 border-b py-1.5 text-[13px] last:border-0">
        {label}<kbd className="shrink-0 rounded bg-secondary px-1.5 py-0.5 text-xs text-subtle">{key}</kbd>
      </div>)}</div>
    </DialogContent>
  </Dialog>;
}
