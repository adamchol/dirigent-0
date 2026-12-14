# The agent

What a coder session's player does: how it's prompted, the tools it has, how it handles long
conversations, and what happens when a model call fails. (For dirigents' tools, see
[Dirigents](dirigents.md).)

## The system prompt

A coder's system prompt is fixed for its player's life. It has:

1. **dirigent's instructions** ([`player/prompts/system.md`](../../player/prompts/system.md)): it is a
   worker agent that works autonomously with no one watching; makes the smallest change that does
   the job, in the project's style; never reverts changes it didn't make; runs nothing destructive;
   doesn't commit, push or publish unless asked; verifies its work with the project's real tooling;
   and reports by leading with the outcome, citing `path:line`.
2. **The environment**: where it runs. In the cluster's VMs: root on NixOS with network access, with
   git, gh, curl, jq, ripgrep, Python, gcc and make; anything else through `nix shell nixpkgs#…`, a
   project's flake through `nix develop`, Python packages in a venv
   ([`environment.md`](../../player/prompts/environment.md)). On a [host](hosts.md): the host's system,
   its user, and what the host's owner wrote about it.
3. **The project's instructions**: `AGENTS.md` and `CLAUDE.md` at the workspace's root, if present,
   as they were when the player started.
4. **The working directory** and two separate directories, also available to Bash:
   - `$DIRIGENT_SCRATCH` is disposable. It survives turns and compaction, not player replacement.
     Its files are never synced or checkpointed. Normal exit removes it; a crash can leave unused files.
   - `$DIRIGENT_MEMORY` holds session notes. The player mirrors changes after mutating tools as
     `memory_changed` bundles and restores them on handover, independently of workspace sync.
     As with sync, this needs git. The first 12 KiB of `MEMORY.md` supply background context on
     startup and after compaction. Topic files are read on demand. Anyone with log access can read
     past contents, even after deletion. Never put secrets in notes.

So to tell sessions on a repository how to build, test or behave, put it in the repository's
`AGENTS.md` (or `CLAUDE.md`).

## Tools

A coder has six local tools, with the names, parameters and messages of Claude Code's, so models trained on
those use them well. File tools require absolute paths inside the workspace, scratch or memory (symlinks included).

