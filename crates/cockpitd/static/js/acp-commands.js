import { el } from "./acp-render.js";
import { ACP_LIFECYCLE_TIMEOUT_MS, api } from "./api.js";

const COCKPIT_COMMANDS = [
  { name: "resume", description: "Switch or load an ACP session", source: "cockpit" },
  { name: "fork", description: "Fork this ACP session (parallel or checkpoint & branch)", source: "cockpit" },
  { name: "new", description: "Launch a new session", source: "cockpit" },
  { name: "diff", description: "Open latest edited file in editor", source: "cockpit" },
  { name: "export", description: "View & export session transcript", source: "cockpit" },
  { name: "cancel", description: "Cancel active agent turn", source: "cockpit" },
  { name: "model", description: "Switch active model", source: "cockpit" },
  { name: "mode", description: "Switch active mode", source: "cockpit" },
  { name: "clear", description: "Clear local timeline view", source: "cockpit" },
];

export function mergeSlashCommands(agentCommands, query, options = {}) {
  const q = String(query || "").toLowerCase();
  const supportsFork = Boolean(options && options.supportsFork);
  const seenAgent = new Set();
  const merged = [];
  for (const cmd of Array.isArray(agentCommands) ? agentCommands : []) {
    const name = String((cmd && cmd.name) || "").trim();
    if (!name) continue;
    const lower = name.toLowerCase();
    seenAgent.add(lower);
    if (!q || lower.startsWith(q)) {
      merged.push({
        name,
        description: String((cmd && cmd.description) || ""),
        source: "agent",
      });
    }
  }
  for (const cmd of COCKPIT_COMMANDS) {
    const lower = cmd.name.toLowerCase();
    if (lower === "fork" && !supportsFork) continue;
    if (seenAgent.has(lower)) continue;
    if (!q || lower.startsWith(q)) {
      merged.push(cmd);
    }
  }
  return merged;
}

export function renderSlashPopup(popup, matches, selectedIdx, onPick) {
  if (!popup) return;
  while (popup.firstChild) popup.removeChild(popup.firstChild);
  if (!matches || matches.length === 0) {
    popup.classList.remove("open");
    return;
  }
  matches.forEach((cmd, idx) => {
    const btn = el("button", `acp-slash-item${idx === selectedIdx ? " active" : ""}`);
    btn.type = "button";
    const left = el("span", "acp-slash-left");
    left.appendChild(el("span", "acp-slash-name", `/${cmd.name}`));
    const badgeCls = cmd.source === "agent" ? "acp-slash-badge agent" : "acp-slash-badge cockpit";
    left.appendChild(el("span", badgeCls, cmd.source === "agent" ? "Agent" : "Cockpit"));
    btn.appendChild(left);
    btn.appendChild(el("span", "acp-slash-desc", cmd.description || ""));
    btn.addEventListener("click", () => onPick(cmd));
    popup.appendChild(btn);
    if (idx === selectedIdx && typeof btn.scrollIntoView === "function") {
      btn.scrollIntoView({ block: "nearest" });
    }
  });
  popup.classList.add("open");
}

export function renderMentionPopup(popup, matches, selectedIdx, onPick) {
  if (!popup) return;
  while (popup.firstChild) popup.removeChild(popup.firstChild);
  if (!matches || matches.length === 0) {
    popup.classList.remove("open");
    return;
  }
  matches.forEach((filePath, idx) => {
    const slashIdx = filePath.lastIndexOf("/");
    const base = slashIdx >= 0 ? filePath.slice(slashIdx + 1) : filePath;
    const dir = slashIdx >= 0 ? filePath.slice(0, slashIdx) : "";
    const btn = el("button", `acp-slash-item${idx === selectedIdx ? " active" : ""}`);
    btn.type = "button";
    btn.title = filePath;
    const left = el("span", "acp-slash-left");
    left.appendChild(el("span", "acp-slash-name", base));
    left.appendChild(el("span", "acp-slash-badge cockpit", "File"));
    btn.appendChild(left);
    btn.appendChild(el("span", "acp-slash-desc", dir));
    btn.addEventListener("click", () => onPick(filePath));
    popup.appendChild(btn);
    if (idx === selectedIdx && typeof btn.scrollIntoView === "function") {
      btn.scrollIntoView({ block: "nearest" });
    }
  });
  popup.classList.add("open");
}

