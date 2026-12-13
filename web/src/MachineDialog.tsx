/** A session's machine: the shared fields and the composer form. */
import { useEffect, useState } from "react";
import { toast } from "sonner";

import { Button } from "@/components/ui/button";
import { PopoverTitle, PopoverDescription } from "@/components/ui/popover";
import { Field, FieldLabel } from "@/components/ui/field";
import { InputGroup, InputGroupAddon, InputGroupInput } from "@/components/ui/input-group";
import { Spinner } from "@/components/ui/spinner";
import * as api from "./api.ts";
import type { Machines, Resources, SessionInfo, Who } from "./api.ts";
import * as machine from "./machine.ts";

const PARTS: { part: keyof Resources; label: string; unit: string }[] = [
  { part: "cpu", label: "Cores", unit: "CPU" },
  { part: "memory", label: "Memory", unit: "GiB" },
  { part: "disk", label: "Disk", unit: "GiB" },
];

/** A machine's parts, as typed (`shown`), within `limits` and at least `min`. */
export function MachineFields(props: {
  shown: (part: keyof Resources) => string;
  type: (part: keyof Resources, value: string) => void;
  limits: Partial<Resources>;
  min?: Partial<Resources>;
}) {
  return (
    <div className="grid grid-cols-3 gap-2">
      {PARTS.map((m) => (
        <Field key={m.part}>
          <FieldLabel htmlFor={`machine-${m.part}`}>{m.label}</FieldLabel>
          <InputGroup>
            <InputGroupInput
              id={`machine-${m.part}`}
              type="number"
              className="min-w-0 px-2 [appearance:textfield] [&::-webkit-inner-spin-button]:appearance-none"
              inputMode="numeric"
              min={props.min?.[m.part] ?? 1}
              max={props.limits[m.part]}
              value={props.shown(m.part)}
              onChange={(e) => props.type(m.part, e.target.value)}
            />
            <InputGroupAddon align="inline-end" className="pr-2 text-xs">{m.unit}</InputGroupAddon>
          </InputGroup>
        </Field>
      ))}
    </div>
  );
}

/** Changing `info`'s machine: an idle session starts on it next; an active one moves to it once
 * its turn is done. Its disk only grows. */
export function MachineForm(props: { info: SessionInfo; who: Who; changed: () => void; close: () => void }) {
  const { info } = props;
  const [machines, setMachines] = useState<Machines | null>(null);
  const [typed, setTyped] = useState<Partial<Record<keyof Resources, string>>>({});
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    api.machines(props.who).then(setMachines, () => setFailed(true));
  }, [props.who]);
  // control's: its own, or the cluster's default as it is now
  const current = info.spec.resources ?? machines?.defaults;
  const shown = (part: keyof Resources) => typed[part] ?? String(current?.[part] ?? "");
  const chosen: Resources = { cpu: Number(shown("cpu")), memory: Number(shown("memory")), disk: Number(shown("disk")) };
  const same = current !== undefined && machine.same(chosen, current);
  const active = api.state(info) !== "idle";

  async function submit(e: React.FormEvent) {
    e.preventDefault();
    if (busy || same || !machines || !current) return;
    const wrong =
      machine.wrong(chosen, machines.limits) ??
      (chosen.disk < current.disk ? `Disk: at least ${current.disk}, its workspace's now.` : null);
    if (wrong) {
      toast.error("Not that machine", { description: wrong });
      return;
    }
    setBusy(true);
    try {
      const moves = await api.setMachine(props.who, info.id, chosen);
      toast.success(moves ? "Moves to the new machine after its turn" : "Starts on the new machine next", {
        description: machine.summary(chosen),
      });
      props.changed();
      props.close();
    } catch (err) {
      toast.error("Not changed", { description: (err as Error).message });
    } finally {
      setBusy(false);
    }
  }

  return (
    <form onSubmit={submit} className="flex flex-col gap-3">
      <PopoverTitle>Machine</PopoverTitle>
      {machines && current ? (
        <MachineFields
          shown={shown}
          type={(part, value) => setTyped((t) => ({ ...t, [part]: value }))}
          limits={machines.limits}
          min={{ disk: current.disk }}
        />
      ) : failed ? <p role="alert">Could not load machine limits.</p> : <Spinner />}
      <PopoverDescription className="text-xs">
        {active ? "After this turn, the session moves with its checkpointed workspace." : "Changes apply on the next start."} Disk size can only increase.
      </PopoverDescription>
      <Button type="submit" size="sm" className="self-end" disabled={busy || same || !machines}>
        {busy && <Spinner />} {active ? "Move" : "Change"}
      </Button>
    </form>
  );
}
