# Cockpit Inter-Agent & MCP Architecture

This folder specifies how Cockpit evolves from Slice 1 (unix-socket sub-agent spawning) into a capability-scoped MCP gateway, safe inter-agent messaging layer, and non-blocking Chief of Staff (`CoS`) fork-to-delegate orchestrator.

## Goals

- **Zero-friction agent discovery:** Agents receive Cockpit's own `stdio` MCP server automatically via ACP `mcpServers` instead of grepping Cockpit's source code or CLI flags.
- **ACP v1 & v2 forward-compatibility:** Use strict, version-resilient `mcpServers` payloads with explicit `type: "stdio"`, unique names, absolute executable paths, and zero credentials in `env`.
- **Server-side capability enforcement:** Derive caller identity (`session_id`, `parent_session_id`, `spawn_depth`, role) strictly from `COCKPIT_CAP_SOCKET` so runtime settings take effect immediately without restarting ACP sessions.
- **Bounded, high-integrity handoffs:** Prevent parent context bloat while preserving hard blockers, verification evidence, and taint provenance across multi-hop delegations.
- **Non-blocking orchestration:** Support a `CoS-main` session that forks background `CoS-delegate-*` shepherds without stalling the user's live conversation.

## Non-Goals

- **Host-side shell execution for UI intents:** `open_file` and `open_url` emit UI events only; the daemon never runs `xdg-open` on behalf of an agent.
- **Unrestricted mesh messaging:** Arbitrary session-to-session messaging is out of scope; communication follows strict parent-child subtree boundaries.
- **Autonomous self-modification of host daemon:** Admin tools (when opted in) must include self-preservation guardrails and human confirmation for destructive operations.

## Current Slice 1 Baseline

- **Capability socket daemon:** [crates/cockpitd/src/cap.rs](file:///mnt/Linux_DATA/projects_perso/perso-2nd-brain/repos/cockpit/crates/cockpitd/src/cap.rs) already defines `CapRegistry`, `CapRequest` (`spawn`, `send`, `status`, `read`, `stop`), `CapErrorCode`, `should_bind_cap_socket`, and `strip_cockpit_env_keys`.
- **Dynamic allowlist UI & API:** Depth-0 sessions receive `COCKPIT_CAP_SOCKET` on launch/resume/fork, and `allowed_spawn_profiles` can be toggled live in the Profile Editor, New Session wizard, and Session Settings Runtime tab.
- **ACP `mcpServers` plumbing:** [crates/cockpit-acp/src/protocol.rs](file:///mnt/Linux_DATA/projects_perso/perso-2nd-brain/repos/cockpit/crates/cockpit-acp/src/protocol.rs) already emits `"mcpServers": []` on `session/new`, `session/load`, and `session/fork`.

## Specification Index

- [mcp-gateway.md](./mcp-gateway.md) — Single `cockpitd mcp` stdio entrypoint, ACP v1/v2 compatibility rules, three opt-in capability tiers (UI/Session, Multi-Agent, Admin), subtree authorization, and CLI smoke-test checklist.
- [messaging-and-extraction.md](./messaging-and-extraction.md) — Daemon-managed parent inbox, taint/provenance envelopes, safe coalescing rules, turn-boundary delivery, 3-tier final answer extraction cascade, and independent verification gates.
- [chief-of-staff-fork.md](./chief-of-staff-fork.md) — `CoS-main` fork-to-delegate pattern, `full` vs. `scoped_brief` fork modes, `fork_epoch` drift detection, role-aware capability attenuation, and parallel workspace isolation.
- [rollout-plan.md](./rollout-plan.md) — Incremental, low-risk delivery slices from CLI smoke test (Slice 0) through Admin MCP (Slice 6).

## SOTA Literature Grounding

- **`2503.13657v3` (MAST, Cemri et al., 2025):** Taxonomy of 14 multi-agent failure modes across system design, inter-agent misalignment, and task verification (1,600+ traces). Motivates turn-boundary inbox delivery and independent verification gates.
- **`2602.11327v2` (Anbiaee et al., Feb 2026):** Security threat model for MCP, A2A, Agora, and ANP. Motivates mandatory server-side identity binding via `COCKPIT_CAP_SOCKET`.
- **`2604.04522v1` (HDP, Dalugoda, Apr 2026):** Lightweight cryptographic provenance for human delegation chains. Motivates recording `origin_human_event_id` and ordered hop IDs on envelopes.
- **`2604.04820v1` (ANX, Xu Mingze, Apr 2026):** Protocol-first decoupled architecture advocating LLM-bypassed UI-to-Core paths. Motivates UI-mediated `open_file`/`open_url` without host `xdg-open`.
- **`2506.23260v2` (Ferrag et al., Dec 2025):** Threat survey from prompt injections to protocol exploits. Motivates sandboxed agent interfaces and least-privilege tool scoping.
- **`2606.24535v1` (MemClaw, Margalit et al., Jun 2026):** Governed shared memory; surfaces stale propagation, contradiction loss under synchronous near-duplicate coalescing, and GET-by-ID authorization gaps.
- **`2608.24569v2` (Sun et al., Aug 2026):** *"When 'Must' Becomes 'Maybe'"* — multi-hop compression deactivated 97.2% of hard blockers; restoring verbatim blocker text raised recognition from 6.2% to 99.2%.
- **`2610.06069v1` (Anchan & Sen, Oct 2026):** Formal attention-tax vs. handoff-tax trade-off model. Motivates structured return caps with drill-down handles and `scoped_brief` fork mode for long-lived threads.
- **`2611.11104v1` (He, Patel, Wang, Nov 2026):** Analysis of 24 validated MCP CVEs (87.5% Critical/High, 66.7% injection and path traversal). Motivates strict access control and path validation.
- **`2611.41382v1` (CRT, Jlassi et al., Nov 2026):** Deterministic conflict resolution for shared state; rejects last-write-wins and self-reported confidence scores in arbitration.
- **`2612.44870v1` (Zhou & Wang, Dec 2026):** *"Read-Only Is Not Safe"* — audits ACP v1/v2 coding handoffs across 4,686 trials. Documents specification laundering (risk jump from 3.3% to 32.5%) and control-plane credential leaks.
