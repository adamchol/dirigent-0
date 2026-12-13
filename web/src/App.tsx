// The page: a top bar with the session picked (its id in the URL's hash) and its controls, the
// sessions control has (the sidebar), and the session picked, whose log is read live through chlive.
// Who looks depends on control's auth: in `declared`
// (dev), the user chosen in the account menu; in `oidc`, whoever signed in with Google.

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { LiveClient, defaultUrl } from "@chlive/client";
import { LiveClientProvider } from "@chlive/client/react";
import { AnimatePresence, motion } from "motion/react";
import { ChevronsUpDownIcon, GitPullRequestIcon, InfoIcon, KeyRoundIcon, LinkIcon, LockKeyholeIcon, LogOutIcon, MenuIcon, MonitorIcon, MoonIcon, PlusIcon, SettingsIcon, SunIcon, UserRoundPenIcon, WaypointsIcon } from "lucide-react";

import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Avatar, AvatarFallback } from "@/components/ui/avatar";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Empty, EmptyContent, EmptyDescription, EmptyHeader, EmptyMedia, EmptyTitle } from "@/components/ui/empty";
import { InputGroup, InputGroupAddon, InputGroupButton, InputGroupInput } from "@/components/ui/input-group";
import { Sheet, SheetContent, SheetTitle } from "@/components/ui/sheet";
import { Toaster } from "@/components/ui/sonner";
import { Spinner } from "@/components/ui/spinner";
import { TooltipProvider } from "@/components/ui/tooltip";
import { ThemeProvider, useTheme, type Theme } from "@/lib/theme";
import { cn } from "@/lib/utils";
import * as api from "./api.ts";
import type { SessionInfo, Who } from "./api.ts";
import { ChatGptDialog, useMe } from "./Link.tsx";
import { useGoogle } from "./Login.tsx";
import { Session, Viewers, type LiveStatus } from "./Session.tsx";
import { RenameDialog, useTitles } from "./Rename.tsx";
import { SyncDialog } from "./Sync.tsx";
import { AnthropicKeyDialog } from "./Keys.tsx";
import { connectGithub, GithubDialog, useGithubReturn } from "./GitHub.tsx";
import { SecretsDialog } from "./Secrets.tsx";
import { AboutDialog } from "./About.tsx";
import { SettingsDialog, useSettings } from "./Settings.tsx";
import { DeleteDialog, NewSession, SessionMenu, SessionsSidebar, useSessions } from "./Sessions.tsx";
import { PanelLeftIcon, SearchIcon } from "lucide-react";
import { SessionFinder } from "./SessionFinder.tsx";
import { Shortcuts } from "./Shortcuts.tsx";

export function App() {
  return (
    <ThemeProvider>
      <TooltipProvider>
        <Root />
        <Toaster position="top-right" />
      </TooltipProvider>
    </ThemeProvider>
  );
}

function Root() {
  const [auth, setAuth] = useState<api.Auth | null>(null);
  const [error, setError] = useState("");
  useEffect(() => {
    api.auth().then(setAuth, (e) => setError((e as Error).message));
  }, []);
  if (error)
    return (
      <Centered>
        <Alert variant="destructive" className="max-w-md border-0 bg-panel">
          <AlertTitle>Control is unreachable</AlertTitle>
          <AlertDescription>{error}</AlertDescription>
        </Alert>
      </Centered>
    );
  if (!auth)
    return (
      <Centered>
        <Spinner className="size-5 text-muted-foreground" />
      </Centered>
    );
  return auth.mode === "oidc" ? <SignedIn clientId={auth.google_client_id} /> : <Declared />;
}

function Centered({ children }: { children: React.ReactNode }) {
  return <div className="flex min-h-svh items-center justify-center bg-background p-6">{children}</div>;
}


/** A connection to chlive as `who`, closed when they change (not when their token's renewed:
 * the client asks for the latest one). */