| Tool | Does | Limits |
|---|---|---|
| **Bash** | Runs a command with `bash -c` in the workspace. | Default timeout 2 minutes, at most 10. Output (stdout and stderr together) over 10,000 characters keeps its first 4,000 and last 6,000. A nonzero exit is reported as an error with its code. |
| **Read** | Reads numbered text or inspects a still image. | Text: 120 lines by default (`offset`, `limit` for more), lines cut at 2,000 characters, 16 KiB per call, files up to 4 MiB (32 MiB in scratch). Images as below. |
| **ViewImage** | Inspect a local image (`file_path`) or reopen a session image (`attachment_id`). | Still PNG, JPEG or WebP up to 10 MiB and 32 megapixels. |
| **ListAttachments** | Look up IDs from session history, including compacted turns. | 40 per page, newest first. |
| **ShareFile** | Deliver files in chat, each by absolute path or attachment ID, with optional captions. | Up to eight files, 100 MiB each. Only supported images preview inline. |
| **Write** | Writes a whole file, making parent directories. | An existing file must have been read first, and not changed since. |
| **Edit** | Replaces an exact string in a file (or every occurrence, with `replace_all`). | The file must have been read and not changed since; the string must occur exactly once otherwise. |
| **Glob** | Finds files by pattern, newest first. | Respects `.gitignore`, skips hidden files; at most 100 results. |
| **Grep** | Searches file contents (ripgrep's engine): files with matches, matching lines with context, or counts. | Respects `.gitignore`; 60 results by default (`head_limit`); lines over 500 characters cut, output capped at 16 KiB. |
| **WebFetch** | GET a public HTTP(S) URL. Prefers native Markdown, converts HTML, leaves other text unformatted. | 30 seconds, five redirects, 10 MiB decoded. Returns up to 8,000 characters, including an outline for long documents. The full document stays in scratch. |
| **WebSearch** (optional) | Sends a public query and optional domain filters to Brave through control. | 1–10 results (default 5), with title, URL and snippet. [Configuration](../operating/configuration.md#search). |

Read, ViewImage, ListAttachments, Glob, Grep, WebFetch and WebSearch calls in one reply run at the
same time; Bash, Write, Edit and ShareFile run one after another, in call order.

### Images and files

Paste, drop or pick up to eight images per message, with or without text. They enter the model's
visual context directly. Claude prefers Read for local images; GPT prefers ViewImage. Inspected
images appear inside tool activity. Ask the coder to share a result to see it directly in chat:
click an image to zoom and pan, or its filename to download the original. Other files (including
PDFs, archives, SVG and HTML) are downloads only. Treat downloads as untrusted.

Each original is stored once per session by SHA-256. Overwriting a screenshot doesn't change past
observations. The latest visual inputs stay in context until compaction or the 12-image limit
(oldest four dropped together); the model can look up earlier references and reopen them.
Sharing doesn't feed another copy to the model. All session viewers can access attachments,
including inspection results, until permanent deletion. Avoid sensitive screenshots: text secret
filtering can't remove credentials visible in pixels or embedded in archives.

### Reading web documents

WebFetch takes just a `url`. It needs no Brave key. It checks every destination, including redirects,
for public addresses. No cookies, authentication, scripts or embedded resources are loaded. Each call
gets a fresh copy under `$DIRIGENT_SCRATCH/web-*/`: the original body and, for HTML, `content.md`.
Use Read or Grep there to recover omitted details. Only the bounded tool result goes into conversation
history. Even HTTP errors can have useful text bodies. Treat all downloaded content as untrusted.

### Testing web apps

Player VMs include [agent-browser](https://agent-browser.dev/) and headless Chromium. Ask the
coder to start your app, exercise a flow, check desktop and mobile layouts, and share screenshots.
The coder runs the CLI through Bash. The browser starts on demand and keeps its page between
commands. Default screenshots and downloads go to scratch. Screenshots become session attachments
only when inspected or shared.

Unlike WebFetch, Chromium executes JavaScript and can reach localhost and other services accessible
from the player. Use it for trusted development apps. The VM runs as root; rely on the VM and its
network policy, not a Chromium sandbox. The VM launcher clears session secrets from the browser's
environment. Don't use personal profiles or save credentials. The player asks its default browser
to close on exit; browser state isn't carried to a replacement player.

Local processes and connected hosts need their own agent-browser and browser installation. They
use the host's CLI directly, with the same permissions and environment access as other Bash commands.

### What commands see

Bash runs with a clean environment: `PATH`, `HOME`, `USER`, `LOGNAME`, `SHELL`, `LANG`, `TERM`,
`TMPDIR`, `TZ` and `LC_*`, plus **the session's secrets** as variables. With a `GITHUB_TOKEN`
secret, git also authenticates to github.com with it. Commands run in their own process group: a
timeout or an interrupt kills all of it.

Secret values are redacted from what the tools return (each becomes `[secret:NAME]`), so they never
reach the model or the log. See [Accounts and secrets](accounts-and-secrets.md#secrets).

## Turns, steering and interrupts

A turn runs model calls and tool calls until the model answers without tools. While it runs:

- **A message you send** is added to the conversation at the model's next step: after the running
  tools' results if it called tools, or as a new call if it was just writing.
- **An interrupt** cancels the model call and kills running commands. Tool calls that didn't finish
  get "aborted" results; the model is told at its next turn that the previous one was interrupted
  and that tools may have partly run.

## Compaction

Long sessions are compacted before they overflow the model's context window:

- **Low cache reuse**: ChatGPT Auto can compact earlier when three consecutive prompts each have at least 64,000 input tokens and fewer than 25% reported cache reads, with at least 24,000 estimated tokens to replace. This trades an extra summary call for less repeated input. A fixed session budget disables the early trigger.
- **When**: before a model call whose estimated context reaches 90% of the [working window](sessions.md#model-provider-and-thinking), or right after the provider says the prompt is too long. At most once between two replies. The estimate uses the last measured prompt (including cached tokens) and output, plus new messages and tool results, not the cumulative input across calls.
- **What's kept**: the most recent part of the conversation, about a tenth of the window (at most
  20,000 tokens), verbatim; never a tool call without its result.
- **What replaces the rest**: a summary the same model writes, with fixed sections: *Goal* (quoting
  your latest request), *Constraints and preferences*, *Progress* (done, in progress, blocked), *Key
  decisions*, *Next steps*, *Critical context*; followed by recent files read and modified (at most
  24 paths and 2 KiB of path names per list). The complete history remains in the session log.
- **If it fails** (the summary is empty, cut off, missing its sections, or no shorter), the call goes
  on without it; a second overflow fails the turn.

A compaction is an event in the log (`compacted`), so a new player gets the same compacted
conversation. The agent also renames the session from the summary, unless you keep its name.

## Titles

After the first message, a small model (`claude-haiku-5-5` on Anthropic; the session's own model on
ChatGPT) names the session: a title of up to six words and a one-sentence description, in your
language. It renames it after each compaction. Your own rename, kept, stops this.

## Errors and retries

| Error | What happens |
|---|---|
| Rate limits (429), overloaded or 5xx responses, dropped connections, empty replies | Retried, waiting what the provider asks (`Retry-After`), or 1 s doubling up to 60 s; without limit, until it works or you interrupt. Each wait is shown in the chat. |
| The prompt is too long | Compacted, then retried once. |
| Other 4xx (a refused key, a bad request) | The turn fails with the provider's message (`API error 400: …`). The session waits for your next message. |
| ChatGPT plan's usage limit | The turn fails, saying the plan's limit is reached. |
| ChatGPT access token refused | control renews it, and the call is retried once. |

A failed turn doesn't stop the session: send another message when the cause is fixed.

## Checkpoints and the mirror

After every turn the player checkpoints the workspace, and after every Bash, Write or Edit it mirrors
the workspace's files into the log. Both are covered in [Workspaces](workspaces.md).

## Prompt caching

On Anthropic, the system prompt and tools form a stable prefix, cached across calls, and the
conversation is cached up to its latest messages; compaction reuses the same cache. On ChatGPT,
the session's id is the prompt cache key. Usage in the chat shows cache reads separately.
