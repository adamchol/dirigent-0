import { expect, test } from "bun:test";
import { previewText, score } from "./search.ts";

test("search favors titles, matches abbreviations and requires every term", () => {
  expect(score("CI", ["CI tasks"])).toBeGreaterThan(score("ci", ["other", "", "", "CI tasks"]));
  expect(score("kbrnt dir", ["Kubernetes", "Dirigent"])).toBeGreaterThan(0);
  expect(score("ci rust", ["CI tasks", "TypeScript"])).toBe(-1);
  expect(score("ab", ["a long paragraph before b"])).toBe(-1);
});

test("preview excludes thought and raw tool arguments", () => {
  const content = [{ type: "thinking", text: "ignored" }, { type: "tool_call", name: "Bash", input: { command: "ignored" } }, { type: "text", text: "Ready" }];
  expect(previewText({ session_id: "s", offset: 2, kind: "assistant_message", data: JSON.stringify({ content }) })).toBe("Ready");
});