function useClient(who: Who): LiveClient | null {
  const latest = useRef(who);
  latest.current = who;
  const [client, setClient] = useState<LiveClient | null>(null);
  useEffect(() => {
    const c = new LiveClient({
      url: defaultUrl(),
      user: who.user,
      token: () => api.token(latest.current),
      cache: false,
      // the user's messages show at once, placed by chlive-core (WebAssembly) where chlive will
      // put them
      optimistic: true,
    });
    setClient(c);
    return () => c.close();
  }, [who.user]);
  return client;
}

function useHash(): [string, (h: string) => void] {
  const read = () => decodeURIComponent(location.hash.slice(1));
  const [hash, setHash] = useState(read);
  useEffect(() => {
    const changed = () => setHash(read());
    addEventListener("hashchange", changed);
    return () => removeEventListener("hashchange", changed);
  }, []);
  return [hash, (h) => (location.hash = h)];
}

function remembered(key: string, fallback: string): string {
  try {
    return localStorage.getItem(key) ?? fallback;
  } catch {
    return fallback;
  }
}

function remember(key: string, value: string) {
  try {
    localStorage.setItem(key, value);
  } catch {
    // a private window: not remembered
  }
}


/** `declared` auth: whoever the account menu says. */
function Declared() {
  const [user, setUser] = useState(() => remembered("dirigent.user", "user:dev"));
  const who = useMemo(() => ({ user }), [user]);
  function become(to: string) {
    const u = to.trim();
    if (!u) return;
    setUser(u);
    remember("dirigent.user", u);
  }
  return <Page who={who} become={become} />;
}

/** `oidc` auth: whoever signed in with Google. */
function SignedIn(props: { clientId: string }) {
  const google = useGoogle(props.clientId);
  if (google.checking)
    return (
      <Centered>
        <Spinner className="size-5 text-muted-foreground" />
      </Centered>
    );
  if (!google.who)
    return (
      <Centered>
        <motion.div initial={{ opacity: 0, y: 12 }} animate={{ opacity: 1, y: 0 }} transition={{ duration: 0.4, ease: [0.23, 1, 0.32, 1] }}>
          <Card className="w-full max-w-sm border-0 bg-panel ring-0">
            <CardHeader className="items-center text-center">
              <CardTitle className="text-lg text-strong">Sign in to dirigent</CardTitle>
              <CardDescription>With your Google account, to see your sessions.</CardDescription>
            </CardHeader>
            <CardContent className="flex flex-col items-center gap-4">
              <div ref={google.button} className="min-h-10" />
              {google.error && (
                <Alert variant="destructive" className="border-0 bg-background">
                  <AlertDescription>{google.error}</AlertDescription>
                </Alert>
              )}
            </CardContent>
          </Card>
        </motion.div>
      </Centered>
    );
  return <Page who={google.who} signOut={google.signOut} />;
}

