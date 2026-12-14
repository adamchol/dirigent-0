import { createContext, useContext, useEffect, useRef, useState } from "react";
import { DownloadIcon, FileIcon, PaperclipIcon, XIcon } from "lucide-react";
import { toast } from "sonner";
import { authHeaders, type Who } from "./api.ts";
import type { Attachment } from "./events.ts";

export const AttachmentSession = createContext<{ id: string; who: Who } | null>(null);
const images = ["image/png", "image/jpeg", "image/webp"];
const endpoint = (id: string) => `/api/sessions/${encodeURIComponent(id)}/attachments`;

// Keep drafts local until Send. Only publish the message when every original is durable.
function upload(id: string, who: Who, file: File, progress: (fraction: number) => void, signal: AbortSignal) {
  return new Promise<Attachment>((resolve, reject) => {
    const request = new XMLHttpRequest();
    request.open("POST", `${endpoint(id)}?name=${encodeURIComponent(file.name)}`);
    for (const [k, v] of Object.entries(authHeaders(who))) request.setRequestHeader(k, v);
    request.upload.onprogress = (e) => { if (e.lengthComputable) progress(e.loaded / e.total); };
    request.timeout = 120000;
    request.onerror = request.ontimeout = request.onabort = () => reject(new Error(`Upload failed: ${file.name}`));
    request.onload = () => {
      if (request.status !== 200) return reject(new Error(request.responseText || `Upload failed: ${file.name}`));
      try { resolve(JSON.parse(request.responseText)); } catch (e) { reject(e); }
    };
    signal.addEventListener("abort", () => request.abort(), { once: true });
    request.send(file);
  });
}

function Preview({ file, remove, disabled }: { file: File; remove: () => void; disabled: boolean }) {
  const [url, setUrl] = useState<string>();
  useEffect(() => {
    const src = URL.createObjectURL(file);
    setUrl(src);
    return () => URL.revokeObjectURL(src);
  }, [file]);
  return <div className="relative shrink-0 motion-safe:animate-in motion-safe:fade-in motion-safe:zoom-in-95 motion-safe:slide-in-from-bottom-1 motion-safe:duration-150 motion-safe:ease-out">
    <img className="size-16 rounded border object-contain" src={url} alt={file.name} title={file.name} />
    <button className="absolute top-0 right-0 rounded-full bg-panel p-1" type="button" disabled={disabled} onClick={remove} aria-label={`Remove ${file.name}`}><XIcon className="size-4" /></button>
  </div>;
}

export function useUploads(closed: boolean) {
  const { id, who } = useContext(AttachmentSession)!;
  const [files, setFiles] = useState<File[]>([]);
  const [progress, setProgress] = useState<number>();
  const active = useRef<AbortController | null>(null);
  const picker = useRef<HTMLInputElement>(null);
  const busy = progress !== undefined;
  useEffect(() => () => active.current?.abort(), []);
  function add(list: FileList) {
    if (busy || closed) return;
    const incoming = Array.from(list);
    if (files.length + incoming.length > 8) return toast.error("Attach at most eight images");
    if (incoming.some(f => !images.includes(f.type) || f.size > 10 * 1024 ** 2)) return toast.error("Choose PNG, JPEG or WebP images up to 10 MiB each");
    setFiles([...files, ...incoming]);
  }
  async function send(publish: (refs: Attachment[]) => Promise<boolean>) {
    if (active.current) return false;
    const controller = new AbortController();
    active.current = controller;
    setProgress(0);
    try {
      const refs: Attachment[] = [];
      for (const file of files) {
        refs.push(await upload(id, who, file, (n) => setProgress((refs.length + n) / files.length), controller.signal));
        if (controller.signal.aborted) return false;
      }
      if (!(await publish(refs))) return false;
      setFiles([]);
      return true;
    } catch (e) {
      if (!controller.signal.aborted) toast.error("Not sent", { description: (e as Error).message });
      return false;
    } finally {
      active.current = null;
      setProgress(undefined);
    }
  }
  return {
    busy, send, attached: files.length > 0,
    handlers: {
      onPaste(e: React.ClipboardEvent) {
        if (e.clipboardData.files.length) { e.preventDefault(); add(e.clipboardData.files); }
      },
      onDragOver(e: React.DragEvent) { if (e.dataTransfer.types.includes("Files")) e.preventDefault(); },
      onDrop(e: React.DragEvent) {
        if (e.dataTransfer.files.length) { e.preventDefault(); add(e.dataTransfer.files); }
      },
    },
    previews: <>
      <input hidden ref={picker} type="file" multiple accept={images.join(",")} onChange={e => {
        if (e.target.files) add(e.target.files);
        e.target.value = "";
      }} />
      {files.length > 0 && <div className="mb-2 flex gap-2 overflow-x-auto">
        {files.map((file, i) => <Preview key={i} file={file} disabled={busy} remove={() => setFiles(files.filter((_, n) => n !== i))} />)}
      </div>}
      {busy && files.length > 0 && <progress aria-label="Uploading images" value={progress} max={1} className="h-1 w-full" />}
    </>,
    button: <button id="attachments" type="button" disabled={closed || busy} aria-label="Attach images" title="Attach images" className="rounded-full p-2 text-muted-foreground hover:bg-accent hover:text-strong" onClick={() => picker.current?.click()}><PaperclipIcon className="size-4" /></button>,
  };
}

export function Gallery({ files }: { files?: Attachment[] }) {
  if (!Array.isArray(files) || !files.length) return null;
  return <div className="grid w-full min-w-0 gap-2 [grid-template-columns:repeat(auto-fit,minmax(min(100%,16rem),1fr))]">
    {files.slice(0, 8).map((file, i) => file && /^[0-9a-f]{64}$/.test(file.sha256) && typeof file.name === "string" &&
      typeof file.size === "number" && (file.caption == null || typeof file.caption === "string") && <Card key={`${file.sha256}-${i}`} file={file} />)}
  </div>;
}

