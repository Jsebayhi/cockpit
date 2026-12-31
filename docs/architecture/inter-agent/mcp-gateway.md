# Cockpit MCP Gateway Specification

This spec defines Cockpit's built-in `stdio` MCP server (`cockpitd mcp`), how it is injected into ACP sessions, and how capability tiers are enforced dynamically over `COCKPIT_CAP_SOCKET`.

## Transport & ACP v1/v2 Forward-Compatibility

- **Single entrypoint:** Expose one subcommand, `cockpitd mcp`, running over `stdio` and forwarding tool calls to the session's Unix domain capability socket (`COCKPIT_CAP_SOCKET`).
- **Injection points:** Populate `mcpServers` in `session/new`, `session/load`, and `session/fork` within [crates/cockpit-acp/src/protocol.rs](file:///mnt/Linux_DATA/projects_perso/perso-2nd-brain/repos/cockpit/crates/cockpit-acp/src/protocol.rs).
- **ACP v2 schema requirements (adopted from day one):**
  - **Explicit discriminator:** Always include `"type": "stdio"` on each stdio server object.
  - **Strict uniqueness:** Ensure `name` values across `mcpServers` (e.g., `"cockpit"`) and keys within `env` are unique.
  - **Absolute executable path:** Set `command` to the resolved absolute path of the `cockpitd` binary (never a bare name relying on `PATH`).
  - **Zero secret credentials in `env`:** Do not place bearer tokens, API keys, or daemon secrets in `mcpServers[].env`; authenticate exclusively via the per-session Unix socket path and OS peer credentials.
- **Future transport option:** Once ACP v2 ratifies stateless MCP-over-ACP (`mcp/message` envelopes), Cockpit can optionally expose the same handlers without spawning a `stdio` subprocess while keeping `stdio` `mcpServers` as the mandatory baseline.

## Server-Side Identity & Dynamic Policy

- **No self-asserted identity:** `cockpitd mcp` never passes a caller-supplied `session_id` as an authority token. `cockpitd` derives `session_id`, `parent_session_id`, `spawn_depth`, and `role` strictly from the bound listener socket (`COCKPIT_CAP_SOCKET`).
- **Live policy without restart:** ACP v1 attaches `mcpServers` only at session creation/load/fork time. Because `cockpitd mcp` queries the live daemon on every call, toggling `allowed_spawn_profiles` or tier flags in Runtime Settings takes effect immediately without restarting the ACP session.
- **Env hygiene:** Continue applying `strip_cockpit_env_keys` before spawning agent processes so child environments cannot spoof or override `COCKPIT_*` control variables (`2612.44870v1`).
- **Child socket attenuation:** Extending `COCKPIT_CAP_SOCKET` to child sessions (`spawn_depth > 0`) binds a strictly attenuated capability set (no `admin` tier, no unauthorized spawning, `report_result` and `message_parent` scoped solely to the child's own parent).

## Three Opt-In Capability Tiers

All tiers share the single `cockpitd mcp` binary and are enabled/disabled per profile or live session runtime settings.

### 1. UI / Session Tier

Safe default when Cockpit MCP integration is enabled for a session.

- **`open_file(path, line?, col?)`:** Requests the UI to open a file in the in-app viewer drawer (mobile/web) or offer a configured editor deep-link (desktop). Validates path format and workspace boundaries server-side (`2611.11104v1`).
- **`open_url(url)`:** Requests the UI to display a clickable card or open a link client-side. Strictly allowlists `http://` and `https://` schemes; rejects `file://`, `javascript:`, and custom schemes.
- **`session_info()`:** Returns non-sensitive metadata for the current session (session ID, profile name, `spawn_depth`, `role`, active capability tiers, `allowed_spawn_profiles` names).
- **Human-only execution invariant:** Never invoke `xdg-open` or host shell commands from the daemon (`2604.04820v1` ANX LLM-bypassed UI path).

### 2. Multi-Agent Tier

Automatically active when `allowed_spawn_profiles` is non-empty (for parent/orchestrator roles) or when running as a spawned child session.

- **Parent / orchestrator tools:**
  - **`list_spawn_profiles()`:** Returns profiles permitted by the caller's live `allowed_spawn_profiles` allowlist with short descriptions (eliminates blind guessing).
  - **`spawn_agent(profile, name?, cwd?, prompt?, wait?)`:** Wraps `CapRequest::Spawn`; enforces `MAX_CHILDREN_PER_PARENT`, `MAX_CHILDREN_DAEMON_WIDE`, and depth caps.
  - **`send_to_agent(handle, prompt)`:** Wraps `CapRequest::Send`; delivers prompt to a child within the caller's subtree.
  - **`wait_agent(handle, timeout_secs?)`:** Blocks until the child reaches a terminal state or timeout, returning the bounded Tier 1–3 result envelope.
  - **`get_agent_result(handle)`:** Returns the structured completion payload (or live status if still running) without dumping raw transcripts.
  - **`get_agent_output(handle, offset?, limit?)`:** Paginated drill-down handle for inspecting additional child output on demand.
  - **`cancel_agent(handle)`:** Wraps `CapRequest::Stop`; terminates a child within the caller's subtree.
- **Child tools (`spawn_depth > 0`):**
  - **`report_result(status, summary, blockers[], verification_evidence[], artifacts[], open_questions[])`:** Primary structured completion handoff (see [messaging-and-extraction.md](./messaging-and-extraction.md)).
  - **`message_parent(kind, body)`:** Sends a bounded `progress`, `blocked`, or `question` message strictly to the caller's own parent inbox.

### 3. Admin Tier

Explicit opt-in only for trusted operator sessions.

- **Scope:** Inspect/manage sessions, profiles, archives, daemon health status, and bounded log tails.
- **Self-preservation guardrails:**
  - Reject self-destructive operations (e.g., terminating the calling session's host `cockpitd` process or deleting active workspaces) without an explicit human-confirmed UI prompt (`2604.04820v1`).
  - Strip the Admin tier automatically on every `spawn_agent` or `fork_delegate` call unless explicitly re-granted by the human operator.

## Subtree Authorization Invariant

- **Uniform handle checking:** Close the GET-by-ID authorization gap observed in `2606.24535v1` by enforcing caller-subtree ownership on **every** handle-taking tool: `get_agent_result`, `get_agent_output`, `send_to_agent`, `wait_agent`, and `cancel_agent`.
- **No sibling peering:** A child session or parallel fork guessing another session's ID or handle receives `CapErrorCode::Denied` (never data existence leaks beyond uniform error formatting).
- **OS-level confinement pairing:** Logical MCP tier gating is a defense-in-depth layer alongside OS/container credential isolation so read-only planners cannot leak host secrets into handoff payloads (`2612.44870v1`).

## Pre-Implementation Verification (Smoke Test)

Before writing the full gateway, verify that both primary ACP CLIs honor `mcpServers` in `session/new`:

- Send a minimal `session/new` payload containing one `type: "stdio"` echo/ping MCP server with an absolute path and zero secrets in `env`.
- Confirm `agy acp` connects to the server, lists its tool, and successfully invokes it within a turn.
- Confirm `gemini --acp` connects to the server, lists its tool, and successfully invokes it within a turn.
- Record any CLI-specific quirks (e.g., whether `type: "stdio"` is accepted or rejected on v1 builds, startup timeouts, or stderr handling) before implementing Slice 2.
