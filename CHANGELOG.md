# Changelog

## Unreleased

### Added — resilient fuzzy patch engine with Tree-sitter pre-validation (#31)

- `src/patch/` applies an agent-emitted unified diff to one file through
  four stages that never touch the disk until all of them pass: parse,
  anchor every hunk, render a shadow file, parse the shadow file with
  Tree-sitter. Only then does one atomic write happen (temp file + rename
  in the same directory), so a failure at any point leaves the file
  byte-identical to what it was — there is no rollback path because there
  is no partial state.
- **Anchoring** survives the two drifts that make `git apply` unusable in
  an agent loop. Line numbers that moved are recovered from context; a
  hunk whose context differs only in comments or whitespace still applies.
  Three passes run strongest-evidence-first: a byte-exact block (at the
  declared line, or a single match within the search window) outranks
  everything, a pure insertion anchors on its line number, and the rest
  are scored by token-level similarity — indentation, whitespace runs and
  comment tails (Python `#` included) do not count, two comment-only lines
  compare at 0.9, but a changed *code* token does lower the score, and a
  comment never stands in for a code line. Token order counts too: a
  bag-of-tokens Dice score blended with adjacent token pairs keeps
  `end - start` from passing as `start - end`.
- A hunk's `-` lines are held to a stricter rule than its context: the
  context may drift, but the line being **removed must still carry that
  code in the file**. Comments and indentation may differ; the tokens may
  not. A removal whose pair carries different code (or has no pair) fails
  as `RemovalMissing` instead of deleting the nearest line — and a second
  application of an applied patch therefore fails instead of removing its
  replacement.
- Two rules turn a score into a decision. An **equal-similarity tie
  resolves to the anchor nearest the declared line** (a distance tie-break
  — similarity always decides first, so the tie-break cannot outrank a
  better-scoring target), so the same patch always lands the same way
  instead of depending on scan order. And the best anchor must beat the next non-overlapping one by
  `ambiguity_margin`, or the patch fails as `ambiguous` — a patch applied
  to the wrong place costs far more than one rejected. Exactly the
  configured margin is still distinguishable, and `margin: 0.0` opts out.
- **Rendering writes context from the file, not from the patch.** A
  paraphrased comment stays as the file has it, a comment line someone
  else deleted is not resurrected, and nothing the patch did not address is
  rewritten. The file's own line endings survive (a CRLF file stays CRLF
  with an LF-only patch), and a file that ends without a newline keeps
  ending that way through a middle edit and through a final-line rewrite —
  with `\ No newline at end of file` read per side, so a marker on the
  removed line means the patch is *adding* the newline back. An empty file
  gets the newline a normal patch implies, and an added line follows its
  block when the block moved deeper (the indentation shift comes from the
  matched code lines, all of which must agree), so a Python statement that
  moved into an `if` stays inside it — while a moved *comment* does not drag
  code with it and the inside of a triple-quoted string is left alone.
- **Shadow validation** parses the whole post-patch file and returns
  `ERROR`/`MISSING` nodes as positioned diagnostics (`line:col: unexpected
  …`) with the patch rejected, so broken code never reaches the disk and
  the model gets something actionable in the same turn. Grammars (`rust`,
  `python`, `javascript`, `typescript`, `tsx`) are compiled in but loaded
  lazily per file type; a file type without one — or a grammar that fails
  to load — is a logged warning and an apply, recorded as
  `SyntaxCheck::Skipped`, never a block.
- `apply_patch_file` canonicalizes first (patching through a symlink
  updates its target, keeping the link) and preserves the target's
  permission bits. The temp file name carries a random UUID and is opened
  with `O_EXCL` (`create_new`), so a planted symlink in a shared directory
  cannot redirect the write. A no-op patch writes nothing. `render_patch` offers the
  same pipeline in memory with no IO.
- `ApplyOptions` carries the knobs: `similarity_threshold` (0.60),
  `ambiguity_margin` (0.05), `search_window` (±250 lines, `None` = whole
  file) and `validate_syntax` (true). `ApplyReport` returns per-hunk
  anchors (line, exact, similarity), the syntax outcome, and warnings for
  a miscounted hunk header, a fuzzy anchor that moved, or a missing
  grammar.
- Tests: unit coverage for the tokenizer/similarity boundaries (comment
  paraphrase vs code change, token order, attributes, strings, Korean
  text), the parser (CRLF, bare empty context line, per-side EOF markers,
  `diff --git` and plain `diff -u` multi-file refusal), the anchoring rules
  (exact precedence, moved block, nearest of two, equidistant ambiguity,
  margin boundary, out-of-order hunks, no hunk reusing another's lines, a
  missing removal line) and the atomic write; `tests/patch_engine.rs` covers the issue's acceptance
  criteria end to end on real files, including `one bad hunk leaves the
  file byte-identical` and `a syntax error writes nothing`. Docs:
  `docs/patch-engine.md` (+ `.ko.md`).
- Known gaps, left for their own decisions: no RPC method yet (the engine
  is a library seam; the daemon's backends still own file writes), no
  C/Go/Java grammars, and a hunk still applies whole-or-not-at-all — fuzz
  is about *where*, not *what*.

### Added — pluggable OS sandbox, first cut: the bwrap driver (#33)

- `sandbox = "auto" | "bwrap" | "seatbelt" | "docker" | "none"` at the
  top level of the config (the default for every backend), per backend
  (`[backends.X] sandbox`), and per session (`session.create`'s `sandbox`
  param, stored with the session so resume re-applies it rather than
  falling back to a possibly looser default). `auto` (default) means this
  platform's driver when the host can run it; `none` is an explicit
  opt-out. The param is strictly typed — a present non-string answers
  `-32602` instead of being dropped.
- A request that the backend or host cannot honor **fails the session at
  start** with the cause and the choices — a missing binary, disabled
  unprivileged user namespaces, or a backend with no spawn point. Nothing
  falls back to running unconfined silently; `auto`, whose meaning is "use
  what this host has", reports its fallback through `damond doctor`.
- Serve-mode backends (`opencode`, `mimo`) resolve to `unsupported`, not
  `none`: they attach to a shared `serve` process, so there is no
  per-session child to wrap yet.
- The Linux driver compiles one declarative policy into bwrap: the workdir,
  granted roots and the CLI's own auth/state dir (`~/.claude`, `~/.codex`,
  `~/.omp`, …) writable; host root read-only; credential stores (`~/.ssh`,
  `~/.aws`, `~/.gnupg`, `~/.netrc`, `~/.config/gh`, `~/.config/damon`, …)
  masked after the binds (tmpfs for directories, `/dev/null` for files) so a
  deny always wins; `SSH_AUTH_SOCK` scrubbed; `--unshare-all` with
  `--cap-drop ALL`, `--die-with-parent`, `--new-session`.
- `damond doctor` prints the platform driver's status and what each detected
  backend would actually get (or why it would get nothing).
- Only credential paths that exist are masked: bwrap would have to create
  a mount point under the read-only root otherwise, which fails the whole
  launch (a path that does not exist has nothing to leak, and the sandbox
  cannot create it either).
- Tests: golden argv and policy rules in `src/sandbox/`, path-escape cases
  (relative, `..` traversal, symlinks, `/` as workdir, workdir inside a
  credential store), and four end-to-end bwrap tests plus a transport wiring
  test in `tests/sandbox_bwrap.rs` — those skip themselves on hosts without
  a usable bwrap (no binary, or unprivileged user namespaces disabled).
- Known gaps, left for their own decisions: the sandboxed agent can still
  reach the daemon's loopback API (RPCs run unconfined); git writes in a
  linked worktree or a repo subdirectory (the git dir lives outside the
  workdir) are not granted; and a credential store created *while* a
  session runs becomes readable to that session, because only paths that
  existed at launch are masked (the next session masks it).
- Egress inside the sandbox defaults to each backend's declared need
  (`sandbox_network = "backend"`): every agent CLI allows it, because its
  model API call is the point of running it. Per-command network denial
  needs a proxy in front of the agent and is a follow-up.

## 0.9.0 — 2026-11-22

### Changed — `session.*` request params are typed, and the schema is held to them

- Every `session.*` handler deserializes into a per-method request struct
  (`src/rpc/session.rs`) instead of indexing the raw `serde_json::Value`
  — the first slice of the dispatch params refactor, cut along the
  method-family boundary so the next families can follow the same shape.
  Wire behavior is unchanged on purpose: the same `-32602` code and
  message for a missing or ill-typed required param (`"sessionId
  required"`, `"pinned must be a boolean"`, …), the same defaults, and
  the same silently-ignored optional params.
- Each struct declares a `Field` table (`src/rpc/params.rs`) that is both
  its validation rule and its schema-catalog entry. A new test holds the
  table to `rpc_methods()` (`hello` / `damond --print-rpc-schema`) in
  both directions, so a handler reading a param the catalog never names —
  or a catalog entry left behind by a removed field — fails the build.
- The catalog caught up with what the handlers already read:
  `session.create` advertises `allowedTools`, `session.list` advertises
  `includeArchived` (the protocol doc already listed it), and
  `session.usage` advertises `projectId` for the per-model view. The
  `session.resume` params are now marked as the alternatives they are.
  Additive — a request that worked before is answered the same way.

### Changed — session state is pure data with a boot checkpoint

- The session layer's mutable picture (phase, open turn, parked ask,
  timestamps, handle, rollups) moved out of the runtime objects into
  `src/state.rs`: plain serializable records with plain transitions, no
  IO, no async, no process handles. `SessionManager` owns the processes
  and journals and applies those transitions; `tests/state_boundary.rs`
  fails the build gate if the pure module grows a runtime import. Every
  transition is now unit-tested without spawning an agent CLI.
- `session.status` rows carry `phase` (`idle` | `busy` |
  `awaiting_input`), the backend's `turnId` while a turn runs, and
  `pendingAsk {requestId, kind, label, askedAtMs}` while one is parked.
  `busy` stays true for a parked turn: it is not reapable.
- The live state is checkpointed to `sessions.state.json` next to the
  store (atomic replace, private permissions). A daemon killed mid-turn
  or mid-ask leaves its rows there; the next boot converges them to idle
  with a `recovered` mark and returns them as `session.status.recovered`
  — no ghost session is reported live, and no interruption is counted
  twice. Resuming a session drops its row; rows age out after 24 h.
- `hello` advertises `capabilities.sessionPhase`. Additive: the request
  and response shapes of 0.8.0 (and `damon-chat-desk`) keep working.
- Mission agent nodes now claim their session's turn too, so the idle
  sweep cannot reap a session mid-node.

### Added — delivery honesty: a session event cursor and explicit gaps

- Every `session.event` frame now carries `seq`, a session-scoped
  strictly-increasing cursor assigned once per event (replay and live
  frames share the numbering). `session.create` / `session.resume` /
  `session.watch` / `session.restart` return the current `cursor`.
- The in-flight journal is the session's event fan-out, so replay and
  live frames cannot disagree about what a client has seen.
- **`session.snapshot_required`** — when the journal shed a turn
  (2,048-event cap or a daemon-side lag), the connection is told to
  resync from `session.messages` instead of being handed a partial turn
  as the whole answer. This is the case the docs used to describe as
  "not replayed", with nothing on the wire saying so.
- **`session.gap`** — a connection whose send queue overflowed (or that
  fell behind the fan-out) gets `{dropped, cursor}` before the next
  frame it does receive, instead of silently losing events.
- The web UI resyncs on `snapshot_required` and reports gaps; the
  daemon's own `tracing` path is unchanged.

### Added — retry contract: `idempotencyKey` on the Keyed requests

- `turn.start` / `turn.steer` accept an optional `idempotencyKey`
  (per session + method, remembered 24 h). A repeat while the first
  attempt runs returns `{duplicate: true, inProgress: true}` and
  subscribes the retrying connection to that turn; a repeat after it
  settled replays the original result with `duplicate: true`; a failed
  or canceled attempt releases its key so the client can retry for real.
- Without a key nothing changes — 0.8.0 request shapes are untouched.

### Added — version negotiation and a capability set on `hello`