function Page(props: { who: Who; become?: (user: string) => void; signOut?: () => void }) {
  const [selected, select] = useHash();
  const [creating, setCreating] = useState(false);
  const [browsing, setBrowsing] = useState(false);
  const [finding, setFinding] = useState(false);
  const [pinned, setPinned] = useState(() => remembered("dirigent.layout", "pinned") !== "hover");
  const [peeking, setPeeking] = useState(false);
  const modifier = /Mac|iPhone|iPad/.test(navigator.platform) ? "⌘" : "Ctrl+";
  const [shortcuts, setShortcuts] = useState(false);
  const hoverTimer = useRef<number | undefined>(undefined);
  function peek(open: boolean) {
    clearTimeout(hoverTimer.current);
    if (open) setPeeking(true);
    else hoverTimer.current = window.setTimeout(() => setPeeking(false), 180);
  }
  function toggleSidebar() {
    if (!matchMedia("(min-width: 768px)").matches) return setBrowsing(!browsing);
    setPeeking(false);
    setPinned(!pinned);
    remember("dirigent.layout", pinned ? "hover" : "pinned");
  }
  const [linking, setLinking] = useState(false);
  const [renaming, setRenaming] = useState<string | null>(null);
  const [deleting, setDeleting] = useState<string | null>(null);
  const [syncing, setSyncing] = useState<string | null>(null);
  const [keying, setKeying] = useState(false);
  // the user's secrets for all sessions (`""`), or a session's (its id)
  const [secretsOf, setSecretsOf] = useState<string | null>(null);
  // the name the secrets dialog starts with (GITHUB_TOKEN, asked for a private repository)
  const [secretName, setSecretName] = useState<string | undefined>();
  const [githubOpen, setGithubOpen] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [aboutOpen, setAboutOpen] = useState(false);
  const { settings, change: changeSettings } = useSettings(props.who);
  // counted up as the user's access to GitHub may have changed
  const [access, setAccess] = useState(0);
  const accessChanged = useCallback(() => setAccess((n) => n + 1), []);
  useGithubReturn(accessChanged);
  const addToken = () => {
    setSecretName("GITHUB_TOKEN");
    setSecretsOf("");
  };
  const [status, setStatus] = useState<LiveStatus | null>(null);
  const client = useClient(props.who);
  const sessions = useSessions(props.who);
  // read again once the ChatGPT dialog closes: it may have been linked meanwhile
  const { me, refresh: refreshMe } = useMe(props.who, 30000);
  useEffect(() => {
    if (!linking) refreshMe();
  }, [linking, refreshMe]);
  const info = sessions.list.find((s) => s.id === selected);
  // iOS pans the visual viewport over the page instead of resizing it for the keyboard.
  const frame = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const viewport = window.visualViewport;
    const el = frame.current;
    if (!viewport || !el) return;
    const fit = () => {
      if (viewport.scale !== 1) return;
      el.style.setProperty("--viewport-height", `${viewport.height}px`);
      el.style.top = `${viewport.offsetTop}px`;
    };
    fit();
    viewport.addEventListener("resize", fit);
    viewport.addEventListener("scroll", fit);
    return () => {
      viewport.removeEventListener("resize", fit);
      viewport.removeEventListener("scroll", fit);
    };
  }, [client]);
  useEffect(() => setStatus(null), [selected]);
  const report = useCallback((s: LiveStatus) => setStatus(s), []);
  // the sidebar reads chlive too (when each session was last active)
  if (!client) return null;

  const sidebar = (className?: string) => (
    <SessionsSidebar
      sessions={sessions}
      selected={selected}
      select={(id) => {
        select(id);
        setPeeking(false);
        setBrowsing(false);
      }}
      who={props.who}
      create={() => {
        setPeeking(false);
        setBrowsing(false);
        setCreating(true);
      }}
      rename={setRenaming}
      remove={setDeleting}
      openLocally={setSyncing}
      secrets={setSecretsOf}
      account={
        <Account
          who={props.who}
          become={props.become}
          signOut={props.signOut}
          link={() => setLinking(true)}
          keys={() => setKeying(true)}
          secrets={() => setSecretsOf("")}
          github={() => setGithubOpen(true)}
          settings={() => setSettingsOpen(true)}
          about={() => setAboutOpen(true)}
        />
      }
      className={className}
    />
  );

  return (
    <LiveClientProvider client={client}>
      <div ref={frame} className="fixed inset-x-0 top-0 flex h-[var(--viewport-height,100dvh)] flex-col overflow-hidden bg-background md:bg-panel">
        <header className="flex h-12 shrink-0 items-center md:px-2">
          <button type="button" title={`${pinned ? "Unpin sidebar" : "Pin sidebar"} (${modifier}B)`} aria-pressed={pinned} aria-expanded={pinned || peeking}
            className="hidden h-full w-10 shrink-0 items-center justify-center text-subtle hover:text-strong md:flex"
            onMouseEnter={() => !pinned && peek(true)} onMouseLeave={() => peek(false)} onClick={toggleSidebar}>
            <PanelLeftIcon className={cn("size-4", pinned && "text-primary")} />
          </button>
          <button
            type="button"
            className="flex w-10 items-center justify-center text-muted-foreground hover:text-foreground md:hidden"
            onClick={() => setBrowsing(true)}
          >
            <MenuIcon className="size-4" />
            <span className="sr-only">Sessions</span>
          </button>
          <a href="#" aria-label="dirigent" className="hidden size-4 shrink-0 items-center justify-center rounded border border-primary/50 bg-primary/10 md:flex"><span className="size-1.5 rounded-full bg-primary" /></a>
          <SessionTitle info={info} selected={selected} />
          <div className="ml-auto flex shrink-0 items-center gap-1 px-2">
            <button type="button" title="Keyboard shortcuts" aria-label="Keyboard shortcuts" onClick={() => setShortcuts(true)} className="hidden rounded-md px-2 py-1 text-xs text-dim hover:bg-accent hover:text-strong sm:block">{modifier}/</button>
            <button type="button" aria-label="Find a session" onClick={() => setFinding(true)} className="flex items-center gap-2 rounded-md p-2 text-subtle hover:bg-accent md:border md:bg-secondary md:px-2.5 md:py-1.5">
              <SearchIcon className="size-4 md:hidden" /><span className="hidden md:inline">Sessions</span><kbd className="hidden text-[11px] text-dim md:inline">{modifier}K</kbd>
            </button>
            {info?.role === "owner" && <Viewers info={info} who={props.who} changed={sessions.refresh} />}
            {selected && (
              <SessionMenu
                id={selected}
                info={info}
                who={props.who}
                changed={sessions.refresh}
                rename={() => setRenaming(selected)}
                remove={() => setDeleting(selected)}
                openLocally={() => setSyncing(selected)}
                secrets={() => setSecretsOf(selected)}
              />
            )}
          </div>
        </header>
        {finding && <SessionFinder list={sessions.list} close={() => setFinding(false)} select={id => { select(id); setFinding(false); }} />}
        <Shortcuts open={shortcuts} setOpen={setShortcuts} modifier={modifier} finding={finding}
          find={() => { setPeeking(false); setFinding(!finding); }} sidebar={toggleSidebar}
          create={() => setCreating(true)} settings={() => setSettingsOpen(true)} />
        <div className="flex min-h-0 flex-1">
          <aside onMouseEnter={() => peek(true)} onMouseLeave={() => peek(false)}
            className={cn("hidden w-72 shrink-0 bg-panel md:flex", !pinned && "absolute inset-y-2 top-12 left-2 z-30 overflow-hidden rounded-xl border shadow-xl", !pinned && !peeking && "invisible has-[[aria-haspopup=menu][aria-expanded=true]]:visible")}>
            {sidebar("h-full w-full")}
          </aside>
          <main className={cn("min-w-0 flex-1 overflow-hidden bg-background md:mr-2 md:mb-2 md:rounded-xl md:border md:border-border/70", !pinned && "md:ml-2")}>
            <AnimatePresence mode="wait" initial={false}>
              <motion.div
                key={`${props.who.user}/${selected}`}
                className="h-full min-w-0"
                initial={{ opacity: 0 }}
                animate={{ opacity: 1 }}
                exit={{ opacity: 0 }}
                transition={{ duration: 0.12 }}
              >
                {!selected ? (
                  <Welcome create={() => setCreating(true)} />
                ) : (
                  <Session
                    id={selected}
                    client={client}
                    who={props.who}
                    info={info}
                    listed={sessions.listed}
                    become={props.become}
                    report={report}
                    me={me}
                    connect={() => setLinking(true)}
                    changed={sessions.refresh}
                    shown={settings.events}
                  />
                )}
              </motion.div>
            </AnimatePresence>
          </main>
        </div>
      </div>
      <Sheet open={browsing} onOpenChange={setBrowsing}>
        <SheetContent side="left" className="w-64 gap-0 border-0 p-0" showCloseButton={false}>
          <SheetTitle className="sr-only">Sessions</SheetTitle>
          {sidebar("h-full w-full")}
        </SheetContent>
      </Sheet>
      <NewSession
        open={creating}
        setOpen={setCreating}
        who={props.who}
        me={me}
        connect={() => setLinking(true)}
        addToken={addToken}
        connectGithub={() => connectGithub(props.who)}
        again={access}
        settings={settings}
        made={(id) => {
          select(id);
          sessions.refresh();
        }}
      />
      <RenameDialog
        info={sessions.list.find((s) => s.id === renaming)}
        client={client}
        close={() => setRenaming(null)}
      />
      <DeleteDialog
        info={sessions.list.find((s) => s.id === deleting)}
        who={props.who}
        deleted={(id) => {
          if (id === selected) select("");
          sessions.refresh();
        }}
        close={() => setDeleting(null)}
      />
      <ChatGptDialog who={props.who} declared={!!props.become} open={linking} setOpen={setLinking} />
      <SyncDialog id={syncing} who={props.who} declared={!!props.become} close={() => setSyncing(null)} />
      <AnthropicKeyDialog open={keying} who={props.who} me={me} changed={refreshMe} close={() => setKeying(false)} />
      <SettingsDialog open={settingsOpen} who={props.who} settings={settings} change={changeSettings} close={() => setSettingsOpen(false)} />
      <AboutDialog open={aboutOpen} who={props.who} session={info} status={selected ? status : null} close={() => setAboutOpen(false)} />
      <GithubDialog
        open={githubOpen}
        who={props.who}
        addToken={() => {
          setGithubOpen(false);
          addToken();
        }}
        close={() => setGithubOpen(false)}
      />
      <SecretsDialog
        open={secretsOf !== null}
        who={props.who}
        session={secretsOf ? sessions.list.find((s) => s.id === secretsOf) : undefined}
        name={secretName}
        close={() => {
          setSecretsOf(null);
          setSecretName(undefined);
          accessChanged();
          sessions.refresh();
        }}
      />
    </LiveClientProvider>
  );
}