function clearSheetNode(node) {
  if (!node) return;
  while (node.firstChild) node.removeChild(node.firstChild);
}

export function openSlashSheet(matches, onPick) {
  const backdrop = document.getElementById("mob-sheet-backdrop");
  const titleEl = document.getElementById("mob-sheet-title");
  const bodyEl = document.getElementById("mob-sheet-body");
  const actionEl = document.getElementById("mob-sheet-hdr-action");
  if (!backdrop || !titleEl || !bodyEl) return;
  titleEl.textContent = "Slash Commands";
  clearSheetNode(actionEl);
  clearSheetNode(bodyEl);
  if (!matches || matches.length === 0) {
    bodyEl.appendChild(el("div", "mob-sheet-section", "No slash commands available."));
  } else {
    for (const cmd of matches) {
      const btn = el("button", "mob-sheet-row acp-slash-sheet-row");
      btn.type = "button";
      const tag = cmd.source === "agent" ? "[Agent]" : "[Cockpit]";
      btn.appendChild(el("span", "acp-slash-name", `/${cmd.name}`));
      btn.appendChild(el("span", "acp-slash-badge", tag));
      if (cmd.description) {
        btn.appendChild(el("span", "acp-slash-desc", cmd.description));
      }
      btn.addEventListener("click", () => {
        backdrop.classList.remove("open");
        onPick(cmd);
      });
      bodyEl.appendChild(btn);
    }
  }
  backdrop.classList.add("open");
}

