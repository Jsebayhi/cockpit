# Inter-Agent & MCP Rollout Plan

Each slice is independently testable and preserves the existing Slice 1 capability-socket foundation (`crates/cockpitd/src/cap.rs`).

## Slice 0 — ACP CLI `mcpServers` Smoke Test

- Verify `agy acp` and `gemini --acp` both accept and connect to a `type: "stdio"` MCP server passed in `session/new` with an absolute executable path and empty secret `env`.
- Document any CLI-specific protocol quirks (startup timeout, stderr capture, v1 vs. v2 discriminator handling).
- **Exit criterion:** One confirmed end-to-end tool call inside each CLI through ACP `mcpServers`.

## Slice 2 — Cockpit MCP Gateway & UI/Session Tier

- Implement `cockpitd mcp` stdio entrypoint connecting to `COCKPIT_CAP_SOCKET`.
- Populate `mcpServers` in `session/new`, `session/load`, and `session/fork` in [crates/cockpit-acp/src/protocol.rs](file:///mnt/Linux_DATA/projects_perso/perso-2nd-brain/repos/cockpit/crates/cockpit-acp/src/protocol.rs).
- Ship the **UI / Session tier**: `open_file(path, line?, col?)`, `open_url(url)`, and `session_info()` over WebSocket UI events (zero host `xdg-open`, strict `http://`/`https://` allowlist and path validation).
- **Exit criterion:** An ACP agent opens a file in Cockpit's viewer drawer and renders a clickable URL card without host shell execution.

## Slice 3 — Multi-Agent MCP Tools & Extraction Cascade

- Wrap existing `cap.rs` operations as MCP tools: `list_spawn_profiles`, `spawn_agent`, `send_to_agent`, `wait_agent`, `get_agent_result`, `get_agent_output`, `cancel_agent`.
- Add child `report_result(status, summary, blockers[], verification_evidence[], artifacts[], open_questions[])` with mandatory verbatim `blockers[]` and `verification_evidence[]` exempt from prose byte caps.
- Implement Tier 2 fallback (`provenance: "fallback_prose", verified: false`) and Tier 3 4–8 KB prose cap + paginated `get_agent_output`.
- Enforce uniform caller-subtree authorization on every handle-taking operation.
- **Exit criterion:** Parent spawns a worker via MCP with zero source-code discovery; receives a bounded structured handoff with preserved blockers; cross-subtree handle access is rejected.

## Slice 4 — Daemon-Managed Parent Inbox & Taint Envelope

- Add server-stamped inbox envelopes (`sender_session_id`, `sender_role`, `parent_epoch_at_spawn`, `delegation_depth`, `taint_level`, `origin_human_event_id`, `seq`).
- Implement `message_parent(kind, body)` with strict turn-boundary delivery and non-privileged structural data delimiters.
- Enforce safe coalescing (collapse only non-terminal `progress`; never drop state transitions) plus per-child rate/size caps.
- **Exit criterion:** Child escalates a `blocked` state mid-flight; parent sees it cleanly at the next turn boundary even after preceding `progress` updates.

## Slice 5 — Chief of Staff Fork-to-Delegate

- Add `fork_delegate` supporting both `fork_mode: "full"` and `fork_mode: "scoped_brief"`.
- Track `fork_epoch` and surface `parent_turns_since_fork` on return/escalation; add `notify_delegate`, `supersede_delegate`, and `cancel_delegate`.
- Enforce role-aware capability attenuation (`CoS-main` depth 0 → `CoS-delegate` depth 1 with `fork_delegate` & `admin` stripped → leaf worker depth 2).
- Integrate git worktree / path write-lease isolation for parallel writer delegates.
- **Exit criterion:** `CoS-main` delegates Task X in the background, stays responsive on Task Y, steers Task X when requirements pivot, and reconciles the final handoff without silent overwrites.

## Slice 6 — Opt-In Admin MCP Tier

- Add explicit opt-in Admin tier for trusted operator sessions (session/profile/archive inspection, daemon health, bounded log tails).
- Enforce human-confirmed UI gating for destructive operations and hard blocks against terminating the host daemon or deleting active workspaces.
- **Exit criterion:** Operator session diagnoses daemon/session state via MCP while self-destructive calls are blocked without explicit human confirmation.