- `hello` accepts `{protocolVersion, client}` and refuses a version it
  does not speak with typed `-32012` + `error.data.{requested,
  supported[]}` (ACP v2's shape). A param-less `hello` — the shape
  every shipped client sends — keeps working exactly as before, which
  is why this is additive rather than a protocol bump.
- `hello` (call **and** connect-time push) now reports `minProtocol`,
  `supported[]`, and `capabilities` (`eventSeq`, `snapshotRequired`,
  `connGap`, `idempotentTurns`, `turnLedger`, `versionNegotiation`), so
  a client feature-detects instead of parsing the daemon version.

### Added — turn ledger and crash convergence

- New `turns` table (schema v11): a row per turn, opened once the
  backend accepts the prompt and settled with its stop reason. The
  prompt was already persisted up front; the ledger is what makes the
  TURN durable.
- Boot recovery converges rows a dead daemon left open to `interrupted`
  and appends an `error` marker to the transcript, so a reopened
  session shows that the answer was cut short instead of a prompt with
  no reply and no explanation — the same discipline the mission runner
  already applies to its runs. `delete_session` / the retention sweep
  take the ledger rows with the session.

## 0.8.0 — 2026-10-24

### Added — persistent memory ledgers (design ported from desktop-cc-gui's memory system, MIT)

- One global `user` ledger plus per-`bot` ledgers, gated at every
  write path and injected into turns. **Off by default**
  (`[memory] enabled = false`) — injection changes what the agent
  sees, so it is an explicit opt-in.
- One gate chain, whole-write rejects, never sanitized or truncated:
  security scan (prompt-injection phrases EN/KO, credential-shaped
  tokens, invisible/bidi characters — reject, never clean) → capacity
  (char caps, default 1375 user / 2200 per bot; the numbers ride the
  rejection) → optional approval queue (`require_approval` parks
  writes `pending` until `memory.approve`; approving is a one-shot
  CAS).
- Injection wraps the ACTIVE ledgers in a `<memory>` block that
  declares itself data, not instructions, and prepends it to the
  outgoing prompt only — the persisted user message keeps the clean
  prompt. `turn.start` takes `memoryOwner` to name the bot ledger
  riding along. The memory table lives OUTSIDE the FTS5 index on
  purpose: conversation search never surfaces memory contents.
- **New methods:** `memory.usage`, `memory.list`, `memory.pending`,
  `memory.write`, `memory.remove`, `memory.approve`, `memory.reject`.
  Rejections are typed `-32011` with `error.data.kind`
  (`prompt_injection | secret | invisible | capacity`); the whole
  surface turns away `-32002` while disabled.
- Deliberately phase 2 (waits on the credential-custody decision):
  the post-session background review and the stdio memory MCP server.

### Fixed — a backend pipe held open by a grandchild no longer hangs the reader

- When a backend CLI exits while a spawned grandchild keeps the
  stdout pipe open, the NDJSON reader waited for an EOF that never
  came: the read loop, every pump selecting on `exited`, and (with no
  `timeoutSecs`) the turn itself hung for the grandchild's lifetime —
  and the idle sweep skips busy sessions, so nothing reaped it. The
  reader now polls `try_wait` on silent 200 ms ticks and aborts after
  a 200 ms post-exit drain window (adapted from desktop-cc-gui's
  POST_EXIT_DRAIN, MIT). Watchdog cancellation only lands at line
  boundaries, so a partially assembled frame is never dropped, and
  the stderr drain stops on transport exit too — a pipe-holding
  grandchild can no longer leak it.

### Added — bot personas: file-based identity for sessions (design ported from desktop-cc-gui's bots, MIT)

- A persona is a plain file directory under `<data_dir>/bots/<id>/` —
  `bot.json` (`{name, description?}`), `SOUL.md` (the personality),
  `AGENTS.md` (behavior instructions). Files are the editing surface
  (any editor); `bot.*` is the discovery surface.
- `session.create` takes `persona: <bot id>`: the composed
  `<persona>`/`<persona-instructions>` blocks ride in front of every
  turn — identity first, then the `<memory>` block, then the user's
  words. Unlike memory these ARE instructions (user-authored files,
  not model-sourced data), so the memory gates deliberately do not
  apply. The binding is fixed for the session's life and rides the
  session row: resume/restart re-resolve the CURRENT files after a
  daemon restart (a since-deleted bot unbinds silently).
- **New methods:** `bot.list`, `bot.get`, `bot.save` (optional fields:
  absent keeps, null clears, string sets), `bot.delete`.
- Channel bridges: `--bot <id>` (or `DAMON_BOT`) binds a bridge-wide
  default persona; `!bot` lists, `!bot <id>` binds per-chat (resetting
  the session mapping like `!agent`), `!bot off` clears.

### Changed — `device.revoke` cuts the device's live sockets immediately

- The row (and token hash) dying already stopped NEW tickets; an
  already-open `/ws` connection kept riding the dead credential until
  it happened to disconnect. Minted device tickets now carry the
  device id, each upgrade registers a kill handle, and revoke fires
  them on the spot (`socketsCut` in the response) and purges the
  device's unspent tickets (adapted from desktop-cc-gui's periodic
  revocation re-check, made immediate — the daemon owns the sockets).

### Added — `damon-relay --deploy-pack <dir>`: one-command self-host deploy kit

- Writes everything a fresh server needs — README (systemd AND Docker
  paths), `relay.env` template with a generate-me secret, hardened
  systemd unit, `Dockerfile` + `docker-compose.yml` wrapping the
  copied-in binary, and the daemon-side `[relay]` snippet — plus the
  `damon-relay` executable itself (the one-click UX pattern from
  desktop-cc-gui's relay deploy bundle; damon ships its own relay
  server, so only the pattern is borrowed).

### Changed — Windows: child-tree reaping and PATH freshness for a resident daemon

