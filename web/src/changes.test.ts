import { expect, test } from "bun:test";
import { changes, summarize, trackFile, type ToolStep } from "./changes.ts";

function tool(name: string, key: string, file_path = "file"): ToolStep {
  return { t: "tool", key, name, input: { file_path, content: "new" }, result: { content: "ok", isError: false } };
}

test("a stack counts distinct edited files, not failed or running attempts", () => {
  const latest = tool("Edit", "2");
  const failed = tool("Edit", "3", "other");
  failed.result!.isError = true;
  const live = tool("Bash", "4");
  delete live.result;
  const steps = [tool("Write", "1"), latest, failed, live, { t: "thinking" as const, key: "5", text: "" }];
  expect(summarize(steps, true)).toEqual({ calls: 4, files: 1, failed: 1, latest, active: [live] });
  expect(summarize(steps, false).active).toEqual([]);
});

test("preview skips shared context, caps both sides together and handles deletion", () => {
  const diff = changes("head\na\nb\nc\ntail", "head\nd\ne\nf\ntail");
  expect(diff).toMatchObject({ added: 3, removed: 3 });
  expect(diff.preview.map(l => l.text)).toEqual(["a", "b", "d", "e"]);
  expect(changes("old", "").preview).toEqual([{ kind: "removed", text: "old" }]);
  expect(changes("", "new\n").added).toBe(1);
  expect(changes(undefined, "new").added).toBe(0);
});

test("a peek shows one hunk but counts the full edit, preserving context when opened", () => {
  const diff = changes("a\nb\nc\n", "A\nb\nC\n");
  expect(diff).toMatchObject({ added: 2, removed: 2 });
  expect(diff.preview.map(l => l.text)).toEqual(["a", "A"]);
  expect(diff.rows().map(l => l.text)).toEqual(["a", "A", "b", "c", "C"]);
  const large = "abc\n".repeat(60_000);
  expect(changes("", large).added).toBe(60_000);
  expect(changes("old", large).preview.map(l => l.kind)).toEqual(Array(4).fill("default"));
});

test("overwrites only use a known previous file, never a partial read", () => {
  const files = new Map<string, () => string | undefined>();
  const read = tool("Read", "1");
  read.result!.content = "     1\tbefore\n";
  const write = tool("Write", "2");
  trackFile(files, read, { from: 1, to: 1, lines: 2 });
  trackFile(files, write, { created: false });
  expect(write.before).toBeUndefined();
  trackFile(files, read, { from: 1, to: 1, lines: 1 });
  trackFile(files, write, { created: false });
  expect(write.before).toBe("before");
  trackFile(files, write, { created: false });
  expect(write.before).toBe("new");
  trackFile(files, tool("Bash", "3"), null);
  trackFile(files, write, { created: false });
  expect(write.before).toBeUndefined();
  trackFile(files, write, { created: true });
  expect(write.before).toBe("");
});
