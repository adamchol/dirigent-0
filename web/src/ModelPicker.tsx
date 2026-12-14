/** Who pays, which model, how hard it thinks: a session's settings, as it's made or switched. */
import { useEffect, useState } from "react";
import { toast } from "sonner";

import { Button } from "@/components/ui/button";
import { PopoverTitle, PopoverDescription } from "@/components/ui/popover";
import { Field, FieldDescription, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Spinner } from "@/components/ui/spinner";
import * as api from "./api.ts";
import type { Effort, Me, Model, ModelSettings, Provider, SessionInfo, Who } from "./api.ts";
import { linked } from "./Link.tsx";

const EFFORTS: { value: Effort | "none"; label: string }[] = [
  { value: "none", label: "No thinking" },
  { value: "low", label: "Low" },
  { value: "medium", label: "Medium" },
  { value: "high", label: "High" },
  { value: "max", label: "Max" },
];

const PROVIDERS: { value: Provider; label: string }[] = [
  { value: "anthropic", label: "Anthropic API" },
  { value: "chatgpt", label: "ChatGPT plan" },
];

/** A new session's model, on Anthropic. */
export const CLAUDE = "claude-sonnet-5";

export const DEFAULT_SETTINGS: ModelSettings = { model: CLAUDE, effort: "medium", provider: "anthropic" };

export function ModelPicker(props: {
  who: Who;
  me: Me | null;
  /** While it's shown: the plan's models are listed then. */
  open: boolean;
  value: ModelSettings;
  onChange: (s: ModelSettings) => void;
  /** Link a ChatGPT plan. */
  connect: () => void;
}) {
  const [models, setModels] = useState<Model[] | null>(null);
  const { value, onChange, who, open } = props;
  const plan = linked(props.me);

  // the plan's models, once it's chosen: the first, unless one of them is
  useEffect(() => {
    if (value.provider !== "chatgpt" || !open) return;
    let gone = false;
    api.models(who).then(
      (list) => {
        if (gone) return;
        setModels(list);
        if (!list.some((x) => x.slug === value.model)) onChange({ ...value, model: list[0]?.slug ?? "" });
      },
      (err) => !gone && toast.error("The plan's models aren't listed", { description: (err as Error).message }),
    );
    return () => {
      gone = true;
    };
    // listed again only when the provider or who asks changes
  }, [value.provider, open, who]);

  function choose(p: Provider) {
    if (p === value.provider) return;
    onChange({ ...value, provider: p, model: p === "anthropic" ? CLAUDE : "" });
  }

  return (
    <>
      <Field>
        <FieldLabel htmlFor="model-provider">Paid with</FieldLabel>
        <Select items={PROVIDERS} value={value.provider} onValueChange={(v) => v && choose(v as Provider)}>
          <SelectTrigger id="model-provider" className="w-full">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            {PROVIDERS.map((p) => (
              <SelectItem key={p.value} value={p.value} disabled={p.value === "chatgpt" && !plan}>
                {p.label}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
        {!plan && (
          <FieldDescription>
            {props.me?.chatgpt?.broken ? "Your ChatGPT link is broken: " : "No ChatGPT plan is linked: "}
            <button type="button" className="text-primary-text hover:underline" onClick={props.connect}>
              link it
            </button>
            .
          </FieldDescription>
        )}
      </Field>
      <div className="grid gap-3 sm:grid-cols-[minmax(0,1fr)_min(38%,10rem)]">
        <Field>
          <FieldLabel htmlFor="model-name">Model</FieldLabel>
          {value.provider === "chatgpt" ? (
            <Select
              items={(models ?? []).map((m) => ({ value: m.slug, label: m.display_name }))}
              value={value.model}
              onValueChange={(v) => v && onChange({ ...value, model: v as string })}
            >
              <SelectTrigger className="w-full" id="model-name" disabled={!models}>
                <SelectValue placeholder={models ? "No models" : "Listing…"} />
              </SelectTrigger>
              <SelectContent>
                {(models ?? []).map((m) => (
                  <SelectItem key={m.slug} value={m.slug}>
                    {m.display_name}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          ) : (
            <Input id="model-name" value={value.model} onChange={(e) => onChange({ ...value, model: e.target.value })} required />
          )}
        </Field>
        <Field>
          <FieldLabel htmlFor="model-effort">Thinking</FieldLabel>
          <Select
            items={EFFORTS}
            value={value.effort ?? "none"}
            onValueChange={(v) => v && onChange({ ...value, effort: v === "none" ? null : (v as Effort) })}
          >
            <SelectTrigger id="model-effort" className="w-full">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {EFFORTS.map((e) => (
                <SelectItem key={e.value} value={e.value}>
                  {e.label}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </Field>
      </div>
      <Field>
        <FieldLabel htmlFor="model-context">Context budget</FieldLabel>
        <Select value={String(value.context_limit ?? "auto")}
          onValueChange={(v) => v && onChange({ ...value, context_limit: v === "auto" ? undefined : Number(v) })}>
          <SelectTrigger id="model-context" className="w-full">
            <SelectValue>{value.context_limit ? `Up to ${value.context_limit.toLocaleString()} tokens` : "Auto · full window"}</SelectValue>
          </SelectTrigger>
          <SelectContent>
            <SelectItem value="auto">Auto · full window</SelectItem>
            {[100_000, 200_000, 272_000, 400_000, 600_000].map(n => (
              <SelectItem key={n} value={String(n)}>Up to {n.toLocaleString()} tokens</SelectItem>
            ))}
          </SelectContent>
        </Select>
        <FieldDescription>Auto uses the largest advertised window, but compacts earlier on ChatGPT after repeated low cache reuse. Set a budget for a fixed threshold.</FieldDescription>
      </Field>
    </>
  );
}

/** Switch a session, its owner's, to another model, effort or provider: running, it takes them
 * from its next model call; idle, its next player starts with them. */
export function ModelForm(props: {
  info: SessionInfo;
  who: Who;
  me: Me | null;
  connect: () => void;
  changed: () => void;
  close: () => void;
}) {
  const { info } = props;
  const [value, setValue] = useState(() => api.settingsOf(info));
  const [busy, setBusy] = useState(false);
  const same = JSON.stringify(api.settingsOf(info)) === JSON.stringify(value);

  async function submit(e: React.FormEvent) {
    e.preventDefault();
    if (busy || same || !value.model.trim()) return;
    setBusy(true);
    try {
      await api.setModel(props.who, info.id, value);
      toast.success(`Now ${api.settingsLine(value)}`);
      props.changed();
      props.close();
    } catch (err) {
      toast.error("Not switched", { description: (err as Error).message });
    } finally {
      setBusy(false);
    }
  }

  return (
    <form onSubmit={submit} className="flex flex-col gap-3">
      <PopoverTitle className="sr-only">Change model</PopoverTitle>
      <ModelPicker who={props.who} me={props.me} open value={value} onChange={setValue}
        connect={() => { props.close(); props.connect(); }} />
      <PopoverDescription className="text-xs">
        Applies from the next call. Switching models can reset caching; switching providers also resets thinking.
      </PopoverDescription>
      <Button type="submit" size="sm" className="self-end" disabled={busy || same || !value.model.trim()}>
        {busy && <Spinner />} Switch
      </Button>
    </form>
  );
}
