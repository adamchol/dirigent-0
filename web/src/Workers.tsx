import { useEffect, useState } from "react";
import { PlusIcon, RefreshCwIcon, XIcon } from "lucide-react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { Field, FieldDescription, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import * as api from "./api.ts";
import { MachineForm } from "./MachineDialog.tsx";

const { placementKey: key, placements: choices } = api;

export function Environment(props: {
  env: api.Environments; value: api.Placement; change: (p: api.Placement) => void; creating?: boolean;
}) {
  const { env, value, change } = props;
  const options = choices(env);
  const worker = env.workers.find(w => w.id === value.environment);
  const native = value.execution?.runtime === "native";
  const current = key(value);
  const unavailable = !options.some(o => o.value === current);
  const directory = value.execution?.directory;
  if (options.length === 1 && current === "cluster" && !unavailable) return null;
  return <Field>
    <FieldLabel>Environment</FieldLabel>
    <Select items={options} value={current} onValueChange={v => {
      const choice = options.find(o => o.value === v);
      if (choice) change(choice.placement);
    }}>
      <SelectTrigger aria-label="Environment" className="w-full"><SelectValue>{unavailable ? (worker?.name ?? "Unavailable") : undefined}</SelectValue></SelectTrigger>
      <SelectContent>
        {options.map(o => <SelectItem key={o.value} value={o.value}>{o.label}</SelectItem>)}
      </SelectContent>
    </Select>
    {worker && <FieldDescription>{!worker.online ? "Offline" : worker.draining ? "Draining" :
      [worker.os === "macos" ? "macOS" : worker.os, worker.arch, `${worker.busy}/${worker.slots} busy`, ...worker.labels ?? []].join(" · ")}</FieldDescription>}
    {native && props.creating && worker?.directories && <Input aria-label="Existing directory" placeholder="Managed directory, or /path/to/project" value={directory ?? ""}
      onChange={e => change({ ...value, execution: { runtime: "native", directory: e.target.value || undefined } })} />}
    {native ? <FieldDescription>Runs as your OS user, without isolation. {directory && "Works in place, without cloning, sync or checkpoints."}</FieldDescription>
      : current === "container:" && <FieldDescription>Chooses a compatible worker, preferring an existing workspace.</FieldDescription>}
  </Field>;
}

export function EnvironmentForm(props: { info: api.SessionInfo; who: api.Who; changed: () => void; close: () => void }) {
  const [env, setEnv] = useState<api.Environments>();
  const { info } = props;
  const [value, setValue] = useState<api.Placement>({ environment: info.environment, execution: info.execution });
  useEffect(() => { api.environments(props.who).then(setEnv, e => toast.error(e.message)); }, [props.who]);
  const worker = env?.workers.find(w => w.id === (info.worker ?? info.environment));
  const moving = key(value) !== key(info);
  const fixed = !!info.player || !!info.execution?.directory || info.recovering;
  async function move() {
    try {
      await api.placeOn(props.who, info.id, value);
      props.changed(); props.close();
    } catch (e) { toast.error((e as Error).message); }
  }
  return <div className="flex flex-col gap-4">
    {fixed ? <div className="space-y-1">
      <div className="font-medium">{worker?.name ?? (info.execution ? "Worker" : "Cluster")}</div>
      <p className="break-all text-xs text-muted-foreground">{info.execution?.directory ?? (info.recovering ? "Waiting to resume" : "Stop to change environments.")}</p>
    </div> : env && <Environment env={env} value={value} change={setValue} />}
    {moving ? <Button size="sm" onClick={move}>Change environment</Button> : info.execution?.runtime !== "native" && <MachineForm {...props} />}
  </div>;
}

export function Workers({ who }: { who: api.Who }) {
  const [workers, setWorkers] = useState<api.Worker[]>([]);
  const [pairing, setPairing] = useState(false);
  const [code, setCode] = useState("");
  const refresh = () => api.environments(who).then(e => setWorkers(e.workers), e => toast.error(e.message));
  useEffect(() => { void refresh(); }, [who]);
  async function update(w: api.Worker, draining: boolean | null) {
    if (draining === null && !confirm(`Revoke ${w.name}? Running sessions on this worker will lose access.`)) return;
    try { await api.updateWorker(who, w.id, draining); await refresh(); } catch (e) { toast.error((e as Error).message); }
  }
  async function approve() {
    try {
      await api.approveWorker(who, code.trim()); setCode(""); setPairing(false);
      toast.success("Approved. Confirm in your terminal, then refresh Workers.");
    } catch (e) { toast.error((e as Error).message); }
  }
  return <section className="flex flex-col gap-2 text-sm">
    <div className="flex items-center gap-1"><span className="mr-auto font-medium">Workers</span>
      <Button variant="ghost" size="sm" onClick={refresh} aria-label="Refresh workers"><RefreshCwIcon /></Button>
      <Button variant="outline" size="sm" onClick={() => setPairing(!pairing)}><PlusIcon /> Pair</Button>
    </div>
    {pairing && <div className="space-y-2 rounded-xl border p-3">
      <p className="text-xs text-muted-foreground">On a machine you trust, run</p>
      <code className="block select-all break-all text-xs">dirigent worker up --url {location.origin}</code>
      <div className="flex gap-2"><Input placeholder="Pairing code" aria-label="Pairing code" autoComplete="off" value={code} onChange={e => setCode(e.target.value)} />
        <Button size="sm" disabled={!/^[a-f0-9]{64}$/.test(code.trim())} onClick={approve}>Approve</Button></div>
    </div>}
    {!workers.length && !pairing && <p className="text-xs text-muted-foreground">Connect a computer to run sessions on it.</p>}
    {workers.map(w => <div key={w.id} className="flex items-center gap-2">
      <span className={`size-2 shrink-0 rounded-full ${!w.online ? "bg-muted-foreground/40" : w.draining ? "bg-amber-500" : "bg-emerald-500"}`} />
      <div className="min-w-0 flex-1"><div className="truncate" title={w.id}>{w.name}</div>
        <div className="text-xs text-muted-foreground">{[w.shared && "Shared", w.temporary && "Temporary", w.once && "Once", !w.online ? "Offline" : w.draining ? "Draining" : `${w.busy}/${w.slots} busy`, w.container && "Container", w.native && "Native"].filter(Boolean).join(" · ")}</div>
      </div>
      {w.mine && <><Button size="sm" variant="ghost" onClick={() => update(w, !w.draining)}>{w.draining ? "Resume" : "Drain"}</Button>
        <Button size="sm" variant="ghost" aria-label={`Revoke ${w.name}`} onClick={() => update(w, null)}><XIcon /></Button></>}
    </div>)}
  </section>;
}
