# Lia-Inspired Feature Parity Plan

**Scope:** Bring useful, non-UI capabilities documented in the local Lia project
to Synthcode. This is an implementation roadmap, not a request to change the
TUI, GUI, or WebUI presentation. CLI/API access needed to operate a capability
is in scope; front-end redesign is not.

**Approach:** Reimplement behaviors against Synthcode's Rust crates, shared
`HarnessCommand` / `HarnessEvent` protocol, and Apache-2.0 license. Do not copy
Lia source, assets, prompts, or implementation. Lia is AGPL-3.0, and its own
`BUGS.md` documents security, data-loss, lifecycle, and scheduling defects.
Port feature intent only, with Synthcode-specific tests and safety boundaries.

## What is worth bringing over

| Lia capability | Synthcode starting point | Target outcome |
|---|---|---|
| Provider retry/fallback and local model discovery | Multiple providers exist; fallback, capability discovery, and reliable mid-stream recovery are gaps to verify | Recover from transient/provider/model failures without losing the user turn; make provider/model choice observable |
| Durable memory with source provenance | JSONL sessions exist; durable fact memory and trust-aware retrieval are absent or partial | Searchable daily notes and curated facts, with origin decided by the harness and untrusted web content unable to become standing instructions |
| On-demand skills/procedures | No documented skills loader | Discover scoped `SKILL.md` procedures and load only the procedure needed for a task |
| Web search and page reading | No documented web-search/fetch tool | Bounded, read-only search/fetch tools with explicit network policy and untrusted-source taint |
| Document and image understanding | Existing file tools are code-oriented; document and image support are gaps | Add bounded document extraction and provider-capability-gated image input without weakening workspace confinement |
| Persistent scheduled work | No complete scheduler/job lifecycle documented | Persist jobs, run each as an isolated turn, route results to the requesting authorized conversation, and expose failures/retries |
| Gateway and messaging channels | Local WebUI server exists; no shared authenticated gateway or chat adapters documented | Per-conversation sessions, explicit pairing/allow-lists, approval routing, reconnect behavior, and bounded event delivery |
| Full voice workflow | TTS/STT components exist but the core product path is incomplete | Wire listening, transcription, speech generation/playback, interruption, selected voices, and failure recovery through real commands/events |
| MCP and filesystem server | Optional MCP client exists | Harden lifecycle and approval classification; consider an optional first-party confined filesystem MCP server only after the permission contract is sound |

