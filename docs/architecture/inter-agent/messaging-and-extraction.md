# Inter-Agent Messaging & Final Answer Extraction

This spec defines how child sessions communicate back to their parent through a daemon-managed inbox and how Cockpit extracts concise, high-integrity final answers without overwhelming the parent's context window.

## Daemon-Managed Parent Inbox

- **Strict routing:** A child session may message **only** its own `parent_session_id`, derived server-side from `COCKPIT_CAP_SOCKET`.
- **Non-spoofable server-stamped envelope:** Every `message_parent` and completion record is wrapped by `cockpitd` with immutable metadata:
  - **`sender_session_id`:** Authoritative ID of the emitting child.
  - **`sender_role`:** Role of the emitter (`delegate`, `worker`, etc.).
  - **`parent_epoch_at_spawn`:** Monotonic turn counter of the parent when the child or fork was created.
  - **`delegation_depth`:** Integer hop depth from the originating human session.
  - **`taint_level`:** Highest trust boundary crossed (`trusted_control`, `agent_synthesized`, or `contains_external_untrusted`).
  - **`origin_human_event_id`:** Lightweight provenance link to the initiating human instruction (`2604.04522v1` HDP).
  - **`seq`:** Strictly monotonic sequence number per child so the parent can detect gaps or superseded updates.

## Turn-Boundary Delivery & Anti-Laundering

- **Turn-boundary injection only:** Queue inbox messages and deliver them cleanly at the parent's next turn boundary (or wake the parent if idle). Never inject child payloads mid-tool-call (`2503.13657v3`).
- **Structural data delimiters:** Render child messages and handoff summaries inside explicit non-privileged delimiters (separating **data** from **instructions**). Never merge child text into system or developer prompt slots (`2506.23260v2`, `2612.44870v1`).
- **Anti-laundering warning:** Per `2612.44870v1`, provenance-free coding handoffs allow untrusted external content to be laundered into authoritative-sounding specs (increasing regression/risk from 3.3% to 32.5%). Preserving `taint_level` and `origin_human_event_id` ensures downstream orchestrators treat tainted summaries as untrusted evidence, not human mandates.

## Safe Coalescing & Rate Limits

- **Never drop state transitions:** Per `2606.24535v1`, synchronous near-duplicate coalescing can accidentally discard contradictory updates before downstream logic sees them. Cockpit's inbox coalescing rules are strict:
  - **Allowed to coalesce:** Consecutive identical-kind non-terminal `progress` updates from the same child (retaining the latest while preserving `seq`).
  - **Forbidden to coalesce or deduplicate:** Any state transition (`blocked`, `error`, `needs_human`, `completed`, `cancelled`). Every transition is preserved in order.
- **Rate and size caps:** Enforce per-child rate limits (e.g., burst/minute caps on `progress`) and bounded payload sizes to prevent inbox flooding or denial-of-context attacks.

## 3-Tier Final Answer Extraction Cascade

Never forward raw child transcripts, thinking blocks, or intermediate tool-call dumps into the parent session.

### Tier 1 — Explicit Structured Handoff (`report_result`)

Primary path. Spawned children are instructed to call `report_result` on completion:

- **`status`:** Enum (`completed`, `blocked`, `failed`, `needs_human`, `cancelled`).
- **`summary`:** Concise human/parent-readable outcome (subject to the Tier 3 prose cap).
- **`blockers[]`:** Hard blockers, failing checks, unresolved security flags, or violated invariants.
  - **Mandatory verbatim invariant:** Per `2608.24569v2`, multi-hop compression deactivated 97.2% of hard blockers, while preserving verbatim blocker text raised recognition from 6.2% to 99.2%. `blockers[]` MUST be stored and forwarded **verbatim and uncompressed**, exempt from LLM re-summarization and exempt from the inline prose byte budget.
- **`verification_evidence[]`:** Concrete, falsifiable artifacts (command exit codes, test pass/fail counts, diff hashes). Exempt from prose truncation.
- **`artifacts[]`:** Paths, URLs, or commit SHAs created/modified.
- **`open_questions[]`:** Explicit decisions requiring parent or human judgment.
- **No confidence fields:** Exclude agent self-reported confidence scores from routing, auto-acceptance, or conflict arbitration (`2611.41382v1`).

### Tier 2 — Final Assistant Text Fallback

Used only when a child reaches `end_turn` without calling `report_result`:

- Extract **only** the final assistant text emitted after the last tool call in the ACP event stream, stripping thinking/reasoning blocks and intermediate tool chatter.
- Tag the returned envelope explicitly as **`provenance: "fallback_prose"`** and **`verified: false`** so orchestrators never mistake confident closing prose for a verified structured handoff (`2503.13657v3`).

### Tier 3 — Hard Inline Cap & Drill-Down Handle

Balances attention tax vs. handoff tax (`2610.06069v1`):

- Cap inline `summary` prose at **4–8 KB** when returning to the parent.
- Preserve `blockers[]` and `verification_evidence[]` **outside** this byte cap so trailing failure details are never sliced off.
- When prose exceeds the cap, return a bounded excerpt plus a paginated drill-down handle: **`get_agent_output(child_id, offset, limit)`** (authorized via the subtree ownership invariant).

## Independent Verification Gate

- For coding delegations, `cockpitd` should prefer **daemon-recorded evidence** (actual process exit status, git diff stat, targeted test runner result) over LLM prose self-reports when recording `verification_evidence[]` (`2612.44870v1`, `2503.13657v3`).
- A task returning `status: "completed"` with non-empty `blockers[]` or non-zero verification exit codes is surfaced with an explicit warning flag to the parent/user.