- Backend subprocesses join a kill-on-close Job Object at spawn: a
  tree-walk `taskkill` is powerless once the root died first, but job
  membership reaps every descendant the moment the transport drops
  the handle (adapted from desktop-cc-gui's Job Object hardening).
- CLI lookup (`which`) now reads the CURRENT registry PATHs (machine,
  then user) behind the env PATH on every resolve: a daemon started
  once keeps its launcher's PATH snapshot forever, so a CLI installed
  while it runs was invisible until restart — now it is detected
  without one (adapted from desktop-cc-gui's registry PATH re-read).

## 0.7.0 — 2026-10-24

### Added — mission runner (staged DAG workflows)

- **Resident mission DAG runner** — staged agent workflows with
  `input | agent | human | output` nodes over condition-routed edges
  (`key=value` / `key!=value`; `and` binds over `or`; missing key ⇒
  false; condition-less edges are the fallback taken only when nothing
  else matched). SQLite is the truth: every transition persists before
  it fans out, run status always derives from the task states, and a
  daemon restart converges unfinished runs to `interrupted + cancelled`
  — never faked as still-running. Agent nodes run as real damon turns
  on per-node sessions (transcripts searchable via `session.search`),
  their final assistant message parses as `key=value` lines into the
  downstream condition context, and failures retry up to
  `settings.retries` before an honest `failed`.
  `settings.concurrency` bounds parallel agent nodes; human nodes park
  at `waiting_human` without occupying a slot. **New methods:**
  `mission.create` (versioned flows — re-creating a flowId inserts the
  next version), `mission.start` (single-flight per run, read-only
  stages REFUSED on backends that cannot enforce a tool allowlist —
  never downgraded), `mission.cancel`, `mission.respond` (approve /
  feedback re-ask / exclude-cascades-downstream; the store CAS is the
  one-winner gate), `mission.list`, `mission.get`, `mission.watch` /
  `mission.unwatch` (progress frames). Session config grows
  `allowedTools` (claude: `--allowedTools t1,t2`) with a matching
  backend capability `tool_allowlist`. The web UI gains a Missions
  drawer: flat runs list, per-node state chips, and inbox
  approve/feedback. Staged limits, on purpose: no `foreach` nodes, no
  channel-based approval, no editing a live mission.


### Added — MCP inventory, probe, and claude-only toggle

- **`mcp.inventory`** — every backend's NATIVE MCP config, read where
  each CLI actually keeps it (paths verified on this machine and/or
  from the CLI's own docs: claude `~/.claude.json` +
  `projects[cwd]` scopes honoring `CLAUDE_CONFIG_DIR`; codex
  `~/.codex/config.toml` `[mcp_servers.*]` honoring `CODEX_HOME`;
  qwen `~/.qwen/settings.json`; opencode
  `$XDG_CONFIG_HOME/opencode/opencode.json`; droid
  `~/.factory/mcp.json`; omp/pi/zcode/mimo report no source rather
  than a guessed path). Per entry: transport, REDACTED
  command/URL (env keys yes / values never; URLs lose userinfo, query
  and fragment; stdio shows the program + an arg count), source file,
  format, content-hash version, enabled state where tracked, and the
  readonly reason where the backend has no toggle. A config file that
  fails to parse reports its error per source — the inventory never
  aborts. **`mcp.probe {backend, name}`** — a REAL MCP handshake
  against the configured server: stdio spawns it in its own process
  group (killed on exit, 25s cap), HTTP POSTs streamable-HTTP (12s
  cap); walks `initialize` → `notifications/initialized` →
  `tools/list` and returns tool NAMES (≤40), the server's name and
  protocol version. Explicit request only — never scheduled, never
  auto-run — and the server's command/args/env never reach the wire.
  **`mcp.setEnabled`** — claude-only: flips the same per-project
  `disabledMcpServers` switch the claude TUI uses, CAS'd on the
  entry's content-hash version (external edits reject `-32010`), with
  parse-fail-never-writes, serialized same-path writes, and atomic
  replace; every other backend is readonly with the reason. New
  serde_json feature: `preserve_order` (no new dependency) so
  rewriting a user's config file preserves its key order.

### Added — native history auto-scanner

- **`session.rescan`** — the daemon now discovers everything the CLIs
  ever created outside Damon: one sweep walks every backend's own
  native session storage (through each backend's discovery, honoring
  env overrides like `CLAUDE_CONFIG_DIR` / `FACTORY_HOME_OVERRIDE`)
  and creates damon bookmark rows — id, backend, native handle, cwd,
  title — so pre-damon sessions show up in `session.list` and resume
  like any native session. Bookmarks are rows, not transcript copies:
  `session.search` still indexes only messages from damon-run turns
  (Damon has no message-extraction path for native handles yet —
  per-backend transcript extractors are future work). Incremental via stat signatures (size +
  mtime — unchanged files skip entirely; SCAN_REPORT carries
  scanned/reparsed/reused), single-flight globally (a second call
  returns the in-flight scanId), progress events stream to the
  requesting connection, and a failing backend is skipped
  (`skippedBackends`), never an abort. Titles derived from transcript
  heads are noise-filtered (`<file …>` envelopes, `[Image #N, WxH]`
  placeholders, `<command-name>` shells), and head reads are
  byte-capped at 1 MiB in 16 KiB chunks — Codex embeds its full
  base_instructions prompt in line 1. A vanished native file archives
  its damon session (the provider's truth is gone — history kept,
  hidden); `session.delete` on a discovered session tombstones its
  handle so no sweep re-imports it, and re-resuming the same handle
  clears the tombstone. Cadence: boot scan + explicit `session.rescan`;
  `[history] scan_interval_secs` (default 0 = off) adds a timer and
  `[history] enabled = false` turns the automatic sweeps off. The
  scanner never writes or deletes native files. New config section
  `[history]`; new RPC `session.rescan`; `session.import`-listing
  backends gain global discovery + bounded head peeks (16 KiB chunks)
  + noise-title hygiene.

### Added — web device pairing & approval

- **Per-device credentials for remote surfaces** — instead of handing
  every phone the master `auth_token`, the desktop reveals a one-time
  pairing key (`device.pairing_key`, 8 unambiguous chars) and the
  device spends it at `POST /v1/pair {pairingKey, name}`: the key is
  consumed AND rotated in a single locked step (a code opens exactly
  one pairing), a `pending web_devices` row is created (store
  migration to user_version 7), and the device receives its token
  once — stored SHA-256-hashed daemon-side, never in plaintext.
  `POST /v1/pair/status` is the waiting page's poll; a trusted surface
  approves via `device.approve` (rename/revoke/list alongside, revoke
  kills the credential immediately — it doubles as deny). Approved
  devices mint WS tickets at `POST /v1/ws_ticket` with
  `{"deviceToken": …}` as an alternative to the master bearer; the
  master path is byte-for-byte unchanged and non-loopback binds still
  refuse to start without a resolvable master token. `hello` carries
  `remoteClients` (live non-loopback `/ws` count) for a "remote
  control active" badge; the settings drawer gains pairing-key
  reveal/copy, pending approve/deny, rename/revoke with last-seen, and
  a "pair this device" form for directly-reachable origins (relay-mode
  devices keep the master-token login — device tokens are a
  direct-reach surface today).

### Added — CLI lifecycle manager (version probes, update plans, explicit updates)

- **`backend.versions` / `backend.update_plan` / `backend.update` /
  `backend.update_cancel`** — the "your codex is 4 versions behind"
  loop closed: per-backend `--version` probes (10s cap) and npm-latest
  checks (15s cap) run only on explicit request (never scheduled),
  concurrently. The npm map is verified against each CLI's own install
  docs (claude `@anthropic-ai/claude-code`, codex `@openai/codex`, omp
  `@oh-my-pi/pi-coding-agent`, pi `@earendil-works/pi-coding-agent`,
  qwen `@qwen-code/qwen-code`, opencode `opencode-ai`); droid and mimo
  ship native installers (official one-liners are the update path,
  `updateKind: "manual"`), and zcode has no verified channel
  (`updateKind: "unknown"`, blockers only) — nothing is guessed.
  `backend.update` executes the exact argv its plan previewed (one
  argv construction serves both), streams per-line-capped progress to
  the requesting connection, and is cancellable; `damond doctor` now
  reports installed versions (same 10s cap, degrading to "version
  unknown"). The web UI's settings drawer lists versions with an
  update button (plan confirm → streamed output). Process access sits
  behind an injectable runner, so tests stay process/network-free.

### Added — durable plan-review / approval gate

- **Typed plan review** (`plan.list` / `plan.respond`) with a durable
  `plan_reviews` table (store migration to user_version 6): a
  `kind: plan` ask (claude's ExitPlanMode) now records sessionId +
  planId + revision with the verbatim plan text and a content hash; a
  re-ask while the review is still open chains as revision+1 and
  supersedes the old revision. `plan.respond` is an expectedRevision
  CAS gate — two surfaces answering the same revision resolve to
  exactly one win plus a typed `-32009` (`PLAN_CONFLICT`) for the
  loser, and a decision on a stale or closed revision never reaches
  the agent. The decision intent is persisted BEFORE the native
  relay: a failed relay leaves the record and reopens the row (never
  a fake success). Approving an incomplete plan and feedback-less
  `request_changes` refuse with `-32602`; `defer` records
  non-terminally without touching the live ask. `permission.respond`
  on a plan ask lands its decision in the same durable row, so
  pre-gate clients keep working. Chat cards render the plan
  (truncated) and route allow/deny through the gate; the web UI's
  approval dock shows revision + content with approve /
  request-changes (feedback input) / defer. When the turn ends,
  still-open reviews expire (recorded intents survive). `permission.kind`
  gains the `plan` variant; backends without plan asks never create
  rows.

### Added — granted roots (inline access widening), usage aggregates, web UI refinements

- **Granted roots** (`file.grant` / `file.grants` / `file.ungrant`) —
  the loop-closer for a headless agent that hit an out-of-workspace
  denial: the user grants an extra directory (absolute, must exist and
  be a directory, canonicalized; duplicate grants are idempotent), the
  grant persists in a new `granted_roots` table (store migration to
  user_version 5; per-project scope, NULL = global), the daemon-side
  `file.*` jail widens immediately for sessions in scope, and the
  next backend launch rides one `--add-dir <root>` per effective grant
  on claude (backends without a native equivalent are not faked).
  `file.ungrant` re-confines; revocation matches the stored canonical
  root, so a deleted grant directory stays revocable. Chat channels
  get the same loop-closer as `!grant <dir>` / `!grants` /
  `!ungrant <dir>`; the web UI's settings drawer lists effective
  grants, adds (directory path input), and revokes.
- **`usage.summary` / `usage.clear`** — usage rollup grouped per
  (local day × backend × model) with a window total; `days` defaults
  to 7 (today inclusive) and `tzOffsetMinutes` shifts the UTC stamps
  into the caller's calendar so buckets match it. `usage.clear`
  deletes every usage row (sessions and messages untouched).
- **Web UI** — find bar, long-message collapse, and a crash watchdog.

### Fixed — CJK and short-token full-text search

- The FTS5 index now uses the **trigram tokenizer** (store migration
  to user_version 4 drops, recreates, and rebuilds the index), so
  substring search works inside CJK runs: `damon search "커밋"` finds
  "커밋 메시지" — under the previous unicode61 tokenizer the whole run
  indexed as one token and matched nothing.
- Query terms shorter than the trigram minimum (3 characters) fall
  back to an exact-substring LIKE path with AND semantics (NOT-operand
  exclusions honored) instead of being silently dropped by MATCH; a
  query built only of such terms returns newest-first hits with a
  Rust-built snippet instead of ranked ones.

### Added — codex / qwen / omp / pi / droid / zcode capability expansion (verified against the installed CLIs' native protocols)

- **codex** — `session.create` with `mcp_servers` now passes a
  `config` override on `thread/start` (`mcp_servers.<name>` under the
  hood, exactly what `codex mcp add` writes), and Damon modes map to
  `approvalPolicy` + `sandbox`/`sandboxPolicy` sent on `thread/start`
  and re-applied on every `turn/start` ("this turn and subsequent
  turns"), so `session.set_mode` and `session.set_model` (turn-level
  model override) work mid-session. Catalog exposes `default`,
  `read-only`, `full-access`.
- **qwen** — MCP servers pass via `--mcp-config` (same
  `{"mcpServers": …}` contract as claude), and the Task tool's
  tool_use/tool_result pairs now raise subagent lifecycle events via
  the shared stream-json parser (qwen's subagent tool is Task +
  `subagent_type`, identical to claude's).
- **omp / pi** — `session.list_importable` scans the CLI's own session
  storage (`$PI_CODING_AGENT_DIR` / `~/.omp/agent` / `~/.pi/agent`,
  `sessions/<cwd-slug>/*.jsonl`), parses the `{"type":"session"}`
  header for id/title/cwd, filters by exact cwd, newest first.
  Nested subagent transcripts are excluded.
- **droid** — session import scans `~/.factory/sessions/<slug>/*.jsonl`
  (`session_start` headers); `session.set_mode` maps to
  `droid.update_session_settings {autonomyLevel}` (`low`/`medium`/
  `high`, matching the CLI's `--auto` vocabulary); `session.set_model`
  passes `modelId`, and the catalog comes from a live
  `droid.list_models` probe; MCP servers register post-initialize via
  `droid.add_mcp_server` (stdio). Steering stays off: the wire has no
  steer method — mid-turn `add_user_message` feeds the next-turn
  queue, not the open turn.
- **zcode** — session import uses the app-server's `session/list`
  (workspace-filtered); modes are the protocol's own enum (`plan`,
  `build`, `edit`, `yolo`, `auto`, default `build`) switched via
  `session/setMode`; `session.set_model` sends
  `session/setModel {providerId, modelId}` (and `session/create`'s
  model field was fixed to that shape); MCP servers ride
  `session/create` as the protocol's `mcpServers` array
  (`[{name, command, args, env:[{name,value}]}]`). Subagent events
  stay off: `session/subagents` is a pull request over store-backed
  sessions, with no push notification family to stream.
- `rewind` stays off everywhere (the droid/zcode/codex/opencode wires
  have rewind primitives, but Damon has no rewind RPC consumer yet).

### Added — opencode/mimo capability expansion (live-verified against opencode 1.18.32)

- **Session import** — `session.list_importable` now lists real
  opencode sessions: `GET /session?directory=<cwd>` (empty array for a
  fresh directory), mapped to Damon's import shape with title, cwd,
  and modified time (the wire carries epoch milliseconds).
- **Reasoning streaming** — `message.part.updated` frames with
  `part.type "reasoning"` (thinking models) now flow into the timeline
  as reasoning items, with the same snapshot-tail dedup text parts use,
  so persistence never double-counts a snapshot.
- **MCP registration on spawned servers** — `session.new` with
  `mcp_servers` now registers each server via `POST /mcp`
  (`{type:"local", command:[…argv], environment, enabled}`). Only on
  servers Damon spawned itself: opencode has no MCP remove endpoint,
  so Damon never rewires an adopted listener that belongs to the user.
- **Agent modes** — the catalog now carries opencode's primary agents
  (`build`, `plan`; hidden machinery like compaction/summary is
  filtered) from `GET /agent`, and `session.set_mode` switches via
  `POST /api/session/:id/agent` — verified to flip the session's
  `agent` for subsequent turns.
- **Model switching + catalog** — `session.set_model` posts
  `POST /api/session/:id/model` (`{"model": {providerID, id}}` — both
  ModelRef fields required, so ids are `provider/model`), and
  `fetch_catalog` now lists `GET /api/model` entries, honestly empty
  when the server holds no provider credentials.
- **Mid-turn steering** — sending a message while a turn is running
  (prompt_async on a busy session) is accepted by opencode and
  injected into the running turn as the model's next step; the turn
  still settles with a single idle, so surfaces see one
  `turn_completed`. If the expected turn already settled, Damon
  reports steering unavailable so the message queues as a normal
  follow-up turn instead.
- Capability flags flipped accordingly (`rewind` stays off — no Damon
  consumer); sessions inherit the client's set instead of recomputing
  it.

### Added — mid-turn question cards (design ported from desktop-cc-gui's `answer_question`, MIT)

- **Structured question cards end to end.** Every backend that asks the
  user a question mid-turn (claude's AskUserQuestion, codex
  `requestUserInput`, omp `select`/`input` dialogs, zcode
  `requestUserInput`, droid `ask_user`, opencode question batches) now
  normalizes into a `questions` payload on the `permission_requested`
  event (`kind: "question"`, `{question, header?, options,
  multiSelect}`), so every surface renders one consistent card instead
  of a raw-input allow/deny. Claude's AskUserQuestion previously
  surfaced as a generic tool approval with the questions buried in raw
  JSON; opencode truncated batches to the first question.
- **Answers flow back canonically.** `permission.respond` accepts an
  `answers` map (`{question → label | [labels] | typed string}`) on the
  allow response; each backend converts it to its own wire shape
  (claude merges it into `updatedInput`, opencode aligns it to
  per-question label arrays, droid rebuilds its index-keyed records).
  An allow **without** answers is a skip; `Deny` refuses the ask.
- **A failed delivery no longer kills the card.** Every backend now
  removes a pending ask only *after* the answer reached the agent
  (peek-then-remove) — a transport error leaves the card answerable,
  and answering an unknown id fails with a new typed `-32008
  ASK_NOT_FOUND` instead of a generic `-32000`, so clients can tell a
  retryable miss from a settled card.
- **No zombie cards.** Claude's `control_cancel_request` (the CLI
  withdrawing its question) now settles the pending ask, and any ask
  still parked when a turn ends settles with a `permission_resolved`
  event before the terminal event.
- **Web UI question cards** — per-question option buttons
  (radio/toggle), an "Other…" free-text fallback, Answer/Skip/Decline,
  and the card stays up when a respond fails. Also fixed: the tool
  permission card used to close before the respond resolved.
- **Chat bridges answer questions** (Telegram/Discord/Slack): a single-
  question card renders one button per option plus the `❓` option list
  (letters a/b/c… for button-less clients), any other text from the
  requester becomes the answer, `!skip` dismisses, and multi-question
  batches point at the web UI. The usual identity checks apply
  unchanged.

### Fixed — todo cards survive turn boundaries

- The turn's final task-list snapshot now persists as a `todo` row
  (items in `data.items`) and replays for late subscribers, so a
  session reopened from history — refresh, another surface, daemon
  restart — shows the ending task list instead of a live-only card
  that evaporated with the turn. Intermediate snapshots stay
  live-only (backends re-send the whole list; one final row, never
  one per update). The web UI renders the persisted row through the
  same card as the live event.

### Fixed — codex stops advertising mode switching it can't do

- Codex advertised `dynamic_modes` and a `default/plan/full-access`
  mode catalog, but the app-server wire has no place to carry a mode
  (`thread/start` takes model+cwd only, and there is no mode control
  request) — the UI showed a picker whose choices did nothing, and a
  `session.set_mode` call answered `-32002`. The capability and
  catalog entries are gone until real wire support lands, so clients
  hide the affordance instead of surfacing a dead control.

## 0.6.0 — 2026-09-27

### Added — git worktree workspaces (design ported from desktop-cc-gui's `git_worktree.rs`, MIT)

- **`worktree.*` RPC surface** — one PR, one isolated agent workspace:
  `worktree.create` fetches `+refs/pull/<n>/head` (or a branch) and
  checks it out as a `git worktree` in a staged pipeline
  (validate → fetch → add → register → done), registering it as a
  `kind:"worktree"` project row nested under the repo's own project
  (auto-created on first use). `session.create {projectId}` lands an
  agent inside the isolated checkout; the default layout is a sibling
  `<repo>-worktrees/<branch>` directory so the main checkout stays
  clean. All git goes through the CLI (killable mid-fetch, honest
  stderr); no libgit2 dependency.
- **Progress + cancellation** — each stage pushes a
  `worktree.progress` frame to the requesting connection;
  `worktree.cancel` kills the in-flight git process group (unix
  process group / Windows `taskkill /T`) between and during stages.
  A retry of a finished creation adopts the existing worktree
  (`resumed: true`) instead of bouncing off `branch_exists`.
- **Removal semantics** — `worktree.remove` deletes the project row
  first, so a bound-sessions refusal aborts before any git effect;
  then `git worktree remove --force` with a direct-delete + `prune`
  fallback (`orphanDirectory`), and optional branch deletion
  (`-d` then `-D`, `branchKeptReason` reports why a branch survived).
- **PR resolution** — `worktree.resolve_pr` maps `1842` / `#1842` /
  PR URLs to `owner/repo`, enriching title/state via `gh pr view`
  behind a 3s deadline — a missing or hung gh degrades to
  number+slug, never blocks the dialog. Suggested branch/path and
  conflict flags pre-flight the form.
- **Typed errors** — failures carry `-32007` with the machine kind in
  `error.data.kind` (`pr_not_found`, `branch_exists`,
  `branch_checked_out`, `sparse_checkout_empty`, `not_allowed`, …);
  `allowed_dirs` gates the resolved worktree path exactly like
  session cwds.
- **Surfaces** — `damon worktree create|list|remove|pr` CLI group
  (create streams stage lines to stderr) and a web-UI dialog
  (⑂ Worktrees): repo defaults to the open session's cwd, PR preview,
  live progress, "start a session here" (renames to `PR #N`), list
  with open/remove. `project.list`/`project.get` now expose
  `kind`/`parentId`/`meta` (additive).
- **Tests** — `tests/worktree.rs`: real-git integration against a
  local bare origin with a pushed `refs/pull/7/head` (no network):
  happy path + progress frames, resume, branch_exists, remove +
  bound-session refusal, dir_exists with the user directory
  untouched, the allowed_dirs gate, resolve_pr forms/degradation, and
  the method-catalog check.

### Added — skills hub + prompt library (design ported from desktop-cc-gui's `skills_hub`, MIT)

- **`skills.*` RPC surface** — install agent-skill packages into the
  managed store (`<data_dir>/skills-hub/`) and sync them into every
  targeted CLI's native skills directory (`~/.claude/skills`,
  `~/.codex/skills`, pi/omp/opencode homes — env overrides honored) as
  a symlink with a copy fallback. The CLIs keep loading skills
  themselves; `catalog.commands` picks synced skills up with no extra
  wiring. Targets whose engine home does not exist report failure
  instead of creating it.
- **Lifecycle** — uninstall to a 5-minute restorable trash, restore,
  per-skill target reconciliation, local import (copy into the store,
  the user's original preserved forever), read-only sources listed
  (codex `.system`, plugin caches) but never importable. Mutations
  serialize behind a lock; per-target results are reported, never
  swallowed.
- **Discovery** — GitHub Trees API scans of the registered repos
  (200/repo, branch fallback, concurrency-bounded), skills.sh search
  and popular lists, update checks against recorded source
  signatures — all behind fingerprint+TTL disk caches. Hub errors
  carry a taxonomy in `error.data.code` (`conflict`, `rate_limited`,
  `readonly`, …); rate limits surface, never retry blindly.
- **Prompt library (`prompts.*`)** — reusable markdown prompts with
  light frontmatter at `<cwd>/.damon/prompts/` (gated by
  `allowed_dirs`) and `<data_dir>/prompts/`; CRUD plus scope moves,
  distinct from the `prompt.*` send-history.
- **Web UI** — a Skills panel (Installed / Browse / Prompts tabs:
  sync-state chips, target toggles, install with force-confirm on
  conflicts, prompt editor) and the composer's `!` prompt picker that
  inserts a prompt's body on demand.
- **CLI** — `damon skills list/targets/search/popular/discover/install/uninstall/restore/show/repos`.
- **Config** — `[skills] enabled` (default true, hot-reloaded;
  `-32002` when off), `default_targets`, `extra_repos`.

### Added — streaming reveal pipeline (web UI)

- **Paced text reveal** — streaming replies now flow out over the
  provider's arrival cadence instead of landing each batch in one
  frame. A tail-anchored cursor (`holdback`) tracks unrevealed
  characters, so markdown re-parsing that reshapes the rendered text
  (`# `, `**`, link targets consumed) no longer resets the reveal and
  dumps the backlog; per-frame steps stay small and everything is on
  screen within 240ms of arrival. Grapheme-safe for CJK, emoji, flags
  and combining marks (`Intl.Segmenter`). `prefers-reduced-motion`,
  hidden tabs (rAF stalls — a 100ms timer fallback plus a stall
  watchdog settle everything), turn end and session switch all bypass
  the animation. Thinking panels get the same pacing.
- **Layered rendering** — deltas coalesce at rAF + 100ms fallback;
  full-document markdown parses are throttled by document length
  (32/64/128ms) with a bounded backoff from the measured commit cost;
  per-frame work is only the reveal spans the cursor crosses.
- **Syntax highlighting** — fenced code renders through a vendored
  highlight.js custom build (v11.12.0, 20 grammars, served same-origin
  at `/hljs.js` to honor the CSP; `src/hljs.LICENSE.md` carries the
  notice). Still-growing fences stay plain during a stream and light
  up when their closing marker lands; highlighted HTML is served from
  a bounded LRU (32 entries / 256k chars) so re-parsing stays cheap.
- New asset `/stream-reveal.js` (the `DamonStreamReveal` classic
  script, ported from desktop-cc-gui's MIT-licensed pipeline) served
  like `/relay-client.js` so Node tests load it exactly like a
  browser; `npm/stream-reveal.test.mjs` ports upstream's regression
  battery (27 tests, including a replay of a real OMP arrival trace).
- Smoke hook: `/ui?revealDemo=1` drives the real pipeline with a
  synthetic 144ms-cadence turn — no daemon backend needed.

### Added — composer support (RPC)

- **`catalog.commands`** — the `/` picker catalog: command and skill
  files the installed CLIs already expand. Workspace
  `.claude/commands` (recursive `.md`, `:`-joined directory names,
  frontmatter `name`/`description`/`argument-hint`) and
  `.claude/skills`, plus the global roots the CLIs honor
  (`CLAUDE_CONFIG_DIR`/`~/.claude`, `CODEX_HOME`/`~/.codex/skills`
  including `.system`, `~/.agents/skills`). Workspace entries shadow
  same-named global ones; the daemon never expands `/name` itself.
- **`file.index`** — the `@path` picker index: one ripgrep-walker
  (`ignore` crate) pass over the picker root. `.gitignore`/`.ignore`/
  global excludes honored even outside a repo, hidden entries skipped,
  `node_modules`/`target` pruned unconditionally, symlinks never
  followed. Bounded at 10 000 entries / 512 KiB with a `truncated`
  flag, safely under the 1 MiB frame budget.
- **`prompt.add` / `prompt.recent`** — daemon-side prompt history for
  ghost completion and arrow-key recall: per-cwd, newest-200, upsert
  bumps the use count. Stored in SQLite so every surface shares it —
  a phone on the relay sees the desktop's completions.
- The three share one root selector: named session's stored cwd
  (the `file.*` jail), else a client cwd through the same
  `allowed_dirs` gate as `session.create`, else the daemon working
  directory (exactly where a cwd-less `session.create` lands).

### Changed — the catalog only admits fully-drivable CLIs

Every listed backend speaks a native bidirectional protocol — token
streaming, mid-turn permission asks, and interrupt all relay — each
verified live against the real binary.

- **Added `droid`** (Factory): `droid exec` stream-jsonrpc —
  initialize/load_session, `droid.request_permission` answered
  end-to-end (verified 0.228.0). Custom models and auth stay in the
  CLI's own `~/.factory` settings.
- **Added `opencode` + `mimo`** (one surface, two CLIs): adopts a
  healthy `opencode serve` on :4096 or spawns one (password + basic
  auth); sessions over HTTP, events over SSE, permission/question
  reply endpoints, abort (verified 1.18.32).
- **Added `zcode`** (Z.ai GLM Coding Plan): `zcode app-server --stdio`
  dialect — no `jsonrpc` field, runtime/capabilities boot,
  interaction/requestPermission with per-option response payloads that
  must be echoed back or the session wedges (verified 3.14.3).
- **Added `pi`**: omp's rpc wire family (ready/negotiate, extension
  dialogs); no mode switches surfaced — pi's tools run under its own
  trust model.
- **`qwen` rewritten** as bidirectional stream-json with a
  Claude-shaped control plane; permission asks and interrupts relay
  (verified 0.24.6); image attachments are rejected loudly (text
  blocks only).
- **`codex`**: `--enable default_mode_request_user_input` turns on the
  model's mid-turn question channel (verified 0.157.1).
- **Dropped the unverified one-shot dialects** — `cursor`, `amp`,
  `kimi`, `gemini` — whose headless modes are output-only (no
  permission/question wire). `streamjson.rs` shrinks to the shared
  engine the surviving dialects use, the transport gains the
  bidirectional plumbing, and session turns re-read the live
  persistence handle so native ids reported mid-conversation are
  adopted.

## 0.5.0 — 2026-09-27

### Added — the web UI through the relay (anywhere, no VPN)

- **`damon-relay` serves the chat UI** — the bundled single-page UI is
  now available at the relay's own root (`/`, `/ui`) plus its
  `/relay-client.js` and PWA assets. Open the relay host in any phone
  or laptop browser, enter the daemon name + auth token, and the page
  connects back through the same relay: no inbound port on the daemon,
  no VPN, nothing to host.
- **Browser E2E relay client (`DamonRelay`)** — a dependency-free
  WebSocket shim (`src/relay-client.js`, loaded by the UI wherever it
  is served) that runs the exact Rust relay handshake: X25519 ephemeral
  key exchange, the client-first `sha256(token ‖ …)` proof with the
  `s256` stretched negotiation, and direction-separated AES-256-GCM
  frames with strict sequence numbers. Crypto is pure JS on purpose —
  `crypto.subtle` only exists in secure contexts, and self-hosted
  relays are typically plain `ws://` — and self-tests against
  published vectors (RFC 7748, the Rust proof vectors) on first
  connect. A 30s encrypted `hello` keepalive replaces WebSocket pings
  (browsers can't send them) to keep the relay's 120s idle reaper fed.
- **UI remote mode** — the auth card gains a direct/relay switch
  (auto-defaulted by where the page is served from), persisted per
  tab; reconnect and auth-failure handling work through the relay like
  the local path. The daemon also serves `/relay-client.js` so a
  locally-opened page can switch to relay mode without redeploying.
- **Verified byte-for-byte against the Rust implementation**: npm
  `relay.test.mjs` cross-checks sha256/X25519/AES-256-GCM against
  Node's native crypto and the Rust proof vectors, and — with the
  debug binaries built — runs a full E2E: JS handshake ↔ real
  `damon-relay` + `damond`, RPC round trips, and wrong-token rejection.

### Added — cross-surface session pickup and notifications

- **`!sessions` / `!resume <id|title>`** — continue desk work from the
  phone. `!sessions` lists recent sessions from every surface (the
  current one marked), `!resume` adopts one into the chat: it is
  brought live through the persisted resume handle, the chat→session
  mapping is rebound (persisted as before), and the session is
  auto-watched. Resolution accepts an exact id, a unique id prefix, or
  a unique case-insensitive title fragment — whatever a phone keyboard
  can produce.
- **`!watch` / `!unwatch <id|prefix|all>`** — follow a live session
  without adopting it. When a watched session finishes a turn, fails,
  is canceled, or asks for permission — on ANY surface (web UI, CLI,
  another chat) — the chat is pinged; a permission ask delivered this
  way is answerable from the chat with the same `allow`/`deny`/`always`
  replies (routed straight to `permission.respond`). Watched sessions
  that this bridge is currently streaming to a chat never double-notify.
- **`session.watch` / `session.unwatch`** — the wire counterpart:
  subscribe/unsubscribe one connection to a live session's events
  without creating/resuming/turning on it. Watches are per-connection —
  the bridge re-issues them after every reconnect and restores the
  registry (one daemon-side `channel_state` row) on restart.

### Added — detached turns (mobile-friendly)

- **`turn.start {detach: true}`** — a turn that outlives its client.
  The response returns immediately (`{turnId, detached: true}`) and a
  background collector finishes the turn on a task no connection owns:
  disconnecting never cancels it. This is the mobile case — a locked
  phone or a wifi→cellular handoff drops the socket mid-turn, which
  used to cancel the running work. `turn.cancel`, a deny-with-
  `interrupt`, and `timeoutSecs` still end a detached turn early.
  Persistence, broadcast events, replay, the `busy` claim, idle-reap
  protection, and the 64-prompt concurrency cap are identical to
  blocking turns, so a reconnecting client (or a second client) picks
  the turn up through the normal replay path — in-flight journal while
  it runs, store rows once it ends. Blocking `turn.start` is unchanged:
  disconnect still cancels unowned turns.
- **Web UI** sends detached turns and drives its busy state from turn
  events instead of the `turn.start` await; on reconnect it restores
  the running indicator from `session.status` when a detached turn
  survived the drop.
- **Node/Python SDKs** expose `prompt(..., { detach: true })` /
  `prompt(..., detach=True)`.

### Added — phase-5 SDK resilience and projects

- **npm TypeScript types** — `client.d.mts` ships with the package
  (`exports["."].types`), covering the full public surface: typed
  `ClientEvent` union, `StreamEvent`, permission/response shapes,
  session/project rows, and the `autoResume` option. `npm run
  typecheck` (tsc --strict, new typescript devDependency) compiles a
  `types-smoke.ts` exercising every declaration — the documented
  Electron/Tauri embedders finally get IDE support.
- **Auto-resubscribe on reconnect (all three SDKs)** — the Rust
  (`ConnectOptions { auto_resume }`, default on), npm
  (`{ autoResume }` on connect/connectRelay), and Python
  (`auto_resume=True`) clients now remember every session they
  created/resumed/prompted and re-issue `session.resume` for each
  after a redial lands. The daemon re-attaches the backend and replays
  missed events (tagged `replay: true`), so subscriptions survive
  daemon restarts transparently — the core headless-runner flow that
  used to be every caller's manual chore. Fire-and-forget: a dropped
  session surfaces on the next real call, never as a reconnect
  failure. The Rust supervisor shares the request id space with the
  caller (a second counter would collide in the pending map).
- **Projects / workspace abstraction** — `project.create/list/get/
  set_defaults/delete` over a new `projects` table; sessions gain a
  `project_id` (column-existence migration). `session.create
  {projectId}` scopes the session: the project root becomes the cwd
  default and its defaults (`backend`/`model`/`mode`/`mcpServers`)
  fill whatever the request left unset — explicit params always win,
  and the daemon-resolved model is now persisted on the session row
  (`set_session_model`, revived with a producer). `session.list`,
  `session.search`, and the global `session.usage` accept a
  `projectId` filter; `project.delete` refuses while sessions are
  still bound. Unknown defaults keys fail at `project.create` time,
  not at the first session that consumes them.
- **`turn.start {detach}`** (concurrent work landed mid-phase) — a
  detached turn resolves immediately `{turnId, detached: true}` and
  outlives its connection; disconnect no longer cancels it. Completing
  the wiring here: `start_turn` now races the disconnect token (a
  backend that parks inside its start path — the mock's hang knob, a
  slow agent boot — could otherwise hold the busy claim with no
  connection left to answer for it), and the mock grew a
  detached-friendly hang so the detached reply arrives before the
  park.

### Added — phase-4 file API and channel persistence

- **`file.read` / `file.write` / `file.list`** — client-facing file
  access jailed to the session's stored cwd. Paths resolve relative
  (or absolute-inside); the jail is enforced after best-effort
  canonicalization (existing symlink hops resolve, a write target
  resolves through its deepest existing ancestor so a symlinked cwd
  still admits new files, lexical `..` folding covers the rest) and
  every escape fails closed with `-32602`. Caps: 512 KiB reads
  (base64 body fits the 1 MiB frame budget, `-32005` over), 1 MiB
  decoded writes, 1000 listing entries. Unlocks channel attachments
  and UI file browsing on the same surface.
- **`channel.get/set/delete_state` + bridge persistence** — a
  daemon-side `channel_state` table (conv_id, key) that the chat
  bridges now back their in-memory maps with: the chat→session
  mapping and the `!cwd`/`!agent` prefs survive a bridge restart (a
  fresh Bridge reattaches the same session instead of silently
  resetting the conversation to defaults), the 24h cache eviction
  re-loads from state instead of dropping context, and `!new`/
  `!delete`/backend switches clear the persisted mapping so a restart
  never resurrects a replaced session. Persistence failures warn and
  degrade to the old in-memory behavior.

### Added — phase-3 lifecycle and ops

- **`session.status`** — live-session introspection over RPC:
  `{sessionId, backend, busy, idleSecs}` for every resident backend
  process. Complements the `/metrics` gauges with per-session detail.
- **`session.restart`** — kill the live backend (crashed, wedged, or
  healthy) and reattach through the persisted handle in one call;
  returns the resume shape. Mid-turn restarts refuse with `-32006`
  instead of killing the turn's process underneath the collector.
- **`session.set_pinned` / `session.set_archived`** — pinned rows
  float to the front of `session.list` (which now reports `pinned`/
  `archived` per row and accepts `includeArchived`); both flags are
  exempt from the `session_retention_days` sweep. Schema columns are
  added by the existing column-existence migration.
- **`logs.tail` / `logs.follow` + `damon logs [-f] [--lines N]`** —
  the daemon tees its formatted log output (ANSI off) into a bounded
  in-process ring (2000 lines). `logs.tail` serves the recent window;
  `logs.follow` opts a connection into a live `log.line` push per new
  line (same envelope family as `session.event`, so it works through
  the relay). `damon logs -f` prints the backlog then streams; Ctrl-C
  stops. Console output is unchanged.


- **Slack native permission buttons** — the old "interactive blocks
  need a public request URL" rationale only holds for HTTP apps:
  with Socket Mode, `block_actions` presses arrive on the WebSocket
  the bridge already holds. `send_permission` now posts a Block Kit
  card (allow / scoped-always / deny with primary/danger styles, the
  title mrkdwn-escaped), a press acks the envelope, strips the
  buttons via `chat.update` (so a resolved card can't be re-pressed
  into a literal "allow" prompt), and synthesizes the typed-reply
  Incoming — same word, same presser, so the bridge's pending-lane
  and identity checks apply unchanged. One-time app config: enable
  Interactivity with Socket Mode. Blocks shapes pinned by a mock-
  server test; UNVERIFIED against a live workspace, like the upload
  flow.
- **Discord inbound attachments** — `MESSAGE_CREATE` attachments map
  to lazy `Url` attachments (CDN URLs are public and signed; fetched
  at prompt time like Slack's `url_private`), replacing the
  "attachments aren't supported on this channel yet" notice. A
  mention + file with no text is now a real prompt.
- **OMP compaction events** — `auto_compaction_start`/`_end` frames
  map to the same normalized `Compaction` timeline item codex emits
  (previously `{}`-dropped), so context-compaction boundaries render
  and persist uniformly across backends.
- **FTS prefix search** — a trailing `term*` becomes an FTS5 prefix
  query (`error*` matches `errors`); quote-wrapping used to swallow
  the star so prefix searches silently degraded to exact matches. A
  bare `*` searches nothing.
- **Claude catalog + import titles** — the model picker offers the
  CLI's stable alias names (`sonnet`/`opus`/`opusplan`; full model
  ids still pass through `set_model`), and imported sessions carry a
  title extracted from the transcript's first user message
  (whitespace-collapsed, 80-byte cap) instead of `None`.
- **Gemini mode honesty** — mode descriptions now say what the ids
  actually do in headless mode: `default` and `bypassPermissions`
  both auto-approve (no permission wire), `acceptEdits` maps to
  `auto_edit`, `plan` to `plan`. A picker no longer implies
  "default" will ask first.

### Fixed — phase-1 defect sweep

- **Concurrent `turn.start` on one session is rejected** with a new
  typed error (`-32006`, "a turn is already running on this session")
  instead of running two collectors on the same broadcast — which
  double-persisted every event and let disconnect cancel the wrong
  turn. The busy claim is now taken atomically in the dispatcher and
  released by a guard on every exit path (a rejected turn can no
  longer wedge the session).
- **Failed turns leave a durable marker**: a backend `turn_failed` now
  persists an `error` row (role `error`, reason in `data.content`).
  `session.messages`/`session.export` show why a prompt has no answer,
  and a late subscriber's replay re-raises it as a timeline
  `error {message}` item — reconnecting clients no longer lose the
  failure reason entirely. New `TimelineItem::Error` carries it on the
  wire; the web UI renders the stored row as an error bubble.
- **Backend compaction events are persisted** as `compaction` rows
  (codex already emitted the timeline item; the store dropped it).
  Compaction boundaries are now part of the searchable transcript and
  replay; the web UI renders the stored row with the same collapsed
  card as the live event.
- **`session.fork` copies the backend resume handle** — the fork is
  resumable. Both rows share the native handle only until each runs
  its next turn (run_turn rebinds a session to its own fresh native
  handle afterwards); `upto` still bounds the copied store history
  only, the native transcript replays in full on resume.
- **`session.close` RPC added** — kills the live backend process,
  keeps the row and history, frees a `max_sessions` slot, idempotent.
  The `SESSION_LIMIT` error message always told clients to "close,
  delete, or let idle sessions reap first"; close now actually exists
  on the wire. Documented in `docs/protocol-v2.md` and the
  self-describing `rpc_methods()` schema.
- **`allowed_dirs` config** — optional cwd allowlist gating
  `session.create`, both `session.resume` paths, and
  `session.import`. Component-wise prefix after best-effort
  canonicalization (`/a/b` admits `/a/b/c`, not `/a/bc`); unset keeps
  the zero-config default of unrestricted. Fail-closed for
  remote/TLS deployments where the shared token would otherwise let
  an agent process run anywhere. Hot-reloaded.
- **Store v3 migration re-indexes legacy FTS rows**: the v1 backfill
  only indexed plain-string `content`, so older array-form messages
  (text parts, tool payloads — exactly what the current extractor
  handles) were silently unsearchable. Reopening the store re-runs
  `fts_text` over every message missing from the index (idempotent)
  and stamps `user_version = 3`.
- **npm client surfaces the `replay` flag** on `events()` — JS
  consumers can finally tell catch-up history from live frames after
  a reconnect, matching the Rust and Python clients (one-field fix,
  pinned by a new test).
- **Schema test completeness**: the expected-method list in
  `tests/rpc.rs` now includes `session.fork` (it was missing — a
  schema regression on fork would have passed) and `session.close`.

### Added — P3 infrastructure sweep


- **Typed JSON-RPC error codes** — parse/invalid-request/method/param
  failures answer with their reserved codes
  (`-32700`/`-32600`/`-32601`/`-32602`) instead of every error being
  `-32000`; an unparseable frame or an id-carrying method-less frame
  now gets an error reply instead of silence. Damon server codes let
  clients degrade gracefully instead of parsing messages: `-32001`
  session-not-live (auto-resume), `-32002` capability-unsupported
  (hide model/mode pickers, queue steer text as the next prompt),
  `-32003` backend-unavailable, `-32004` session-limit, `-32005`
  response-over-budget — a response over the 1 MiB relay frame budget
  fails loudly with a paging hint instead of vanishing into the
  encrypter. Messages are unchanged (string-matching clients keep
  working); codes are documented in `docs/protocol-v2.md`, and the
  Rust client carries them on the error
  (`downcast_ref::<rpc::RpcError>()`); the npm client's existing
  `RpcError.code` now sees real values.
- **`/metrics` overhaul** — `damon_live_sessions` reports the real
  live-session count (it used to count busy turns), with
  `damon_busy_sessions` alongside; new `damon_rpc_requests_total`,
  `damon_rpc_errors_total{code}`, per-backend
  `damon_turns_total{backend,status}`, and a `damon_turn_seconds_*`
  duration histogram (fixed buckets plus sum/count).
- **CI release gating** — the release job now needs `audit`, `deny`,
  and `coverage` in addition to `test`, so a vulnerable or
  license-banned build cannot ship; coverage enforces a 60% line floor
  (`--fail-under-lines`, measured 63.5% at introduction); MSRV is
  declared (`rust-version = "1.95"`) with a CI drift check against the
  pinned toolchain.
- **Release signing (SHA256SUMS + minisign)** — every tag publishes a
  `SHA256SUMS` manifest covering all five tarballs (assembled only
  after each was verified against its build-computed `.sha256`
  sidecar) and, once the `MINISIGN_SECRET_KEY` repo secret is
  registered, a minisign-format signature. `scripts/verify-release.sh`
  checks checksums and signature (signed/tampered/unsigned-advisory/
  unsigned-strict paths all exercised), and `npm install` prefers the
  manifest over per-target sidecars. `docs/release.md` documents the
  one-time key setup.
- **Changelog accuracy** — the missing `0.3.0` section heading is
  restored (its content sat unattributed inside 0.4.0), the post-0.3.0
  additions (chat surface parity, interrupt classification) moved into
  0.4.0 where they belong, and a `0.1.0` section was reconstructed for
  the initial release (no changelog existed at that tag).


### Added — P1 reliability sweep

- **`max_sessions` config** caps live in-memory backend sessions
  (create and resume); going past it fails with a named error until
  sessions are closed, deleted, or reaped. Hot-reloaded.
- **Fresh-session reap grace**: a session that has never run a turn is
  not idle-reaped for its first 60s — the client's
  create→turn.start gap survives even a tiny `agent_idle_secs`.
- **Event replay for late subscribers**: a connection first touching a
  session now receives everything it missed before live streaming —
  persisted history from the store, then the in-flight turn's journal,
  each frame tagged `"replay": true`. Reconnecting mid-turn no longer
  loses the earlier stream; create/resume results report the
  `replayed` count.
- **Discord gateway RESUME (op 6)**: reconnects resume the gateway
  session when it survives (messages missed while disconnected are
  replayed by Discord) and re-identify only on an invalidated session
  (op 9 `d:false`), under the existing exponential backoff. READY's
  `session_id` is tracked; the heartbeat seq resets on fresh identify.
- **Rate-limit handling for channel sends** (shared
  `ratelimit::send_with_rate_limit`): Telegram/Discord/Slack now retry
  429s up to 3 extra attempts honoring `Retry-After` (header or JSON
  body — Discord/Telegram shapes) with exponential fallback, and pace
  the next chunk when an `X-RateLimit-Remaining: 0` bucket is
  exhausted. A second consecutive 429 used to fail the whole turn.
- **Channel bridge delivery failures are logged** (`Bridge::deliver`)
  — a lost final reply, permission prompt, or error notice leaves a
  warn trace instead of vanishing (`let _` everywhere before).
- **Relay link liveness, both ends**: the Rust client pings every 30s
  and self-closes after 120s of inbound silence (channels close,
  callers see it instead of hanging on a half-open socket);
  damon-relay drops client sockets silent for 120s and notifies the
  daemon so its session slot is freed.
- **Opt-in stretched relay proof (`kdf: "s256"`)**: handshakes between
  current clients and daemons iterate sha256 2^16 extra times per
  proof, making offline brute-force of a captured handshake cost 2^16
  compressions per token guess instead of one. Older peers keep the
  single-hash proof (additive negotiation, byte-compatible — pinned by
  cross-implementation test vectors). npm client mirrors it.
- **`permission.respond` deny with `interrupt: true` now actually
  interrupts the turn** — the daemon drives the backend interrupt
  after delivering the denial (previously every backend ignored the
  flag).

### Fixed — P0 defect sweep

- **Persistent sessions no longer hang when the backend process dies.**
  The transport now exposes an exit signal (stdout EOF, read error, or
  shutdown); claude/amp/codex/omp dispatch pumps select on it and fail
  the in-flight turn with `TurnFailed` instead of blocking forever on
  the still-open broadcast channel. One-shot dialects (cursor/kimi/
  qwen) get the guarantee their exit pump was written for — it had the
  same latent hang — and the omp handshake fails fast when the process
  dies before `ready`.
- **Backend stderr is logged, not discarded.** Every capped stderr line
  lands in the daemon log at WARN with the backend command — CLI
  auth/login failures used to look like silent hangs.
- **Codex permission bookkeeping**: `serverRequest/resolved` now also
  matches numeric JSON-RPC ids, so answered asks are actually removed
  from the pending map.
- **RPC self-description matches the dispatch**: `session.messages`
  documents `offset` (it said `before`, which no code reads);
  `permission.respond` now lists its required `requestId`.
- **Capabilities tell the truth**: `rewind` is false everywhere (no
  backend implements it), `subagent_events` false for claude/amp (only
  omp emits `Subagent` events), `mcp_servers` false for codex/omp
  (only claude forwards `session.create`'s `mcpServers` today).
- **amp steering marks the frame** with `steer: true` as its input
  protocol documents; other stream-json dialects steer with a plain
  user frame as before.
- **config.example.toml** no longer ships a commented `[mcp_servers.*]`
  block — uncommenting it would fail startup since 0.4.0 stopped
  parsing the section. It now points at `session.create`'s
  `mcpServers`.

### Added — P2 feature sweep

- **Native permission buttons**: Telegram permission prompts render as an
  inline keyboard and Discord's as component buttons (allow / scoped-always /
  deny derived from the agent's offered actions). A press resolves the ask as
  if the presser typed the reply — the requester-identity check and the
  single-pending-per-conversation lane are unchanged. Slack stays text-only:
  interactive blocks require a public request URL the Socket-Mode-only
  daemon does not host.
- **Per-conversation `!cwd` / `!agent`**: a chat can pin its project
  directory (validated, absolute) and backend (`!agent <id>` validated
  against `backend.list`, resetting the session since backends are fixed at
  create time). Preferences are in-memory like the chat→session map — a
  daemon restart falls back to the configured defaults.
- **Bounded prompt queueing**: a second prompt arriving mid-turn is queued
  (cap 3) and runs when the live turn ends, instead of being rejected;
  `!cancel` drains the queue too.
- **Channel media**: Slack `file_share` attachments now reach the agent
  (`url_private` fetched with the bot token — previously "attachments
  aren't supported"); `ChannelApi::send_media` delivers outbound images on
  Telegram (sendPhoto/sendDocument), Discord (multipart), and Slack
  (files upload v2), ready for backends that emit `images` on assistant
  timeline items.
- **Markdown over channels**: replies render as Telegram HTML (parse-error
  fallback to plain text), and stream flushing is fence-safe — chunks never
  split inside a ``` block (oversized fences split and reopen).
- **Store/RPC**: `session.list` and `session.search` filter by
  `backend`/`cwd`/`tag` (search also `since`/`until`, RFC3339 or date);
  messages carry real `ts` (unix ms — legacy rows clamp to the session's
  creation time for time-filtered search); `session.set_tags`; `session.export`
  (full transcript superset of the CLI export); `session.usage {daily:true,
  days:N}` day-bucketed cost/turn rollup; `session.fork` now copies usage
  history, tags, and title.
- **Dashboard**: steer bar while a turn runs (unavailable backends queue the
  text as the next prompt, per the SteerResult contract); search hits
  deep-link to the exact message (paged walk, compaction-aware); session
  list pages 50-at-a-time with Load more instead of a hardcoded 500.
- **Rust client + CLI parity**: `DamonClient::turn_steer/set_model/set_mode`
  and `damon steer|model|mode` subcommands.
- **Python client relay transport**: the npm client's relay link (X25519 +
  AES-256-GCM, stretched-proof `kdf:"s256"` negotiation) is ported to
  stdlib-only Python, pinned by cross-implementation vectors against the npm
  reference and relay.rs goldens.
- **gemini backend**: `gemini` CLI via headless `--output-format stream-json`
  (init/message/tool_use/tool_result/error/result frames grounded in the
  upstream formatter sources; UNVERIFIED dialect until run against a real
  install — same convention as cursor/amp/kimi/qwen).
- **Claude subagent events**: Task tool_use/results now raise omp-shaped
  `Subagent` stream events (capability flipped true), so consumers render
  one consistent shape across backends.
- **Codex**: `turn/completed` token usage is mapped (totalTokenUsage /
  lastTokenUsage fallback) instead of dropped; Question approvals can carry
  the user's free-text answer (`PermissionResponse::Allow.answer`, optional
  and backward-compatible).
- **cursor delta streaming**: `--stream-partial-output` enabled — only the
  delta kind (`timestamp_ms` set, `model_call_id` absent) is emitted per the
  documented three-kind rule; every consumer already coalesces consecutive
  assistant messages, so transcripts don't duplicate.
- **Shared Claude-frame parser**: amp/kimi/qwen's copy-pasted frame
  translation collapsed into one `streamjson::ClaudeFrameParser` with
  per-dialect quirks (tool-detail mappers, OpenAI tool_calls, usage shape,
  interrupt detection) — one place to fix dialect bugs now.

## 0.4.0 — 2026-09-26

### Removed — dead-code sweep (breaking)

- **Rust client:** `DamonClient::{notify, dropped_events, backend_list,
  turn_steer, set_model, set_mode, catalog_models}` deleted — no in-repo
  caller, and the wire methods stay available via `request()` / the npm
  and python clients.
- **Store:** `session_row`/`SessionRow`, `search`, `messages`,
  `messages_full`, `list_sessions`, `session_exists` deleted — the RPC
  surface uses `search_filtered`/`messages_paged`/`list_sessions_paged`.
- **Backend traits/types:** `AgentSession::{pending_permissions, history}`
  (implemented but never called), `ResumePurpose` (all resume paths were
  interactive), `PermissionResult` (callers discarded it),
  `SessionConfig.{system_prompt, env}` (never populated),
  `TimelineItem::Error`, `StreamEventKind::UsageUpdated`,
  `AttentionReason::Error`, `ToolCallStatus::Canceled`,
  `PermissionKind::{plan, mode, other}` (no producer — the UI branches
  and docs describing them are gone too), `NdjsonTransport::{pending,
  exited, pid, uptime, stderr_tail}` plus the unread stderr ring.
- **Config:** the `[mcp_servers.*]` section is no longer parsed — it was
  deserialized but never forwarded (only `session.create`'s
  `mcpServers` reaches an agent). Existing config files carrying the
  section now fail with an unknown-field error instead of silently
  ignoring it.
- **HTTP:** `GET /v1/events` (SSE) removed — nothing ever produced a
  daemon event, so the stream only sent keepalives. `GET /metrics` now
  emits `damon_requests_total` and `damon_live_sessions` only; the other
  counters were always 0.
- **npm:** `__test.detectX25519` export removed (test hook never used by
  the tests).
- **Dependencies:** `tokio-stream` (prod) and `sysinfo`, `tempfile`,
  `http-body-util`, `rcgen` (dev) had no usage and are dropped.

### Fixed — cursor permission escalation

- **`cursor` no longer maps `acceptEdits` to `--force`.** `--force`
  auto-approves every command not explicitly denied — far beyond the
  edit-only auto-approval `acceptEdits` promises. Only
  `bypassPermissions` maps to `--force` now, and the mode catalog
  advertises `default`/`plan`/`bypassPermissions` instead of the
  non-existent cursor `acceptEdits`.

### Added — omp permission modes

- **`omp` honors `session.create {mode}`** — `bypassPermissions` →
  `--approval-mode yolo`, `acceptEdits` → `--approval-mode write`
  (omp 18.2.6's native flag). omp's RPC protocol has no runtime
  approval-mode command, so the mode is fixed at spawn
  (`dynamic_modes` stays false) and unknown modes defer to omp's own
  `tools.approvalMode` setting.

### Added — chat surface parity

- **Subagent events render everywhere** — `subagent` stream events
  (OMP today) were silently dropped by every chat surface. The web UI
  shows a collapsible 🤖 card per subagent (name/status plus the raw
  frame), chat channels post `🤖 name status`, and the CLI prints
  `[subagent name status]`.
- **Model/mode pickers in the web UI** — the composer gains model and
  mode selects fed by `catalog.models`; a change applies to the live
  session via `session.set_model`/`session.set_mode`, or rides along on
  the next `session.create`.
- **Native session import** — `session.resume` now accepts
  `{handle:{provider,native_handle}, cwd?, title?}`: the daemon mints a
  session row bound to the handle (deduped — re-importing the same
  native session returns the same session) and resumes it. The web UI
  sidebar has an Import button listing `session.import` results, the
  CLI has `damon import <backend> [--attach N]`, and the Rust/Node/
  Python clients expose `resume_by_handle`/`resumeByHandle`.
- **Cancel from every surface** — chat channels gain `!cancel`, and
  the CLI REPL accepts `/cancel` (or `cancel`/`/stop`) mid-turn. Other
  input typed mid-turn is carried over as the next prompt instead of
  being swallowed.

### Fixed — interrupt classification

- **Claude cancels reported as failures** — an interrupted turn's
  result frame arrives `is_error:true` with subtype
  `error_during_execution`, so `turn.cancel` surfaced as
  `[turn error] unknown error`. The dialect now maps
  `terminal_reason:"aborted_streaming"` (and `subtype:"interrupted"`)
  to `TurnCanceled`.
- **`mode_changed` fell through to `model_changed`** in the web UI
  event switch, printing a bogus `model: undefined` line on every mode
  change.

## 0.3.0 — 2026-09-24

### Changed — native-CLI backend architecture (breaking)

- **ACP dropped; backends speak their native CLI protocols.** The agent
  registry and ACP host layer are replaced by a `backend` module:
  `claude` drives `claude -p --output-format stream-json`, `codex`
  drives `codex app-server`, `omp` drives `omp --mode rpc`. Each backend
  owns its process, protocol translation, and resume token — Damon's
  normalized `StreamEvent`/`TimelineItem`/`PermissionRequest` model is
  the single contract every surface consumes.
- **Wire protocol v2.** `initialize`/`session/new`/`session/prompt`/
  `session/update` are replaced by `hello`, `session.create`,
  `turn.start`, and `session.event` pushes. One connection multiplexes
  every session; requests dispatch concurrently so a long turn never
  serializes the socket. `turn.start` resolves at turn end with
  `{turnId, stopReason, usage}`; events stream as
  `{event:"session.event", sessionId, data}`.
- **Config renames.** `[agents.X]` → `[backends.X]`,
  `default_agent` → `default_backend`. Old keys are rejected
  (`deny_unknown_fields`) — rename on upgrade.
- **Permission flow.** `session/request_permission` is now a
  `permission_requested` event answered by `permission.respond
  {sessionId, requestId, response:{behavior:"allow"|"deny",…}}`.
- **`damon-acp-mock` removed** — tests use an in-process mock backend.

### Added — wider zero-config agent catalog

- Eight more CLIs self-register from PATH, each speaking ACP natively
  (no Node needed): `gemini` (`gemini --acp`), `copilot`
  (`copilot --acp`), `cursor` (`cursor-agent acp`), `qwen` (`qwen --acp`),
  `kimi` (`kimi acp`), `grok` (`grok agent stdio`), `droid`
  (`droid exec --output-format acp-daemon`), and `auggie` (`auggie --acp`).
  Droid and Auggie launch with self-update disabled — Damon supervises
  the process, so the binary must not replace itself mid-run.

- Eight more CLIs self-register from PATH, all native ACP: `goose`
  (`goose acp`), `vibe` (`vibe-acp`), `cline` (`cline --acp`), `kilo`
  (`kilo acp`), `kiro` (`kiro-cli acp`), `openhands` (`openhands acp`),
  `qoder` (`qoder --acp`), and `glm` (`glm-acp-agent`, Z.AI Coding Plan).

- Catalog entries can now carry default env for the launch line
  (`[agents.X].env` still wins per key).

### Added — agent supervision

- **Crash backoff & give-up state** — a crash-looping agent process no
  longer respawns on every request: each discovered death or failed
  spawn doubles the retry window (1→2→4→…s, capped 60s) and five
  consecutive failures park the agent for ten minutes.
  `agents/list` entries gain `status` (`"ok"`/`"cooling"`/`"crashed"`),
  `crashes`, and `lastError` fields (additive; older clients ignore
  them).
- **`agent/status {id}` RPC** — per-agent observability: supervision
  state plus the live process's `pid`, `uptimeSecs`, and a bounded
  `stderrTail` (newest 256 lines; stderr is now piped instead of
  discarded, drained by a dedicated task so chatty adapters can never
  stall agent I/O). Unknown agent ids return `-32601`.
- **Idle subprocess shutdown** — new `agent_idle_secs` config (default
  1800, `0` disables): agent processes unused for that long are killed
  by a periodic sweep (agents with a live prompt are skipped) and the
  next prompt respawns them cleanly via the resume chain — no crash is
  recorded.
- **Registry hot reload** — config edits now rebuild the resolved
  agent set on the fly: new `[agents.X]` blocks appear in
  `agents/list` without a restart, changed launch lines respawn on next
  use, and vanished agents' processes are shut down.
- **`damond service start|stop|restart`** — controls the registered
  OS service (launchd `kickstart -k`/`bootout`, `systemctl --user`,
  `schtasks /Run`/`/End`) and prints the resulting status line;
  best-effort, matching `uninstall`.
- **`damon-acp-mock` knobs** — `MOCK_DIE=1` (exit right after
  initialize) and `MOCK_STDERR_MSG=<text>` (one stderr line at
  startup) for supervisor and stderr-ring testing.

### Added — session export, backups, richer search

- **`session/export {sessionId, format}` RPC + `damon export <id> [--md]`** —
  the full session as a Markdown transcript (`# title`, `**role**` blocks;
  text-less tool payloads render as fenced JSON) or a pretty JSON
  `{session, messages}` object. Oversized exports fail loudly with
  `-32602` like other frame-capped responses.
- **`damon backup [--out <path>]`** — snapshots the store with SQLite
  `VACUUM INTO`: consistent while `damond` is running (WAL), refuses to
  overwrite an existing file, and defaults to
  `<data_dir>/damon-backup-YYYYMMDD-HHMMSS.db`.
- **`session/search` filters** — `sessionId`, `before`, `after`
  (inclusive ISO-8601 bounds on the session's creation) narrow results;
  no filters behaves exactly as before.
- **Tool-text indexing** — tool-call names/inputs and tool-result text
  are now full-text searchable, as are text parts of array-form
  content. Applies to messages written from this version on; existing
  rows keep their original index entries.
- **Rust client connection state** — `ConnState` and
  `DamonClient::conn_state()` expose the reconnect supervisor's
  liveness watch, and `ClientEvent::Connected`/`Disconnected` mirror
  link drops/redials on the event stream (best-effort; the watch is
  authoritative).

### Added — session fork, SSE events, richer metrics

- **`session/fork {sessionId, uptoMessageId?}` RPC + `damon fork <id> [--upto <msgId>]`** —
  copies the session row and its messages into a new session, optionally
  only up to and including `uptoMessageId`. The agent's own session id is
  NOT copied — the fork attaches a fresh agent session on first prompt
  (`fresh: true`). Web UI gains a ⑂ fork button on session rows; chat
  bridges gain `!fork`.
- **`GET /v1/events` SSE** — Server-Sent Events fan-out of daemon lifecycle
  events: `session.started`, `session.deleted`, `session.forked`,
  `turn.started`, `turn.finished`, `agent.status`. Token-gated with the
  rest of `/v1`; a lagging subscriber sees a `lagged` comment frame.
- **`GET /metrics` expansion** — new counters `damon_live_prompts`,
  `damon_permission_waits_total`, `damon_permission_wait_ms_total`, plus
  per-agent `damon_turn_duration_ms_sum`/`_count`/`damon_turn_errors_total`.
- **`#[tracing::instrument]`** on `handle_socket`, `session_new`,
  `session_resume`, `run_turn` — structured spans for RPC dispatch and
  turn lifecycle.

### Added — chat channel UX

- **Thread-scoped sessions** — Slack `thread_ts` and Telegram
  `message_thread_id` now scope a conversation to its own session lane:
  each thread gets its own damon session, turn slot, and permission
  lane. Discord threads are channels, so they already scoped correctly.
- **Typing indicators** — Telegram (`sendChatAction`) and Discord
  (`/channels/{id}/typing`) show a working indicator while a turn runs;
  Slack bots have no typing API and skip it.
- **Non-image attachments** — text-ish payloads (`text/*`,
  `application/json`) go inline as ACP `resource` blocks; binary
  payloads go as `resource` blobs. Images keep the `image` block.
- **`always` permission reply** — when the agent offers an
  `allow-always` option, replying `always` selects it (falls back to
  `allow-once` when not offered).
- **`!delete` command** — removes the chat's session and its history
  from the daemon.

### Added — CLI polish

- **`damon --json`** — machine-readable JSON output for `sessions`,
  `usage`, `search`, `rename`, `delete`, `fork`, and `doctor`.
- **`damon doctor`** — connectivity + auth check: reports daemon
  version, agent count, and RPC method count.
- **`damon completions <shell>`** — generates shell completions
  (bash/zsh/fish/powershell/elvish) via `clap_complete`.
- **`damond --print-rpc-schema`** — prints the JSON-RPC method schema
  (same list `initialize` returns) for client codegen and docs.

### Fixed — usage accounting

- **Orphaned usage rows** — `session/delete` and the retention sweep
  now remove a session's usage rows; deleted sessions no longer bleed
  phantom costs into `session/usage` rollups.
- **Cumulative-cost over-counting** — ACP `usage_update` reports a
  CUMULATIVE per-session cost, but each turn's row stored it raw, so
  `SUM(cost_usd)` counted every intermediate value (a 0.50 + 0.80
  session reported 1.30). Rows now store per-turn deltas (raw
  cumulative kept in a new `cumulative_cost` baseline column; a
  counter reset clamps to the reported value instead of going
  negative), and pre-existing rows are migrated once on daemon start.

### Fixed — web UI + permission relay

- **Connection indicator never went green** — `setConn("on", …)` was
  never called, so the status dot stayed "connecting" forever and the
  settings drawer reported "connecting…" on a healthy link. The dot now
  flips on a successful `initialize` handshake and shows
  "handshake failed" when it doesn't.
- **Permission asks ignored `permission_timeout_secs`** — an unanswered
  card was denied only after the configured budget PLUS a hardcoded 30s
  transport slack (a 15s config denied at 45s). `run_turn` now races the
  client answer against the configured timeout and turn cancellation,
  so a cancel also interrupts a pending ask instead of waiting it out.
- **Permission card outlived its ask** — a card stayed visible after
  the ask timed out, the turn ended, the session was deleted, or the
  connection dropped. The card is now tracked per session: hidden when
  its turn ends or its session is left, and re-shown when the session
  is re-selected while the ask is still live.
- **Mid-turn session switch lost the busy state** — switching away and
  back during a live turn showed the session idle; a sent message then
  rendered its bubble and failed with "session already has a prompt in
  progress". Turns are now tracked per session (`liveTurns`), the busy
  state is restored on return, mid-turn input queues as designed, and
  chunks dropped while viewing another session are re-rendered from the
  store when the turn completes.
- **"0 turns" after a real turn** — `session/usage` counted usage rows,
  so agents that never emit `usage_update` reported 0 turns. Turns now
  count persisted prompt messages (MAX of prompts vs usage rows).
- **Sessions started with an attachment got no title** — the
  first-prompt title was only read from plain-string content; a
  text+image prompt (parts array) left the session named by its id.
  Text parts now contribute the title.
- **Search snippets false-highlighted literal brackets** — FTS5's `[`/`]`
  match markers collided with real `[`/`]` in message text. Markers are
  now control characters (U+0001/U+0002) mapped to `<mark>` in the UI.

### Changed — usage schema cleanup

- The `input_tokens`/`output_tokens` columns are dropped from the
  usage table: agents never sent token counts, so both were always 0.
  The migration is automatic on the next `damond` start (bundled
  SQLite supports `DROP COLUMN`).

### Changed — Damon is now an ACP host

Damon no longer runs its own agent runtime. It drives coding agents as
ACP (Agent Client Protocol) subprocesses and owns sessions, permissions,
history, channels, and remote access instead:

- **Zero-config agents** — `claude`, `codex`, and `opencode` binaries on
  PATH register themselves. Claude Code runs through
  `@agentclientprotocol/claude-agent-acp`, Codex through
  `@agentclientprotocol/codex-acp`, OpenCode natively (`opencode acp`).
  Any other ACP agent plugs in via `[agents.X]`. Models, tools,
  subscription auth, and context management belong to the agents.
- **`session/new` takes `agent`** — per-session agent selection; the
  legacy `model` field is interpreted as an agent id for compatibility.
  `session/resume` reattaches agent sessions across daemon restarts via
  ACP `session/resume`.
- **Permission relay** — the agent's `session/request_permission` flows
  to the web UI / CLI / chat channels (`allow`/`deny` replies) unchanged.
- **`[mcp_servers]` is forwarded to agents** at session setup; Damon no
  longer spawns MCP servers itself.
- **Web UI agent control** — the composer's free-text model box is now an
  agent picker (available agents selectable, not-installed ones shown with
  install hints), the sidebar gains an agents status panel (live dots), and
  session rows show their backing agent. Backed by a new `agents/list` RPC.
- **`damon-acp-mock`** ships as a minimal ACP agent for tests and
  protocol debugging (echo, permission ask, hang modes).
- Sessions persist their backing agent (`sessions.agent` /
  `agent_session` columns, auto-migrated); ACP `usage_update` telemetry
  feeds `session/usage`.

### Fixed — Web UI and daemon correctness

- **Assistant replies lost their last block** — the markdown renderer
  never flushed the trailing paragraph/list, so single-paragraph replies
  rendered as empty bubbles. Streaming re-renders also wiped the copy
  button and timestamp; both fixed.
- **Send button sent "[object PointerEvent]"** — the click handler passed
  the event through as the message text.
- **Image attachments never reached the agent** — the daemon flattened
  prompt blocks to their text, silently dropping `image` parts; the raw
  ACP blocks are now forwarded verbatim.
- **Sessions died after a daemon restart** — `session/resume` now falls
  back `session/resume` → `session/load` → a fresh `session/new`, and
  `session/prompt` auto-reattaches a detached session instead of failing
  with "no agent backend". The response gains a `fresh` flag so clients
  can note the context reset.
- **Permission prompts showed "Allow ?"** — the relay dropped the
  agent's `toolCall` object; it is forwarded now, so the card shows the
  tool title, kind, and input.
- **`session/usage` reported context occupancy as input tokens** — ACP
  `usage_update` (`used`/`size`/`cost`) is recorded once per turn into
  new `context_used`/`context_size`/`cost_usd` columns (auto-migrated);
  responses now return `contextUsed`, `contextSize`, `costUsd`, `turns`,
  and the UI/CLI/channels show "used/size ctx · $cost · turns".

### Changed — Web UI rework

- **Markdown-lite for agent replies** — headings, lists, task lists,
  blockquotes, links (auto-linked bare URLs too), emphasis, strikethrough,
  and inline code, all escape-first; fenced code blocks gain copy buttons.
- **Session chrome** — a header bar with the active agent badge, session
  title, and a live connection dot; a typing indicator with elapsed time
  while a turn runs; a jump-to-latest button that appears only when you
  have scrolled up (autoscroll no longer fights reading position).
- **Responsive** — under 760px the sidebar becomes an off-canvas drawer
  with a scrim; a light theme follows `prefers-color-scheme`; composer
  respects iOS safe-area insets.
- **Sidebar sessions** — rows show title, backing agent, and relative
  age, sorted newest-first; sessions are renameable (✎ action, backed by
  the existing `session/rename` RPC) with inline delete/rename buttons
  always visible on touch devices.
- **Composer** — Enter no longer fires mid-IME-composition (Korean/
  Japanese/Chinese input commits the candidate instead of sending);
  typing stays enabled while a turn runs so the next message can be
  drafted; the streaming bubble shows a blinking caret.
- **Honest states** — empty log gets a "start a session" call to action,
  empty search says so inline, `Ctrl/Cmd+K` focuses search, and the auth
  card only appears when the daemon actually rejects an unauthenticated
  ticket request (it used to pop for any unreachable daemon). Closing the
  tab mid-turn warns before unloading.

### Fixed

- `session/new` with an empty or relative `cwd` — the web UI's case — was
  rejected by ACP agents ("must be an absolute path"), making session
  creation from the browser impossible; the daemon now falls back to its
  own working directory, and `session/resume` sends the session's stored
  cwd instead of an empty one, fixing reattach after a daemon restart.
- The web UI's message log and session list could never scroll (flex
  items default to `min-height: auto`): long conversations silently
  pushed the composer below the viewport. Both now scroll in place.
- The Stop button never appeared while a turn ran: `setBusy` reset the
  inline `display` while the stylesheet kept `#cancelBtn { display: none }`.
- A missing `}` in the sidebar CSS swallowed the agents-panel block and
  the `#sidebar h1` bottom border.

### Removed

- The built-in agent runtime and provider layer: `runtime.rs` (tool loop,
  compaction), `provider/*` (OpenAI/Anthropic/Gemini transports), OAuth
  login/refresh, credential harvest, builtin fs/shell tools, and the
  `/v1` OpenAI-compatible endpoints (`/v1/chat/completions`, `/v1/models`,
  `/v1/responses`). `POST /v1/ws_ticket` remains for browser auth.
- `damond login` / `damond logout` (agents own their auth), the
  `session/compact` / `session/set_model` RPCs (agents compact and select
  models themselves), and the `[providers]` / `[models]` /
  `[builtin_tools]` config tables.

### Added

- **Token usage accounting** — `session/usage` RPC, `damon usage
  [--session ID]`, and `!usage` in chat channels report per-model
  input/output token totals and turn counts, persisted in a new `usage`
  table. Usage is recorded on every turn exit path — including errors
  and cancellations, which still cost money.
- **Session titles + rename** — `session/rename` RPC, `damon rename`,
  and auto-derived titles from the first user message; `session/list`
  and the web UI sidebar show titles instead of bare ids.
- **`/v1/responses` endpoint** — OpenAI Responses API passthrough:
  requests translate to chat-completions internally and the response
  (JSON or SSE) is re-shaped to Responses format, so Responses-only
  clients work against any configured provider.
- **Image prompts** — `session/prompt` accepts `image` content blocks;
  the web UI has an attach button with thumbnails, and Telegram photos
  are fetched via getFile and sent as image blocks.
- **Channel `!` commands** — `!new`, `!model`, `!compact`, `!usage`,
  `!help` in Telegram/Slack/Discord chats; unknown `!` commands get a
  hint instead of silently reaching the model.
- **Web UI search** — sidebar search box runs `session/search` (FTS5)
  and jumps to the matching session.

- **omp-parity provider presets** — `damond presets` lists ~26 hosted and
  local providers (Groq, OpenRouter, Mistral, xAI, DeepSeek, Fireworks,
  Together, Cerebras, NVIDIA, Moonshot/Kimi, Z.AI, BigModel, MiniMax,
  SiliconFlow, Venice, Hugging Face, Vercel AI Gateway, LiteLLM, Azure
  OpenAI, Vertex AI, Bedrock-mantle, LM Studio, llama.cpp) that
  auto-register when their key environment variable is set — env-only,
  zero Damon config; an explicit provider block of the same id wins. New
  compat wire shapes: `azure_deployment_urls` (deployment-in-path +
  `api-version` + `api-key` header), `vertex` (Vertex AI paths),
  `bearer_auth` (Anthropic-compatible Bearer). Local engines
  `lm-studio`/`llama.cpp` discover keylessly out of the box.
- **Subscription OAuth flavors: kimi-code, github-copilot, xai-oauth** —
  RFC 8628 device flows via `damond login` (`kimi-code`/`github-copilot`
  pair with `openai-completions`, `xai-oauth` with `openai-responses`);
  tokens live in the OS keychain and auto-refresh (Copilot's long-lived
  GitHub token needs no rotation). Presets register each provider as soon
  as its login exists, and `qwen-portal` joins as an env-key preset
  (`QWEN_OAUTH_TOKEN` / `QWEN_PORTAL_API_KEY`). The oauth sentinel now
  also names the flavor explicitly: `api_key = "oauth:kimi-code"` —
  required where one api kind carries several flavors, with api-kind
  validation in `Provider::new` and `damond doctor`.
- **ChatGPT 구독제 OAuth (`damond login openai`)** — Codex PKCE 플로우로
  ChatGPT Plus/Pro 구독을 그대로 사용한다. 토큰 + `chatgpt-account-id`는 OS
  키체인에 저장되고 자동 갱신되며, `api = "openai-responses"` +
  `api_key = "oauth"` 프로바이더는 ChatGPT 백엔드
  (`chatgpt.com/backend-api/codex`)로 요청을 번역해 보낸다(SSE 전용이므로
  비스트리밍 요청은 내부에서 SSE로 스트리밍 후 JSON으로 접어 돌려준다).
  401 재시도, `store:false` 강제, `chatgpt-account-id` 헤더가 포함된다.
  `damond doctor`도 OAuth 프로바이더를 올바르게 검증한다(기존에는
  `api_key = "oauth"`를 시크릿 참조로 파싱해 실패로 보고했다).
- **`~/.damon/daemon.json` discovery file** — the daemon writes
  `{port, pid, version, tls, configPath}` (0700/0600) at boot and removes
  it on shutdown, deleting only while the file still names its own pid so
  a successor daemon's file is never clobbered. Deliberately contains no
  token or secret — local clients find the port; the token still comes
  from the user or config. A stale file after SIGKILL is overwritten by
  the next boot.
- **`session/prompt` result gains `model`** — the upstream model string
  actually sent to the provider for the turn. With default-provider
  fallback the requested name passes through; with `provider/model` or
  glob routing it is the remapped upstream id, so clients can badge the
  real route taken. Absent only when the turn was cancelled before the
  first model resolution.
- **`session/compact` RPC + `damon compact <id>`** — force a context
  compaction on a session regardless of the 85% estimate threshold: the
  escape hatch for a session wedged against the real context window while
  the estimate still reads under it. Takes the session's live-prompt slot
  (rejects while a turn runs, cancellable via session/cancel or
  session/delete) and returns `{compacted, compactedThrough, reason?}`.
- **Per-session MCP servers (ACP `mcpServers`)** — `session/new` now
  accepts `{name, command, args?, env?, auto_approve?}` entries instead
  of rejecting non-empty lists. Servers spawn as a session overlay:
  their tools merge into the turn's tool list (session names shadow
  globals), permission grants stay scoped to the owning registry, and
  the overlay's stdio children are torn down on session/delete, the
  retention sweep, and daemon shutdown. Caps: 8 servers per session,
  64 live overlays. Names colliding with a configured `[mcp_servers]`
  entry are rejected rather than shadowing it.
- **Embedded web UI at `/ui`** — a zero-dependency single-file chat
  client served by the daemon: session sidebar, streaming replies,
  tool-call status, permission prompts (allow/deny), cancel, reconnect
  with backoff, and the ws_ticket auth flow when `auth_token` is set.
- **Deeper `/metrics`** — `damon_mcp_tool_calls_total`,
  `damon_mcp_tool_errors_total`, and per-provider
  `damon_provider_{requests,errors}_total` +
  `damon_provider_latency_ms_sum` (TTFB) labeled by provider name.
- **`ConnectOptions::event_capacity` + `dropped_events()`** — the Rust
  client's event channel is still bounded and lossy for Update
  notifications (a slow consumer must never stall RPC responses), but
  capacity is now configurable and every drop is counted and logged
  (once per power of two) instead of vanishing silently.
- **`damon-relay --help`/`--version`** — the relay used to ignore argv
  entirely and start the server on `--help`; unknown args now exit 2.

## 0.2.0 — 2026-09-19

### Breaking

- **Relay wire protocol**: the E2E handshake now authenticates the
  CLIENT FIRST — the daemon answers its `sha256(token || daemon_pub ||
  client_pub)` proof only after verifying the client's, so an
  unauthenticated peer can no longer harvest proof samples to brute the
  auth_token offline. The registration secret moves from the `?secret=`
  query into the first post-upgrade frame (`{"auth": secret}`) — queries
  leak into access logs — and a duplicate registration is refused with
  an explicit `name_taken` error instead of a silent close. Pre-0.2.0
  clients cannot connect to a 0.2.0 daemon over a relay — upgrade both.
- **`?token=` WS auth removed**: query-string tokens leak into logs and
  browser history. Use the `Authorization: Bearer` header or a single-use
  `?ticket=` from `POST /v1/ws_ticket` (60s TTL). `DamonClient::connect`
  and the npm `DamonClient` do the ticket exchange automatically.

### Added

- `POST /v1/ws_ticket` — one-shot WS auth tickets.
- `GET /metrics` — Prometheus counters (requests, prompts, tokens,
  active sessions).
- `session/messages {sessionId, limit?, offset?}` — paged history.
- `session/list {limit?, offset?}` — paged session list.
- `session/request_permission` gains an `allow-always` option — approves
  the tool for the rest of the session (in-memory only).
- `stopReason: max_turn_requests` when the tool-loop iteration cap hits.
- Config: `permission_timeout_secs` (default 300), `max_tool_output`,
  `summary_model`, `session_retention_days`.
- `DamonClient` (Rust + npm) auto-reconnects with exponential backoff;
  `request()` waits up to 10s for the link. Relay connections included.
- `/v1` rate limiting on non-loopback binds (60 req/min, burst 20, per IP).
- Graceful shutdown: SIGTERM cancels live turns and drains connections
  (both plain and TLS listeners).
- CI: `cargo fmt --check`, `clippy -D warnings`, `cargo audit`.

### Fixed

- Sparse tool-call indices (Anthropic text-before-tool_use, Responses
  reasoning-before-function_call) no longer persist phantom empty calls.
- Mid-stream provider errors (Anthropic `error` events, Responses
  `failed`/`incomplete`, Gemini error payloads) now surface as errors
  instead of silently ending the turn.
- Non-streaming `finish_reason` reflects the real stop reason
  (`tool_calls`, `length`) instead of a hardcoded `"stop"`.
- Compaction failure no longer records a placeholder that permanently
  dropped half the session's context.
- `session/delete` cancels a live turn first and waits for it to wind
  down before deleting (refusing with `session busy` only if the turn
  is still wedged after 10s) instead of orphaning rows.
- MCP tool calls no longer hold the connection lock across the 300s
  timeout; a crashed server backs off exponentially instead of
  respawning on every call.
- `!cmd`/`keychain` secrets re-resolve after a 60s cache TTL instead of
  going stale until the next config reload.
- Cyclic `context_promotion_target` configs can no longer recurse
  forever — promotion retries are depth-capped.
- Client requests pending on a dead connection now fail fast instead of
  hanging.
- `set-version.sh` works on BSD/macOS sed.
- Full-audit remediation (2026-09-19, 67 defects fixed):
  - Channels: slow platform sends no longer silently drop streamed reply
    chunks (per-chat event queues are unbounded now); permission prompt
    timeout follows the configured `permission_timeout_secs` instead of a
    hardcoded 300s; chat→session mappings evict after 24h idle; the bridge
    loop backs off when an adapter returns no events.
  - Providers: tool-name mangling is collision-safe — `a.b` and a literal
    `a__b` can coexist and each call restores to the right tool (OpenAI,
    Anthropic, Gemini); unknown tool names are no longer guessed back
    (visible error instead of silent wrong-tool execution); string `stop`
    wraps to `stop_sequences`; mid-stream Anthropic `overloaded_error`
    maps to `RateLimited` backoff; negative/NaN `Retry-After` no longer
    panics; 429 backoff honors the upstream `Retry-After` on the OpenAI
    path; Gemini safety blocks report `content_filter`/the block reason
    instead of an empty reply; multimodal (image) parts translate to the
    Responses API instead of vanishing; array-form system messages survive
    in-band tool rendering and compat coalescing; streamed text keeps its
    original ordering relative to thinking events.
  - API: context-overflow promotion no longer triggers on generic
    "request too large"/"too many tokens" bodies; oversized or unreadable
    upstream error bodies surface a real message instead of an empty one;
    upstream error details (including internal URLs) are logged, not
    echoed to clients.
  - RPC: `live_prompts` bookkeeping no longer holds the session map
    across store awaits (a slow SQLite delete stalled every client);
    a single send-timeout no longer permanently disables notifications
    for a connection; non-canonical numeric JSON-RPC ids resolve.
  - Runtime: CJK-heavy sessions no longer compact ~2x too early
    (non-ASCII token estimate corrected); cancelled tool calls report
    `status: cancelled` instead of `failed`.
  - Store: search rejects leading `NOT` and handles `x AND NOT y`
    without FTS5 syntax errors or silently dropped exclusions; the data
    directory and database are created 0700/0600.
  - Relay: replacing a daemon no longer strands attached clients on a
    dead tunnel (sessions close immediately; the new generation is
    immune); over-capacity connects get an explicit `over_capacity`
    error frame; duplicate client ids can no longer corrupt slot
    bookkeeping.
  - MCP: a config reload can no longer resurrect a removed server's
    tools; transport retries are limited to send failures (side-effectful
    tools can't double-execute); concurrent reconnects spawn one child,
    not N; children are closed explicitly at daemon shutdown.
  - Client (Rust): a stalled event consumer can no longer deadlock
    `prompt()` via the pending map; the ws_ticket exchange has a
    timeout; local WS connections cap frame size like the relay path.
  - CLI/bins: `damon` exits 141 quietly on a closed pipe instead of
    panicking; `RUST_LOG` in the config-dir `.env` works; platform
    binaries warn when `--token` (visible in process lists) is used.
  - npm: reconnect dials time out (black-hole hosts no longer wedge the
    client); ticket URLs handle query strings; downloads have timeouts
    and clean up partial tarballs; Windows gets `.cmd` launchers.
  - Config/OAuth: config-file `models` globs treat `?` as one character
    (not one byte); token comparison is length-leak-free; unknown keys
    under `[models.*]` are rejected like every other section; the starter
    config is created 0600 atomically; OAuth errors keep the HTTP status
    when the error body isn't JSON.
  - CI: workflow-level `permissions: contents: read`; actions pinned to
    commit SHAs; toolchain pinned to 1.95.0; Homebrew formula sha256s
    update automatically on release.
- Re-audit remediation (2026-09-19, 12 defects fixed):
  - Runtime: the CJK token estimate is weighted to ~1 token/char —
    Korean-heavy sessions compact at the 85% threshold instead of
    wedging with context-length 400s past the window.
  - Providers: a string `reasoning` paired with a `:low|:medium|:high`
    model suffix no longer panics the Responses translator; array-form
    system messages coalesce again for single-system endpoints
    (multimodal parts preserved losslessly).
  - RPC: oversized `session/messages` / `session/list` responses fail
    loud with a paging hint instead of sending a frame the client's
    4 MiB receive cap drops (which killed the link and left the session
    permanently unreadable).
  - Relay: a saturated daemon tunnel no longer pins client-session
    slots — pump sends are bounded and attach/disconnect notices are
    best-effort, so cleanup can never wait on the tunnel draining.
  - MCP: daemon shutdown bounds the per-slot lock wait — a reload that
    is dialing a server can no longer stall exit past the 5s budget and
    force SIGKILL (which orphaned the children the hook exists to reap).
  - npm: ticket URLs preserve the path prefix before `/ws` (prefixed
    proxy deployments work again, matching the Rust client);
    handshake-timeout sockets are closed instead of abandoned; calls
    after `close()` fail fast instead of hanging 10s; the reconnect
    wait and backoff timers no longer keep the process alive.
  - CI: Windows release tarballs exclude `.pdb` debug symbols (~35% of
    the payload).
- **Relay hardening**: per-IP connection cap on unauthenticated
  `/connect` (8), per-tunnel session cap on the daemon (32), a 10s
  registration-auth deadline on the relay, and `session/delete`-style
  loud logging when a name is held by another tunnel.
- **Provider HTTP bounds**: all provider clients now carry a 15s connect
  timeout and a 120s read-idle timeout, and the initial `chat_stream`
  await participates in cancellation with a 120s TTFB deadline — a
  wedged upstream can no longer park a turn forever and permanently
  brick the session ("busy" until restart).
- **OAuth test hooks compiled out of release builds**: `DAMON_TEST_TOKEN_URL`
  /`DIR` no longer redirect token exchange/storage in release binaries,
  and the cwd `.env` auto-load is debug-only (config-dir `.env` always
  loads). Test token files are written 0600. A hostile `.env` in a
  cloned repo can no longer exfiltrate OAuth refresh tokens.
- `/v1` passthrough forwards the RESOLVED upstream model — prefix
  routing (`provider/model`) and thinking-suffix selection (`:high`)
  previously reached openai-completions upstreams verbatim and were
  rejected as unknown models.
- Translated `/v1` SSE now emits a `finish_reason` chunk before
  `[DONE]` — OpenAI SDK tool loops key on `finish_reason == "tool_calls"`
  and previously saw only null.
- Anthropic thinking blocks that cannot be replayed (OpenAI-wire tool
  history without thinking) now disable thinking for that request
  instead of hard-400ing every follow-up turn of the tool loop.
- Truncated tool-call argument streams salvage complete key/value pairs
  instead of executing the tool with empty arguments.
- WS client read pump skips Ping/Pong/Binary frames instead of tearing
  down the connection — keepalive intermediaries no longer cause
  permanent redial churn.
- Relay registration secret re-resolves per reconnect attempt; an
  unresolvable secret is logged loudly and skips the attempt instead of
  silently registering without it.
- Compaction summarizer calls are bounded by a 120s timeout (best-effort
  failure keeps full history).
- Channel bridges (telegram/slack/discord) now require `--allow` /
  `DAMON_ALLOW` — a public bot without an allowlist was unauthenticated
  agent access. Unlisted senders are dropped before any session work.
- FTS search escapes user input — queries like `c++` or `"` no longer 500.
- Queued permission prompts now respect cancellation instead of waiting
  out the current prompt's remaining timeout.
- **Review hardening pass** (multi-reviewer audit):
  - `permission_timeout_secs` actually takes effect — the WS request
    round-trip no longer hard-caps at 120s (the configured budget + slack
    is the bound now).
  - A panic inside a prompt turn can no longer brick the session —
    `live_prompts` is released via catch_unwind.
  - `session/prompt` + `session/delete` TOCTOU closed: the exists-check
    and the live-prompt registration run under one lock, and the
    retention sweep skips sessions with a live turn (and clears their
    MCP approvals). `PRAGMA foreign_keys` is on.
  - `model:low|:medium|:high` on a default-provider fallthrough no
    longer reaches the upstream verbatim (`gpt-4o:high` → 400).
  - `summary_model` routes through provider resolution — a
    `provider/model` value no longer hits the turn's provider verbatim.
  - MCP: a backoff-window refusal no longer permanently strips the
    server's tools; "always allow" grants are dropped when a server's
    config changes; non-object tool arguments now fail instead of
    invoking the tool with empty args.
  - Relay tunnel: a flooding client can no longer stall every session
    (try_send + abort instead of a blocking send); session slots are
    freed when the task exits (not only on relay disconnect); the E2E
    handshake is bounded by a 15s timeout on both sides; relay-path
    websockets cap frames at 4 MiB; `damon-relay` applies the per-IP
    cap to `/register` too and no longer leaks a slot when an upgrade
    never completes.
  - Channels: an anonymous/senderless message can no longer approve a
    known user's permission prompt; Telegram skips bot-authored
    messages (a bot could trigger AND approve a tool call); a deleted
    session no longer bricks the chat — the bridge retries once on a
    fresh session; Telegram bot tokens are stripped from logged errors;
    a zero `heartbeat_interval` from a Discord gateway can't panic the
    heartbeat task.
  - `/v1`: a mid-stream provider error now terminates the SSE stream
    with `[DONE]`; the 503 auth-resolution error no longer echoes the
    `!cmd`/keychain reference to unauthenticated callers; discovery
    probes resolve `env:`/`keychain:`/`!cmd` header values instead of
    sending them literally.
  - `session/cancel` sent with an id now gets a response; client error
    replies to server requests surface as errors instead of `null`.
  - `ToolCallAccumulator` bounds the streamed tool-call index (256) — a
    hostile upstream can't OOM the daemon with `index: 1e9`.
  - The model-glob matcher is linear-time — `*`-heavy patterns can't
    pin a worker.
  - npm client: `respond()`/`cancel()` wait for the reconnect gate like
    every other outbound frame; a malformed frame no longer crashes the
  - npm client: `respond()`/`cancel()` wait for the reconnect gate like
    every other outbound frame; a malformed frame no longer crashes the
    process; the unconsumed event queue is bounded.
- **Second review pass** (cross-verified audit):
  - Non-streaming `chat()` on every provider now reports the upstream
    status + raw body on failure — a gateway 502/504 with an HTML body
    no longer collapses into `error decoding response body`.
  - `openai-responses` `list_models` checks the HTTP status — a 401/500
    no longer masquerades as an empty model list.
  - Gemini and compat adapters read array-form `content` for system
    messages — an OpenAI-standard `[{type:"text",…}]` system prompt is
    no longer silently dropped (or merged into `"\n"`).
  - Anthropic `message_delta` usage now emits only the output-token
    increment over `message_start`'s baseline — metrics and `/v1` SSE
    no longer double-count output tokens.
  - Anthropic/Gemini SSE parsers drain a trailing un-terminated line at
    EOF — a proxy that cuts the last `data:` line's newline no longer
    loses the finish reason and final usage.
  - Providers return a typed `RateLimited` error on 429/529 honoring
    `Retry-After`; `run_prompt` backs off before its single retry.
  - `session/prompt` exists-check and `live_prompts` insert now run
    under ONE lock, and `session/delete` re-checks under the lock —
    a prompt can no longer register into a session being deleted.
  - Server→client requests cancelled mid-flight free their pending
    entry via a drop-guard instead of leaking until disconnect.
  - A stalled WS client is marked after the first send timeout — later
    notifications drop immediately instead of paying 10s per chunk.
  - A cancelled turn no longer rewrites a parallel tool call's real
    error (e.g. `permission denied`) as `cancelled` in history.
  - `maybe_compact` no longer clones the whole session tail per turn
    just to estimate tokens.
  - `damon prompt`/`chat` share ONE buffered stdin between the REPL and
    permission answers — typing during a permission prompt no longer
    corrupts input in both directions.
  - `damon health` exits non-zero on a non-2xx daemon response;
    `--relay` now requires `--relay-name` (clap).
  - Discord/Slack/Telegram sends honor `Retry-After`/`retry_after` on
    429 and retry the failed chunk once — a long split reply no longer
    loses its tail. Discord's heartbeat task is aborted on reconnect
    instead of detaching until its next tick.
  - Telegram's poll offset only advances on a parsed `update_id` — a
    malformed entry can no longer skip a real update.
  - Client `prompt()` frees its pending entry on send failure; inbound
    `session/update` notifications use `try_send` so a slow consumer
    can't backpressure the pump into stalling RPC responses.
  - Channel permission replies: an anonymous requester's prompt can only
    be approved by an anonymous replier — a named group member can no
    longer authorize an unidentified user's tool run.
  - Relay docs now state the real threat model (the relay sees the
    client proof — use a high-entropy token + wss://); `run_tunnel`
    warns on non-loopback `ws://` URLs.
  - `Config::load` warns when an existing config.toml is group/world
    readable (it may hold literal secrets).
  - Release tarballs ship `.sha256` sidecars and `npm install` verifies
    the checksum before extraction.

## 0.1.0 — 2026-09-16

Initial release — Damon as a local, always-on agent core (no changelog
existed at this tag; section reconstructed from the v0.1.0 tree):

- **Core daemon (`damond`)** with a built-in agent runtime: sessions,
  streaming, tool loop, interactive permission prompts, cancellation,
  context compaction (85% threshold), exposed as ACP-style JSON-RPC
  over WebSocket.
- **Provider layer**: OpenAI, Anthropic, Gemini plus compat presets
  (OpenRouter, Groq, DeepSeek, vLLM, Ollama… auto-discovered), model
  glob routing, `model:low/:medium/:high` thinking suffixes, and
  OpenAI-compatible `/v1/chat/completions` + `/v1/responses`
  endpoints for drop-in clients.
- **MCP stdio servers** declared in config; tools namespaced
  `server.tool` with per-server `auto_approve` or interactive
  permission prompts.
- **Surfaces**: `damon` CLI, embedded web UI at `/ui`, Rust + npm
  clients, and Telegram/Slack/Discord channel binaries with per-chat
  session mapping and `allow`/`deny` permission replies.
- **`damon-relay`** public-host tunnel — the daemon dials out, the
  link is end-to-end encrypted (X25519 + AES-256-GCM), the relay sees
  only ciphertext.
- **Secrets**: `env:`/`keychain:`/`!cmd` references only (literal keys
  rejected), OAuth tokens in the OS keychain with auto-refresh.