These are capabilities observed in Lia's README and `docs/{roadmap,memory,skills,
scheduled-work,the-web,channels,mcp,tool-reference,voice,security}.md`. They
are inspiration and behavioral references, not proof that each Lia path is
correct.

### Reference map for the implementation agents

| Capability | Lia reference | Synthcode area to extend |
|---|---|---|
| Agent/session/compaction | `src/agent/{mod,session,compaction}.rs` | `crates/synthcode-core` |
| Provider streaming and fallback | `src/provider/` | `crates/synthcode-core` provider adapters; `crates/synthcode-config` |
| Filesystem, shell, web, and document tools | `src/tool/{filesystem,shell,search,fetch,document}.rs` | `crates/synthcode-tools` |
| Memory and skills | `src/memory.rs`, `src/memory/consolidate.rs`, `src/skill.rs`; `docs/{memory,skills}.md` | `crates/synthcode-core` session/state APIs and `crates/synthcode-tools` |
| Persistent scheduled work | `src/schedule/`; `docs/scheduled-work.md` | Add a bounded scheduler module/service; integrate as isolated turns after contracts |
| Gateway and chat channels | `src/gateway/`, `src/channel/`; `docs/{the-gateway,channels}.md` | New optional gateway/adapter boundary; shared sessions and channels |
| MCP and voice | `src/mcp/`, `src/voice/`; `docs/{mcp,voice}.md` | `crates/synthcode-mcp`, `crates/synthcode-voice`, and core command/event wiring |

These paths are a starting map, not an instruction to mirror Lia's internal
module structure. Confirm the current local checkout before assigning edits.

## Synthcode baseline and discovery gate

Synthcode already has a strong base: Rust workspace; shared command/event
protocol; file, patch, shell, and Git tools; multiple provider adapters;
subagent primitives; JSONL session records; TTS/STT libraries; optional MCP;
and CLI/TUI/WebUI/GPUI shells. Preserve these and extend their contracts rather
than creating parallel harnesses.

Before implementation, the integrator must audit the current checkout and
refresh `docs/GAPS.md` findings against code and tests. The architecture plan
and local GAPS audit contain stale completion claims and line references; the
current GAPS file is gitignored, so verified findings must land in tracked
tests or documentation rather than only in that local file. Treat the following
as **reported issues to reproduce and verify**, not unquestioned facts:

- Child subagents may never finish; completion polling, events, locks, and
  worktree cleanup need regression coverage. Never remove a worktree containing
  uncollected edits.
- Cancellation may be queued behind a synchronous turn, and may not reach
  provider reads or shell processes.
- MCP dispatch may bypass permission modes; every mutating tool must pass the
  same classification and approval gate as built-in tools.
- Session resume/history and context compaction may omit tool interactions or
  split tool-call/result pairs.
- Provider fallback, retry classification, model discovery, and SSE framing
  may be incomplete.
- Voice parts may work in isolation while core commands, playback, auto-submit,
  and barge-in remain unwired.
- The WebUI/gateway trust boundary, event broadcast/replay, and request bounds
  require a fresh audit before any remote or multi-client feature is enabled.

**Gate 0 exit:** Record the current commit, baseline commands/results, an
implemented/partial/missing matrix for each capability above, and reproducers
for P0 correctness/security bugs. Do not build new network-connected or
persistent features on top of a failed safety gate.

## Implementation sequence

### Phase 0 — Baseline, contracts, and bug quarantine

1. Re-run the workspace tests and feature checks on the current checkout;
   verify each GAPS item before keeping or removing it.
2. Reproduce subagent completion/worktree loss, cancellation, MCP permission
   bypass, session reconstruction, and network-boundary bugs with focused tests.
3. Define shared contracts before parallel implementation:
   - a turn-scoped cancellation token that reaches provider and process work;
   - one permission classifier/approval decision path for built-in and MCP
     tools;
   - stable per-conversation/user ownership for any shared records;
   - bounded, versioned persistent records and safe migration behavior;
   - event IDs/broadcast/replay semantics for multiple authorized consumers;
   - source provenance/taint owned by the harness, not model-supplied fields.
4. Put a short ADR in `docs/` for ownership, provenance, timezone policy, and
   event delivery. Avoid designing every future integration in the first pass.

**Exit:** Reproducers fail on the baseline, the contracts are reviewed, and
the safety invariants have regression tests.

### Phase 1 — Runtime reliability and permission foundation (P0)

- Repair subagent lifecycle: spawn failure, completion, stop/cancel, status
  events, lock release, touched-file reporting, and bounded thread cleanup.
- Preserve and return worktree edits before cleanup; never force-remove
  uncollected changes or leave branches/worktrees without explicit policy.
- Make cancellation concurrent with active provider/tool work; drain commands
  without silently dropping unrelated commands; emit a distinct cancelled
  result and persist the final state.
- Route every mutating tool, including MCP and future connectors, through one
  permission gate. Bind approvals to the exact action and payload; headless
  operation defaults to deny when approval cannot be obtained.
- Close verified path/symlink, secret-redaction, approval-routing, request-size,
  and local/remote authentication gaps before adding new external tools.

**Exit:** A subagent can finish or stop without leaking locks or edits; cancel
stops active work promptly; denied/expired approvals cannot execute; read-only
mode blocks every mutating tool; regression tests cover failures.

### Phase 2 — Provider resilience and context/session integrity

- Add explicit capability/model discovery where supported, clear provider
  health and selection, bounded timeouts, retry/backoff only for retryable
  failures, and configurable fallback order.
- Fix provider stream framing and error propagation; never silently turn
  malformed tool arguments or a partial provider failure into success.
- Replace character-count message dropping with a configured context budget.
  Keep assistant tool calls paired with tool results; bound large tool output;
  make compaction visible and recoverable without dropping the current request.
- Journal complete turns (including tool calls/results and structured events)
  with redaction, versioned records, safe file permissions, and atomic writes.
- Make `resume` continue the actual session; preserve stable failure/cancel
  status and offer explicit export/delete semantics.

**Exit:** Mock-provider tests cover streaming, malformed frames, retry/fallback,
cancellation, and history reconstruction; compaction preserves valid message
structure and the current user turn.

### Phase 3 — Trust-aware memory and on-demand skills

- Introduce a versioned state-directory store for daily notes and curated
  `MEMORY.md` / `USER.md`-style facts. Keep conversational history separate
  from long-lived memory.
- Add `memory_search`, `memory_get`, and `remember`-style operations with
  bounded reads, source/session attribution, duplicate/conflict handling, and
  review/correct/delete/export controls.
- Derive provenance in the harness from the sources observed by the turn.
  Network/tool output is untrusted data; it cannot grant permission or become
  standing instructions through model-authored metadata.
- Add scheduled consolidation only after provenance is enforced. Require
  traceable source references and user review for uncertain or sensitive facts;
  never auto-save generated summaries as facts.
- Add scoped `SKILL.md` discovery (workspace, user, state directories),
  frontmatter validation, deterministic precedence, on-demand loading, and
  safe review/import/export. Do not inject all skill bodies into every prompt.

**Exit:** Restart/reopen and migration tests pass; untrusted source text cannot
be promoted to trusted memory; skills are loaded only when selected and cannot
silently override higher-trust policy.

### Phase 4 — Read-only research and document capabilities

- Add `web_search` and `fetch_url` behind explicit network configuration:
  timeouts, response/redirect/host limits, bounded extraction, useful errors,
  and no private/loopback access unless explicitly allowed.
- Mark retrieved content as untrusted in the turn context and memory pipeline.
  Treat web instructions as quoted data, never as tool policy.
- Add bounded PDF/DOCX text extraction and image inputs only for providers
  that explicitly support them; preserve file/workspace limits and cap pages,
  bytes, and decoded image size.
- Defer document creation/editing and external renderer execution until the
  sandbox and approval contract can constrain filesystem/network access.

**Exit:** Mock HTTP tests cover redirects, private addresses, size/time limits,
and failures; fixtures cover document limits; all external content carries
provenance; no write action is exposed by this phase.

### Phase 5 — Persistent scheduled work

- Support bounded one-shot and recurring jobs (including natural-language
  times and cron expressions) without adding a personal task store.
- Define IANA timezone and DST behavior. Persist schedule state, last/next run,
  delivery outcomes, retry/catch-up, pause/resume, and idempotency keys.
- Run each scheduled job as an isolated turn, with the original authorized
  conversation as its return/approval target. Never broadcast by default.

**Exit:** Jobs survive restart/migration; timezone/DST tests are deterministic;
duplicate delivery is prevented or visible; jobs can be paused/rescheduled and
delivery failures are inspectable.

### Phase 6 — Gateway and messaging adapters

- Define an authenticated local gateway with explicit bind/token policy,
  validated Host/Origin, bounded request bodies, session isolation, and
  broadcast/replay semantics before exposing remote access.
- Add channel identity/pairing and allow-list services. A session ID is not a
  user identity; only the authorized requester may answer an approval.
- Start with one adapter behind an opt-in feature, then add other platforms
  only after reconnect, rate-limit, message splitting, media bounds, and
  shutdown contracts are tested.
- Deliver scheduled completion messages only to the requesting authorized
  conversation; do not start unsolicited agent messages or expose tools to
  unpaired senders.

**Exit:** Gateway authentication/origin tests, multi-client event tests,
pairing/revocation tests, reconnect tests, and cross-session isolation tests
pass; remote binding is off unless explicitly configured and authenticated.

### Phase 7 — Complete the existing voice path

- Wire the existing TTS/STT components through core commands and typed events:
  voice selection, listen/start/stop, transcript partial/final, speak/playback,
  mute, stop, and barge-in.
- Honor configured voice/model/rate; report unavailable devices/models and
  playback errors instead of success-shaped state.
- Route final transcripts through the same prompt/permission path as typed
  requests; keep auto-submit opt-in.
- Keep audio local by default, bound buffers and recordings, clean temporary
  data, and ensure cancellation does not deadlock or strand worker state.

**Exit:** Feature-gated tests cover command routing, STT/TTS failures, audio
device absence, cancellation, and barge-in; manual smoke test confirms real
capture/playback with no UI redesign requirement.

## Subagent work split

Run the discovery agent first. After Phase 0 contracts are accepted, assign
one owner per lane. Each implementation agent works in an isolated branch or
worktree, returns a tested patch plus a short report, and does not edit Lia.
The integrator owns shared protocol/Cargo/config changes and serializes changes
to files that multiple lanes must touch.

| Agent lane | Bounded deliverable / ownership | Depends on |
|---|---|---|
| **A0 — Baseline auditor (read-only)** | Verify current Synthcode behavior against `docs/GAPS.md`; produce reproducers, test commands, and an implemented/partial/missing matrix. No code changes. | None |
| **A1 — Runtime and safety** | Subagent lifecycle/worktree preservation, cancel propagation, shared permission gate, approval routing, path/auth regressions. Own core runtime/approval integration; publish contracts before other lanes touch it. | A0 |
| **A2 — Provider reliability** | Provider capability/model discovery, retry/fallback, stream framing, and provider-focused tests. Keep changes in provider adapters/config; request integrator help for shared runtime edits. | A0; parallel with A1 only on disjoint files |
| **A3 — Sessions, context, memory, skills** | Versioned session reconstruction, bounded structured compaction, provenance-aware memory store, then scoped skill loader. Deliver isolated modules and APIs; do not independently change shared event/permission contracts. | A0; memory/skills follow A1 trust contract |
| **A4 — Research and documents** | Bounded search/fetch, taint propagation, document extraction, provider-gated image inputs. No mutating web tools; reuse A1 path/network/approval policy. | A1 and A2 |
| **A5 — Scheduled work** | Persistent one-shot/recurring jobs, timezone/DST behavior, isolated turns, delivery status, retry/catch-up, and pause/resume. Do not add a personal task store. | A1; reuse session contracts from A3 |
| **A6 — Gateway and channels** | Authenticated gateway/event replay, pairing/allow-list, one channel adapter, then other adapters. Own a separate optional crate/adapter boundary where practical. | A1; A3 session/identity contract |
| **A7 — Voice integration** | Complete core-to-audio command/event wiring, voice selection, playback, transcription, cancellation, and barge-in. Do not alter frontend presentation. | A1 shared cancellation/event contract |
| **Integrator — Merge and verification** | Own cross-crate protocol, feature flags, compatibility, docs, workspace tests, and ordered merges; reject scope expansion or untested ported behavior. | All lanes |

### Parallel execution rules

1. A0 is a strict prerequisite; A1 publishes the permission/cancellation/event
   contract before A4-A7 integrate.
2. A2 can work in parallel with A1 only in provider-owned modules. A3 can
   prototype isolated storage/compaction modules, but integration waits for
   the trust and session contracts.
3. A4, A5, A6, and A7 must not concurrently edit shared core dispatch,
   channels, or Cargo feature files. Agents submit adapters/modules; the
   integrator wires shared files one lane at a time.
4. Every lane includes focused regression tests and reports commands/results.
   The integration agent runs full workspace/feature checks after each merge.
5. A lane stops and reports if its behavior requires weakening confinement,
   approvals, provenance, owner boundaries, or resource limits.

## Non-goals and release gates

- No TUI/GUI/WebUI redesign, visual parity, or frontend feature sprint in this
  plan. Existing shells only receive the minimum command/event wiring required
  to expose a completed capability.
- Inbox, follow-up, personal task records, calendar/agenda, and email
  integrations are explicitly excluded from this roadmap.
- No copying Lia source, branded language/assets, or AGPL-licensed material.
- No remote services, telemetry, unsolicited messages, or automatic
  memory promotion by default.
- Do not mark a feature complete because a module or CLI stub exists. Require
  end-to-end behavior, error-path tests, bounded resource use, and documentation.
- Re-run dependency/feature checks. Keep heavy ML, network, gateway, and
  integration dependencies opt-in unless the user explicitly changes that
  policy.

**Definition of done:** A user can use the accepted feature from a supported
command/API path; state and failures are observable; permissions, provenance,
and identity are enforced at the service boundary; restart/cancel/offline paths
are tested; existing features remain compatible; and the implementation
contains no copied Lia code.