function Card({ file }: { file: Attachment }) {
  const { id, who } = useContext(AttachmentSession)!;
  const image = images.includes(file.media_type);
  const card = useRef<HTMLElement>(null);
  const [visible, setVisible] = useState(false);
  const [src, setSrc] = useState<string>();
  const [failed, setFailed] = useState(false);
  const [open, setOpen] = useState(false);
  const url = `${endpoint(id)}/${file.sha256}`;
  useEffect(() => {
    if (!image) return;
    const observer = new IntersectionObserver(([entry]) => setVisible(!!entry?.isIntersecting), { rootMargin: "400px" });
    observer.observe(card.current!);
    return () => observer.disconnect();
  }, [image]);
  useEffect(() => {
    if (!visible && !open) return;
    const controller = new AbortController();
    let object: string | undefined;
    setFailed(false);
    fetch(`${url}?thumbnail=true`, { headers: authHeaders(who), signal: controller.signal }).then(async res => {
      if (!res.ok) throw new Error();
      const blob = await res.blob();
      if (controller.signal.aborted) return;
      object = URL.createObjectURL(blob.slice(0, blob.size, "image/png"));
      setSrc(object);
    }).catch(() => { if (!controller.signal.aborted) setFailed(true); });
    return () => { controller.abort(); if (object) URL.revokeObjectURL(object); setSrc(undefined); };
  }, [url, who.token, who.user, visible || open, file.media_type]);
  async function download() {
    try {
      const res = await fetch(url, { headers: authHeaders(who) });
      if (!res.ok) throw new Error();
      const link = document.createElement("a");
      link.href = URL.createObjectURL(await res.blob());
      link.download = file.name.replace(/[\\/\x00-\x1f\u202a-\u202e]/g, "_");
      link.click();
      setTimeout(() => URL.revokeObjectURL(link.href), 60000);
    } catch { toast.error(`Could not download ${file.name}`); }
  }
  return <figure ref={card} className="min-w-0 rounded-lg border bg-panel p-2 text-xs">
    {image && <button className="block max-h-96 w-full cursor-zoom-in overflow-hidden rounded" type="button" disabled={!src} onClick={() => setOpen(true)} style={{ aspectRatio: `${file.width} / ${file.height}` }}>
      {failed ? "Preview unavailable" : src && <img className="size-full object-contain" src={src} alt={file.caption || file.name} onError={() => setFailed(true)} />}
    </button>}
    <figcaption className="break-words text-strong">{file.caption}</figcaption>
    <button type="button" onClick={download} title={`Download ${file.name}`} className="flex w-full items-center gap-2 py-1 text-muted-foreground hover:text-strong">
      {!image && <FileIcon className="size-4" />}<span className="min-w-0 flex-1 truncate text-left">{file.name}</span>
      {file.size < 1048576 ? `${Math.ceil(file.size / 1024)} KiB` : `${(file.size / 1048576).toFixed(1)} MiB`}<DownloadIcon className="size-4" />
    </button>
    {open && src && <Viewer src={src} file={file} close={() => setOpen(false)} download={download} />}
  </figure>;
}

function Viewer({ src, file, close, download }: { src: string; file: Attachment; close: () => void; download: () => void }) {
  const { id, who } = useContext(AttachmentSession)!;
  const [original, setOriginal] = useState<string>();
  useEffect(() => {
    const controller = new AbortController();
    let object: string | undefined;
    fetch(`${endpoint(id)}/${file.sha256}`, { headers: authHeaders(who), signal: controller.signal }).then(async res => {
      if (!res.ok) throw new Error();
      const blob = await res.blob();
      if (controller.signal.aborted) return;
      object = URL.createObjectURL(blob.slice(0, blob.size, file.media_type));
      setOriginal(object);
    }).catch(() => { if (!controller.signal.aborted) toast.error("Original unavailable; showing preview"); });
    return () => { controller.abort(); if (object) URL.revokeObjectURL(object); };
  }, [id, file.sha256, file.media_type, who.user, who.token]);
  const dialog = useRef<HTMLDialogElement>(null);
  const [zoom, setZoom] = useState(1);
  useEffect(() => { dialog.current?.showModal(); }, []);
  return <dialog ref={dialog} onClose={close} className="m-auto h-[92dvh] w-[96vw] rounded-lg bg-panel text-strong backdrop:bg-black/70">
    <div className="flex h-12 items-center gap-4 px-4 text-sm">
      <span className="min-w-0 flex-1 truncate">{file.caption || file.name}</span>
      <button type="button" aria-label="Zoom out" onClick={() => setZoom(Math.max(1, zoom / 2))}>−</button>{zoom}×
      <button type="button" aria-label="Zoom in" onClick={() => setZoom(Math.min(8, zoom * 2))}>+</button>
      <button type="button" aria-label="Download original" onClick={download}><DownloadIcon className="size-4" /></button>
      <button type="button" aria-label="Close" onClick={close}><XIcon className="size-4" /></button>
    </div>
    <div className="h-[calc(100%-3rem)] cursor-grab overflow-auto" onPointerDown={e => { if (e.pointerType === "mouse") e.currentTarget.setPointerCapture(e.pointerId); }} onPointerMove={e => {
      if (e.pointerType === "mouse" && e.buttons === 1) e.currentTarget.scrollBy(-e.movementX, -e.movementY);
    }}>
      <img src={original ?? src} alt={file.name} draggable={false} className="max-w-none object-contain" style={{ width: `${zoom * 100}%`, height: `${zoom * 100}%` }} />
    </div>
  </dialog>;
}
