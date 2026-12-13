import { diffLines } from "diff";
import type { Item } from "./events.ts";

export type ToolStep = Extract<Item, { t: "tool" }>;
export type Step = Extract<Item, { t: "thinking" | "tool" }>;

function fileOf(step: ToolStep) {
  const path = (step.input as { file_path?: unknown } | null)?.file_path;
  return typeof path === "string" ? path : undefined;
}

/** Read's output, `cat -n` style, with any trailing pagination note stripped. */
export function numbered(content: string, expected?: number) {
  const body: string[] = [];
  let start = 1;
  for (const line of content.replace(/\n$/, "").split("\n")) {
    const match = /^\s*(\d+)\t(.*)$/.exec(line);
    if (!match) break;
    if (!body.length) start = Number(match[1]);
    if (expected !== undefined && (Number(match[1]) !== body.length + 1 || line.endsWith("…"))) return;
    body.push(match[2]!);
  }
  if (!body.length || (expected !== undefined && body.length !== expected)) return;
  return { text: body.join("\n"), start };
}

// A Write has no old_string. Only recover it from a complete Read or Write,
// and defer parsing numbered output until an overwrite actually needs it.
export function trackFile(files: Map<string, () => string | undefined>, step: ToolStep, meta: unknown) {
  if (step.name === "Bash") files.clear();
  const path = fileOf(step);
  if (!path || !step.result) return;
  const info = meta as { created?: boolean; lines?: number; from?: number; to?: number } | null;
  const { content, isError } = step.result;
  if (step.name === "Read") {
    if (!isError && info?.from === 1 && info.lines && info.to === info.lines && typeof content === "string")
      files.set(path, () => numbered(content, info.lines)?.text);
    else files.delete(path);
  } else if (step.name === "Write" && !isError) {
    const written = (step.input as { content?: unknown }).content;
    step.before = info?.created === true ? "" : files.get(path)?.();
    files.set(path, () => typeof written === "string" ? written : undefined);
  } else if (step.name === "Edit" || step.name === "Write") files.delete(path);
}

export function summarize(steps: readonly Step[], running: boolean) {
  const files = new Set<string>();
  const active: ToolStep[] = [];
  let calls = 0, failed = 0;
  let latest: ToolStep | undefined;
  for (const step of steps) {
    if (step.t !== "tool") continue;
    calls++;
    if (!step.result) {
      if (running) active.push(step);
    } else if (step.result.isError) failed++;
    else if (step.name === "Write" || step.name === "Edit") {
      const path = fileOf(step);
      if (path) {
        files.add(path);
        latest = step;
      }
    }
  }
  return { calls, failed, files: files.size, latest, active };
}

type Kind = "added" | "removed" | "default";

function lines(value: string, kind: Kind, limit?: number) {
  if (!value) return [];
  return value.replace(/\r?\n$/, "").split(/\r?\n/, limit).map(text => ({ kind, text }));
}

// Only split the first hunk for the preview. Keep the comparison bounded even
// for a complete rewrite; don't manufacture line counts if there's no baseline.
export function changes(before: string | undefined, after: string) {
  const parts = before && after && before.length + after.length < 200_000
    ? diffLines(before, after, { maxEditLength: 256, ignoreNewlineAtEof: true, stripTrailingCr: true }) : undefined;
  let added = 0, removed = 0;
  let minus = "", plus = "";
  if (parts) {
    let first = true;
    for (const part of parts) {
      if (part.removed) {
        removed += part.count;
        if (first) minus = part.value;
      } else if (part.added) {
        added += part.count;
        if (first) plus = part.value;
      } else if (added || removed) first = false;
    }
  } else if (before === "" || (before && !after)) {
    const text = before || after;
    let count = Number(text.length > 0 && !text.endsWith("\n"));
    for (let i = text.indexOf("\n"); i >= 0; i = text.indexOf("\n", i + 1)) count++;
    if (before) { minus = before; removed = count; }
    else { plus = after; added = count; }
  }
  const red = lines(minus, "removed", 4);
  const green = lines(plus, "added", 4);
  const take = Math.min(red.length, Math.max(2, 4 - green.length));
  const preview = added || removed
    ? [...red.slice(0, take), ...green.slice(0, 4 - take)] : lines(after, "default", 4);
  const rows = () => parts
    ? parts.flatMap(p => lines(p.value, p.added ? "added" : p.removed ? "removed" : "default"))
    : [...lines(before ?? "", "removed"), ...lines(after, before === undefined ? "default" : "added")];
  return { rows, preview, added, removed };
}
