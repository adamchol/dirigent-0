import type { EventRow } from "./events.ts";

// Prefer an exact substring, then a short subsequence. Don't match letters scattered across paragraphs.
export function score(query: string, fields: string[]) {
  if (!query.trim()) return 0;
  const values = fields.map(s => s.toLowerCase());
  let total = 0;
  for (const word of query.toLowerCase().split(/\s+/).filter(Boolean)) {
    let best = 0;
    values.forEach((value, i) => {
      const at = value.indexOf(word);
      if (at >= 0) {
        best = Math.max(best, (at === 0 ? 100 : 85) - i * 8);
        return;
      }
      if (word.length < 2) return;
      for (let start = value.indexOf(word[0]!); start >= 0; start = value.indexOf(word[0]!, start + 1)) {
        let j = 1;
        let end = start + 1;
        while (j < word.length && end < value.length && end - start < word.length + Math.min(12, word.length)) {
          if (value[end++] === word[j]) j++;
        }
        if (j === word.length) best = Math.max(best, 65 - i * 7 - (end - start - word.length) * 2);
      }
    });
    if (!best) return -1;
    total += best;
  }
  return total;
}

export type Excerpt = Pick<EventRow, "session_id" | "offset" | "kind" | "data">;

export function previewText(row: Excerpt): string {
  try {
    const data = JSON.parse(row.data);
    if (row.kind !== "assistant_message") return typeof data.text === "string" ? data.text : "";
    return data.content.flatMap((b: { type: string; text?: string; name?: string; input?: any }) => {
      if (b.type === "text") return [b.text];
      if (b.type === "tool_call" && b.name === "ask_user") return b.input.questions.map((q: { question: string }) => q.question);
      if (b.type === "tool_call" && b.name === "request_secret") return [b.input.name, b.input.why];
      return [];
    }).join("\n");
  } catch {
    return "";
  }
}