/** The session open's title, and what it's about where there's room. */
function SessionTitle({ info, selected }: { info?: SessionInfo; selected: string }) {
  const named = useTitles().get(selected);
  return (
    <h1 className="flex min-w-0 items-baseline gap-2.5 self-center px-1 text-sm font-medium md:px-4 [&>span+span]:font-normal" title={named?.description}>
      <span className="max-w-full shrink-0 truncate text-strong">{info ? api.title(info, named) : selected ? "Session" : ""}</span>
      {info && named && <span className="hidden truncate text-xs text-muted-foreground lg:inline">{api.place(info)}</span>}
    </h1>
  );
}

function Welcome({ create }: { create: () => void }) {
  return (
    <Empty className="h-full">
      <EmptyHeader>
        <EmptyMedia variant="icon" className="bg-panel">
          <WaypointsIcon />
        </EmptyMedia>
        <EmptyTitle className="text-strong">Pick a session</EmptyTitle>
        <EmptyDescription>Or make one: a coder works in a repository, a dirigent directs your coders.</EmptyDescription>
      </EmptyHeader>
      <EmptyContent>
        <Button size="sm" onClick={create}>
          <PlusIcon /> New session
        </Button>
      </EmptyContent>
    </Empty>
  );
}

/** Two letters for a subject: `user:ada.lovelace@…` → AL. */
function initials(user: string): string {
  const name = user.replace(/^[a-z]+:/, "").split("@")[0] ?? "";
  const parts = name.split(/[._-]+/).filter(Boolean);
  return ((parts[0]?.[0] ?? "?") + (parts[1]?.[0] ?? "")).toUpperCase();
}