export async function openUniversalResumeSheet(ctx) {
  const backdrop = document.getElementById("mob-sheet-backdrop");
  const titleEl = document.getElementById("mob-sheet-title");
  const bodyEl = document.getElementById("mob-sheet-body");
  const actionEl = document.getElementById("mob-sheet-hdr-action");
  if (!backdrop || !titleEl || !bodyEl) return;

  titleEl.textContent = "Resume / Load ACP Session";
  clearSheetNode(actionEl);
  clearSheetNode(bodyEl);

  const closeSheet = () => backdrop.classList.remove("open");
  const sessions = Array.isArray(ctx.sessions) ? ctx.sessions : [];
  const acpSessions = sessions.filter((s) => s && s.kind === "acp");

  const activeHdr = el("div", "mob-sheet-section", "Workspace ACP Sessions");
  bodyEl.appendChild(activeHdr);
  if (acpSessions.length === 0) {
    bodyEl.appendChild(el("div", "acp-resume-empty", "No other active ACP sessions."));
  } else {
    for (const sess of acpSessions) {
      const btn = el("button", `mob-sheet-row${sess.id === ctx.sessionId ? " active" : ""}`);
      btn.type = "button";
      const status = sess.status || "active";
      btn.textContent = `${sess.name || sess.id} (${status})`;
      btn.addEventListener("click", () => {
        closeSheet();
        if (ctx.onSwitchSession) ctx.onSwitchSession(sess.id);
      });
      bodyEl.appendChild(btn);
    }
  }

  const archivedWrap = el("div", "acp-resume-section");
  bodyEl.appendChild(archivedWrap);
  api("/api/v1/archives")
    .then((data) => {
      const list = Array.isArray(data && data.archives) ? data.archives : [];
      const archivedAcp = list.filter((s) => s && s.kind === "acp").slice(0, 12);
      if (archivedAcp.length === 0) return;
      archivedWrap.appendChild(el("div", "mob-sheet-section", "Archived / Saved ACP Sessions"));
      for (const sess of archivedAcp) {
        const btn = el("button", "mob-sheet-row");
        btn.type = "button";
        const label = sess.name || sess.id;
        btn.textContent = `${label} · ${sess.resume_id || "saved"}`;
        btn.addEventListener("click", async () => {
          if (sess.resume_id && ctx.supportsLoadSession && ctx.sessionId) {
            closeSheet();
            if (ctx.onLoadAgentSession) await ctx.onLoadAgentSession(sess.resume_id);
          } else if (sess.id) {
            closeSheet();
            try {
              const res = await api(`/api/v1/archives/${encodeURIComponent(sess.id)}/resume`, {
                method: "POST",
                timeoutMs: ACP_LIFECYCLE_TIMEOUT_MS,
              });
              const targetId = (res && res.session_id) || sess.id;
              if (ctx.onSwitchSession) ctx.onSwitchSession(targetId);
            } catch (err) {
              if (ctx.onError) ctx.onError(`Resume archive failed: ${err.message}`);
            }
          }
        });
        archivedWrap.appendChild(btn);
      }
    })
    .catch((err) => {
      archivedWrap.appendChild(el("div", "mob-sheet-section", "Archived / Saved ACP Sessions"));
      archivedWrap.appendChild(el("div", "acp-resume-empty", `Unable to load archives: ${err.message}`));
    });

  const agentWrap = el("div", "acp-resume-section");
  bodyEl.appendChild(agentWrap);
  if (ctx.supportsListSessions && ctx.sessionId) {
    agentWrap.appendChild(el("div", "mob-sheet-section", "Agent Native Sessions"));
    const loading = el("div", "acp-resume-empty", "Loading from agent…");
    agentWrap.appendChild(loading);
    api(`/api/v1/sessions/${ctx.sessionId}/acp/sessions`, {
      timeoutMs: ACP_LIFECYCLE_TIMEOUT_MS,
    })
      .then((res) => {
        clearSheetNode(agentWrap);
        agentWrap.appendChild(el("div", "mob-sheet-section", "Agent Native Sessions"));
        const sessionsList = Array.isArray(res && res.sessions) ? res.sessions : [];
        if (sessionsList.length === 0) {
          agentWrap.appendChild(el("div", "acp-resume-empty", "No sessions reported by agent."));
          return;
        }
        for (const item of sessionsList) {
          const aid = item && (item.sessionId || item.id);
          if (!aid) continue;
          const btn = el("button", "mob-sheet-row");
          btn.type = "button";
          btn.textContent = item.title ? `${item.title} (${aid})` : String(aid);
          btn.disabled = !ctx.supportsLoadSession;
          btn.addEventListener("click", async () => {
            closeSheet();
            if (ctx.onLoadAgentSession) await ctx.onLoadAgentSession(String(aid));
          });
          agentWrap.appendChild(btn);
        }
      })
      .catch((err) => {
        clearSheetNode(agentWrap);
        agentWrap.appendChild(el("div", "mob-sheet-section", "Agent Native Sessions"));
        agentWrap.appendChild(el("div", "acp-resume-empty", `Unable to list sessions: ${err.message}`));
      });
  }

  const manualHdr = el("div", "mob-sheet-section", "Load by Agent Session ID");
  bodyEl.appendChild(manualHdr);
  if (!ctx.supportsLoadSession) {
    bodyEl.appendChild(
      el("div", "acp-resume-empty", "This agent does not advertise session/load. Switch Cockpit sessions above instead.")
    );
  } else {
    const form = el("form", "acp-resume-form");
    const input = el("input", "acp-resume-input");
    input.type = "text";
    input.placeholder = "Paste acp_session_id…";
    input.autocomplete = "off";
    const submit = el("button", "primary acp-resume-load-btn", "Load");
    submit.type = "submit";
    form.addEventListener("submit", async (ev) => {
      ev.preventDefault();
      const targetId = input.value.trim();
      if (!targetId) return;
      closeSheet();
      if (ctx.onLoadAgentSession) await ctx.onLoadAgentSession(targetId);
    });
    form.appendChild(input);
    form.appendChild(submit);
    bodyEl.appendChild(form);
  }

  backdrop.classList.add("open");
}
