import { expect, test } from "bun:test";
import { cost, dollars, Meter, priorMeter, prompt } from "./usage.ts";

const usage = { input: 10000, output: 1000, cache_read: 90000, cache_write: 0 };

test("standard input, output, cache hits and 5-minute writes are disjoint", () => {
  expect(cost("gpt-5.5", usage)).toBeCloseTo(0.125);
  expect(cost("claude-sonnet-5", { ...usage, cache_write: 1000 })).toBeCloseTo(0.0505);
  expect(cost("unknown", usage)).toBeUndefined();
  expect(cost("gpt-5.5", { ...usage, cache_read: 263000 })).toBeCloseTo(0.408);
  expect(cost("claude-haiku-5-5", usage)).toBeCloseTo(0.0024);
  expect(cost("claude-haiku-5-5", { ...usage, cache_write: 1 })).toBeCloseTo(0.012, 5);
});

test("session includes earlier pages and summary calls, never their contexts; per-call overrides survive mid-call switches", () => {
  const row = (kind: string, data: unknown) => ({ kind, data: JSON.stringify(data) });
  const prior = priorMeter([
    row("player_attached", { settings: { model: "gpt-5.5", provider: "chatgpt" } }),
    row("assistant_message", { usage }),
    row("model_changed", { settings: { model: "claude-sonnet-5", provider: "anthropic" } }),
    row("compacted", { usage, call: { model: "gpt-5.5", context_window: 500000 } }),
  ]);
  expect(prior.context).toBeUndefined();
  const meter = new Meter(prior);
  meter.observe({kind: "turn_started", data: { input: "x" }});
  const data = { usage, content: [], stop_reason: {reason: "end_turn"} };
  meter.observe({kind: "assistant_message", data});
  expect(meter.context).toMatchObject({ used: 101000, window: 200000, compactAt: 170000, assumed: true });
  meter.observe({kind: "assistant_message", data: { ...data, call: { model: "gpt-5.5", context_window: 500000, compact_at: 450000 } }});
  expect(meter.context).toMatchObject({ used: 101000, window: 500000, compactAt: 450000, assumed: false });
  expect(prompt(meter.session)).toBe(400000);
  expect(meter.session.usd).toBeCloseTo(0.423);
  expect(meter.turn.usd).toBeCloseTo(0.173);
  expect(prior.session.calls).toBe(2);
});

test("the last reply keeps its window source and any binding cap", () => {
  const meter = new Meter();
  const data = { usage, content: [], stop_reason: {reason: "end_turn"} };
  const model = "gpt-6.3-astra";
  meter.observe({kind: "assistant_message", data: { ...data, call: { model, context_window: 400000, compact_at: 360000, window_source: "provider", uncapped_window: 1050000 } }});
  expect(meter.context).toMatchObject({ window: 400000, source: "provider", uncapped: 1050000 });
  meter.observe({kind: "assistant_message", data: { ...data, call: { model, context_window: 1050000, compact_at: 829800, window_source: "fallback" } }});
  expect(meter.context).toMatchObject({ window: 1050000, source: "fallback", compactAt: 829800 });
  expect(meter.context?.uncapped).toBeUndefined();
});

test("imported calls contribute usage but don't measure the new prompt", () => {
  const meter = priorMeter([
    { kind: "assistant_message", data: JSON.stringify({ usage }) },
    { kind: "imported", data: "{}" },
  ]);
  expect(meter.context).toBeUndefined();
  expect(prompt(meter.session)).toBe(100000);
});

test("missing pricing never shows a zero bill or a complete total", () => {
  const meter = new Meter();
  const data = { usage, content: [], stop_reason: {reason: "end_turn"} };
  meter.observe({kind: "assistant_message", data});
  expect(dollars(meter.session)).toBe("Unavailable");
  meter.observe({kind: "assistant_message", data: { ...data, call: { model: "gpt-5.5", context_window: 272000 } }});
  expect(dollars(meter.session)).toContain("Partial");
});
