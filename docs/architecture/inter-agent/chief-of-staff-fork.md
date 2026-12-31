# Chief of Staff (`CoS`) Fork-to-Delegate Pattern

This spec defines how a user-facing `CoS-main` session delegates complex work in the background via ACP `session/fork` without blocking the live conversation.

## Pattern Overview

- **Problem:** When a user discusses Task X with `CoS-main` and wants to delegate it while immediately pivoting to Task Y and Task Z, keeping delegation management (spawning workers, answering clarifying questions, reviewing diffs) inside `CoS-main` stalls the user.
- **Solution:** `CoS-main` calls `fork_delegate` to create a background `CoS-delegate-X` session anchored to the current discussion.
  - `CoS-main` stays immediately free for Task Y and Task Z.
  - `CoS-delegate-X` acts as a background **Delegation Shepherd**: it spawns/steers leaf workers, answers clarifying questions from the forked context, verifies outputs, and escalates only genuinely new or ambiguous decisions.
  - On completion, `CoS-delegate-X` returns a bounded structured handoff (see [messaging-and-extraction.md](./messaging-and-extraction.md)) into `CoS-main`'s daemon-managed inbox.

## Fork Modes (Attention Tax vs. Handoff Tax)

Per `2610.06069v1`, decomposition beats a single agent only when avoided attention tax exceeds handoff tax. Raw forking eliminates *outbound* handoff tax, but on a very long thread it copies 100% of unrelated noise into the delegate. Cockpit supports two explicit modes:

- **`fork_mode: "full"` (short/medium threads):**
  - Uses ACP `session/fork` directly.
  - Zero outbound context-transfer loss; preserves subtle constraints and rejected alternatives verbatim.
- **`fork_mode: "scoped_brief"` (long-lived `CoS-main` threads):**
  - Starts a fresh delegate session seeded with a compact Task X brief plus **verbatim** user constraints and `origin_human_event_id` references.
  - Avoids compounding attention tax when `CoS-main` already holds dozens of turns about unrelated tasks.

## Epoch Tracking & Drift Reconciliation

A fork freezes its context at `T_0` while the user continues evolving requirements in `CoS-main` at `T_1` (`2606.24535v1`).

- **`fork_epoch` stamp:** Record `CoS-main`'s monotonic turn counter on `CoS-delegate-X` at fork time.
- **Drift visibility on return:** Every completion or escalation envelope delivered to `CoS-main` includes `parent_turns_since_fork` and highlights whether `CoS-main` emitted steering/cancellation events since `fork_epoch`.
- **Stale-return guard:** When `parent_turns_since_fork > 0`, `CoS-main` treats the handoff as potentially stale and reconciles before applying irreversible conclusions.
- **Active steering primitives:**
  - **`notify_delegate(fork_id, delta)`:** Pushes an updated constraint or pivot into an active delegate's inbox at its next turn boundary.
  - **`supersede_delegate(fork_id, reason)`:** Marks a delegate's assumptions obsolete so its return is flagged as superseded.
  - **`cancel_delegate(fork_id)`:** Terminates the delegate and its leaf worker subtree cleanly.

## Role-Aware Capability Attenuation & Depth Caps

Monotonically attenuate capabilities at every hop to prevent recursive fork-bombs and lateral privilege escalation:

- **`CoS-main` (depth 0, operator-facing):**
  - Permitted: `fork_delegate`, `spawn_agent`, UI/Session tier, and (only if explicitly opted in) Admin tier.
- **`CoS-delegate-X` (depth 1, delegate shepherd):**
  - **Stripped:** `admin` tier and `fork_delegate` (prevents recursive CoS cloning unless explicitly re-authorized by the user).
  - **Permitted:** `spawn_agent` restricted to an attenuated subset of `allowed_spawn_profiles`, plus `report_result` and `message_parent` back to `CoS-main`.
- **Leaf worker (depth 2, terminal specialist):**
  - **Stripped:** `admin`, `fork_delegate`, and `spawn_agent`.
  - **Permitted:** `report_result` and `message_parent` strictly to its parent `CoS-delegate-X`.

## Parallel Workspace Isolation

Two concurrent `CoS-delegate-*` trees writing to the same git working tree will cause silent last-write-wins overwrites. Per `2611.41382v1` (CRT), deterministic isolation outperforms summarization or LLM judging:

- **Isolated worktrees / branches:** Require parallel writer delegates to operate in dedicated git worktrees or feature branches.
- **Daemon-enforced path write leases:** Where worktrees are impractical, enforce per-path write leases inside `cockpitd`.
- **Abstain and escalate on conflict:** On overlapping edits or merge conflicts, abstain from automatic overwriting and escalate both diffs to `CoS-main` / the human operator.