/** Who looks, and the theme; signing out, or (declared auth) looking as someone else. */
function Account(props: {
  who: Who;
  become?: (user: string) => void;
  signOut?: () => void;
  link: () => void;
  keys: () => void;
  secrets: () => void;
  github: () => void;
  settings: () => void;
  about: () => void;
}) {
  const { theme, setTheme } = useTheme();
  const [draft, setDraft] = useState(props.who.user);
  useEffect(() => setDraft(props.who.user), [props.who.user]);
  return (
    <DropdownMenu>
      <DropdownMenuTrigger
        render={<button type="button" className="flex w-full items-center gap-2 rounded-lg p-1.5 text-left hover:bg-accent aria-expanded:bg-accent" />}
      >
        <Avatar className="size-7 rounded-full">
          <AvatarFallback className="rounded-full bg-secondary text-xs text-subtle">{initials(props.who.user)}</AvatarFallback>
        </Avatar>
        <span className="min-w-0 flex-1 truncate text-xs text-subtle">{props.who.user.replace(/^user:/, "")}</span>
        <ChevronsUpDownIcon className="size-3.5 text-dim" />
      </DropdownMenuTrigger>
      <DropdownMenuContent side="top" align="start" className="w-(--anchor-width) min-w-64">
        {props.become && (
          <>
            <DropdownMenuGroup>
              <DropdownMenuLabel>Look as</DropdownMenuLabel>
            </DropdownMenuGroup>
            <form
              className="px-1.5 pb-1.5"
              onSubmit={(e) => {
                e.preventDefault();
                props.become!(draft);
              }}
            >
              <InputGroup>
                <InputGroupAddon>
                  <UserRoundPenIcon />
                </InputGroupAddon>
                <InputGroupInput value={draft} onChange={(e) => setDraft(e.target.value)} onKeyDown={(e) => e.stopPropagation()} spellCheck={false} />
                <InputGroupAddon align="inline-end">
                  <InputGroupButton type="submit">Go</InputGroupButton>
                </InputGroupAddon>
              </InputGroup>
            </form>
            <DropdownMenuSeparator />
          </>
        )}
        <DropdownMenuGroup>
          <DropdownMenuItem onClick={props.link}>
            <LinkIcon /> ChatGPT plan
          </DropdownMenuItem>
          <DropdownMenuItem onClick={props.keys}>
            <KeyRoundIcon /> Anthropic API key
          </DropdownMenuItem>
          <DropdownMenuItem onClick={props.secrets}>
            <LockKeyholeIcon /> Secrets
          </DropdownMenuItem>
          <DropdownMenuItem onClick={props.github}>
            <GitPullRequestIcon /> GitHub
          </DropdownMenuItem>
          <DropdownMenuItem onClick={props.settings}>
            <SettingsIcon /> Settings
          </DropdownMenuItem>
          <DropdownMenuItem onClick={props.about}>
            <InfoIcon /> About and debug info
          </DropdownMenuItem>
        </DropdownMenuGroup>
        <DropdownMenuSeparator />
        <DropdownMenuGroup>
          <DropdownMenuLabel>Theme</DropdownMenuLabel>
          <DropdownMenuRadioGroup value={theme} onValueChange={(v) => setTheme(v as Theme)}>
            <DropdownMenuRadioItem value="dark">
              <MoonIcon /> Dark
            </DropdownMenuRadioItem>
            <DropdownMenuRadioItem value="light">
              <SunIcon /> Light
            </DropdownMenuRadioItem>
            <DropdownMenuRadioItem value="system">
              <MonitorIcon /> System
            </DropdownMenuRadioItem>
          </DropdownMenuRadioGroup>
        </DropdownMenuGroup>
        {props.signOut && (
          <>
            <DropdownMenuSeparator />
            <DropdownMenuItem onClick={props.signOut}>
              <LogOutIcon /> Sign out
            </DropdownMenuItem>
          </>
        )}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
