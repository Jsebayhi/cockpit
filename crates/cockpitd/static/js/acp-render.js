export function el(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined && text !== null) node.textContent = String(text);
  return node;
}

export function formatTokenCount(n) {
  if (typeof n !== "number" || !Number.isFinite(n) || n < 0) return "0";
  if (n >= 1000000) return `${(n / 1000000).toFixed(1)}M`;
  if (n >= 1000) return `${(n / 1000).toFixed(n >= 100000 ? 0 : 1)}k`;
  return String(Math.round(n));
}

export function formatTokenMeter(usage) {
  if (!usage) return null;
  const used = usage.total_tokens ?? usage.input_tokens ?? null;
  const limit = usage.context_limit ?? null;
  if (used === null && limit === null) return null;
  let ratio = 0;
  if (used !== null && limit && limit > 0) ratio = used / limit;
  const label = limit && limit > 0
    ? `${formatTokenCount(used || 0)} / ${formatTokenCount(limit)}`
    : `${formatTokenCount(used || 0)} tok`;
  let level = "";
  if (ratio >= 0.9) level = "crit";
  else if (ratio >= 0.75) level = "warn";
  return { label, level, ratio };
}

export function extractChunkText(payload) {
  if (!payload) return "";
  if (typeof payload.text === "string") return payload.text;
  if (payload.content && typeof payload.content.text === "string") return payload.content.text;
  if (Array.isArray(payload.content)) {
    return payload.content
      .map((part) => (part && typeof part.text === "string" ? part.text : ""))
      .join("");
  }
  return "";
}

function appendInlineFormatted(parent, text) {
  const pattern = /(`[^`\n]+`|\*\*[^*\n]+\*\*)/g;
  let lastIndex = 0;
  let match;
  while ((match = pattern.exec(text)) !== null) {
    if (match.index > lastIndex) {
      parent.appendChild(document.createTextNode(text.slice(lastIndex, match.index)));
    }
    const token = match[0];
    if (token.startsWith("`") && token.endsWith("`")) {
      parent.appendChild(el("code", "acp-md-inline-code", token.slice(1, -1)));
    } else if (token.startsWith("**") && token.endsWith("**")) {
      parent.appendChild(el("strong", "", token.slice(2, -2)));
    }
    lastIndex = pattern.lastIndex;
  }
  if (lastIndex < text.length) {
    parent.appendChild(document.createTextNode(text.slice(lastIndex)));
  }
}

export function renderMarkdownText(text) {
  const frag = document.createDocumentFragment();
  const source = String(text || "");
  const fencePattern = /```([^\n`]*)\n([\s\S]*?)```/g;
  let lastIndex = 0;
  let match;
  while ((match = fencePattern.exec(source)) !== null) {
    if (match.index > lastIndex) {
      appendProseBlocks(frag, source.slice(lastIndex, match.index));
    }
    const lang = (match[1] || "code").trim();
    const code = match[2] || "";
    const wrap = el("div", "acp-code-block");
    const hdr = el("div", "acp-code-hdr");
    hdr.appendChild(el("span", "", lang));
    const copyBtn = el("button", "xs-btn", "Copy");
    copyBtn.type = "button";
    copyBtn.addEventListener("click", () => {
      if (navigator.clipboard && navigator.clipboard.writeText) {
        navigator.clipboard.writeText(code).catch(() => {});
      }
      copyBtn.textContent = "Copied";
      setTimeout(() => { copyBtn.textContent = "Copy"; }, 1200);
    });
    hdr.appendChild(copyBtn);
    wrap.appendChild(hdr);
    wrap.appendChild(el("pre", "acp-code-pre", code));
    frag.appendChild(wrap);
    lastIndex = fencePattern.lastIndex;
  }
  if (lastIndex < source.length) {
    appendProseBlocks(frag, source.slice(lastIndex));
  }
  return frag;
}

function appendProseBlocks(frag, chunk) {
  const lines = chunk.split(/\r?\n/);
  let listEl = null;
  let paraLines = [];

  const flushPara = () => {
    if (paraLines.length === 0) return;
    const p = el("p", "acp-md-p");
    paraLines.forEach((line, idx) => {
      if (idx > 0) p.appendChild(document.createElement("br"));
      appendInlineFormatted(p, line);
    });
    frag.appendChild(p);
    paraLines = [];
  };
  const flushList = () => {
    if (listEl) {
      frag.appendChild(listEl);
      listEl = null;
    }
  };

  for (const line of lines) {
    const trimmed = line.trim();
    if (!trimmed) {
      flushPara();
      flushList();
      continue;
    }
    if (/^#{1,4}\s+/.test(trimmed)) {
      flushPara();
      flushList();
      const heading = el("div", "acp-md-h");
      appendInlineFormatted(heading, trimmed.replace(/^#{1,4}\s+/, ""));
      frag.appendChild(heading);
      continue;
    }
    if (/^[-*]\s+/.test(trimmed)) {
      flushPara();
      if (!listEl) listEl = el("ul", "acp-md-list");
      const li = el("li");
      appendInlineFormatted(li, trimmed.replace(/^[-*]\s+/, ""));
      listEl.appendChild(li);
      continue;
    }
    flushList();
    paraLines.push(line);
  }
  flushPara();
  flushList();
}

export function buildUnifiedDiffLines(oldText, newText) {
  const a = String(oldText ?? "").split(/\r?\n/);
  const b = String(newText ?? "").split(/\r?\n/);
  const lines = [];
  let start = 0;
  while (start < a.length && start < b.length && a[start] === b[start]) start += 1;
  let endA = a.length;
  let endB = b.length;
  while (endA > start && endB > start && a[endA - 1] === b[endB - 1]) {
    endA -= 1;
    endB -= 1;
  }
  if (start === a.length && start === b.length) return lines;
  const ctxStart = Math.max(0, start - 2);
  const ctxEndA = Math.min(a.length, endA + 2);
  const ctxEndB = Math.min(b.length, endB + 2);
  lines.push({
    kind: "hunk",
    text: `@@ -${ctxStart + 1},${Math.max(0, ctxEndA - ctxStart)} +${ctxStart + 1},${Math.max(0, ctxEndB - ctxStart)} @@`,
  });
  for (let i = ctxStart; i < start; i += 1) lines.push({ kind: "ctx", text: ` ${a[i]}` });
  for (let i = start; i < endA; i += 1) lines.push({ kind: "del", text: `-${a[i]}` });
  for (let i = start; i < endB; i += 1) lines.push({ kind: "add", text: `+${b[i]}` });
  for (let i = endA; i < ctxEndA; i += 1) lines.push({ kind: "ctx", text: ` ${a[i]}` });
  return lines;
}

export function extractToolDiffs(payload) {
  const content = Array.isArray(payload && payload.content) ? payload.content : [];
  return content.filter((item) => item && item.type === "diff");
}

function extractToolTextOutputs(payload) {
  const content = Array.isArray(payload && payload.content) ? payload.content : [];
  const texts = [];
  for (const item of content) {
    if (!item) continue;
    if (item.type === "content" && item.content && typeof item.content.text === "string") {
      texts.push(item.content.text);
    } else if (item.type === "text" && typeof item.text === "string") {
      texts.push(item.text);
    }
  }
  return texts;
}

export function extractToolPath(payload) {
  if (!payload) return null;
  if (Array.isArray(payload.locations) && payload.locations.length > 0) {
    const loc = payload.locations[0];
    if (loc && typeof loc.path === "string" && loc.path.trim()) return loc.path.trim();
  }
  const diffs = extractToolDiffs(payload);
  if (diffs.length > 0 && typeof diffs[0].path === "string" && diffs[0].path.trim()) {
    return diffs[0].path.trim();
  }
  return null;
}

export function mergeToolPayload(prev, next) {
  const merged = Object.assign({}, prev || {}, next || {});
  if (Array.isArray(next && next.content) && next.content.length > 0) {
    merged.content = next.content;
  } else if (Array.isArray(prev && prev.content)) {
    merged.content = prev.content;
  }
  return merged;
}

export function renderToolCard(payload, onOpenFile) {
  const details = el("details", "acp-card");
  const status = String((payload && payload.status) || "pending");
  if (status === "failed") details.open = true;
  const summary = el("summary");
  const titleWrap = el("span", "acp-card-title");
  const icon = status === "completed" ? "✓" : status === "failed" ? "✕" : "⚙";
  titleWrap.appendChild(el("span", "", icon));
  titleWrap.appendChild(el("span", "", (payload && (payload.title || payload.kind)) || "Tool call"));
  summary.appendChild(titleWrap);

  const meta = el("span", "acp-card-meta");
  const filePath = extractToolPath(payload);
  if (filePath && typeof onOpenFile === "function") {
    const openBtn = el("button", "xs-btn", "Open");
    openBtn.type = "button";
    openBtn.title = `Open ${filePath} in Editor`;
    openBtn.addEventListener("click", (ev) => {
      ev.preventDefault();
      ev.stopPropagation();
      onOpenFile(filePath);
    });
    meta.appendChild(openBtn);
  }
  meta.appendChild(el("span", `acp-tool-status ${status}`, status.replace(/_/g, " ")));
  summary.appendChild(meta);
  details.appendChild(summary);

  const body = el("div", "acp-card-body");
  if (payload && payload.rawInput !== undefined && payload.rawInput !== null) {
    const rawStr = typeof payload.rawInput === "string"
      ? payload.rawInput
      : JSON.stringify(payload.rawInput, null, 2);
    if (rawStr && rawStr !== "{}") {
      body.appendChild(el("pre", "acp-code-pre", rawStr.slice(0, 4000)));
    }
  }
  for (const diff of extractToolDiffs(payload)) {
    const diffWrap = el("div", "acp-diff-wrap");
    const hdr = el("div", "acp-diff-hdr");
    hdr.appendChild(el("span", "", diff.path || "diff"));
    if (diff.path && typeof onOpenFile === "function") {
      const btn = el("button", "xs-btn", "Open in Editor");
      btn.type = "button";
      btn.addEventListener("click", () => onOpenFile(diff.path));
      hdr.appendChild(btn);
    }
    diffWrap.appendChild(hdr);
    const linesWrap = el("div", "acp-diff-lines");
    const diffLines = buildUnifiedDiffLines(diff.oldText, diff.newText);
    for (const ln of diffLines.slice(0, 400)) {
      linesWrap.appendChild(el("div", `acp-diff-line ${ln.kind}`, ln.text));
    }
    if (diffLines.length === 0) {
      linesWrap.appendChild(el("div", "acp-diff-line", "No line changes"));
    }
    diffWrap.appendChild(linesWrap);
    body.appendChild(diffWrap);
  }
  for (const txt of extractToolTextOutputs(payload)) {
    body.appendChild(el("pre", "acp-code-pre", txt.slice(0, 8000)));
  }
  if (!body.hasChildNodes()) {
    body.appendChild(el("div", "acp-thought-body", "No additional output."));
  }
  details.appendChild(body);
  return details;
}

export function renderThoughtCard(text) {
  const details = el("details", "acp-card");
  const summary = el("summary");
  summary.appendChild(el("span", "acp-card-title", "💭 Thought"));
  summary.appendChild(el("span", "acp-card-meta", `${text.length} chars`));
  details.appendChild(summary);
  const body = el("div", "acp-card-body");
  body.appendChild(el("div", "acp-thought-body", text));
  details.appendChild(body);
  return details;
}

export function renderPlanCard(payload) {
  const details = el("details", "acp-card");
  details.open = true;
  const entries = Array.isArray(payload && payload.entries) ? payload.entries : [];
  const summary = el("summary");
  summary.appendChild(el("span", "acp-card-title", "📋 Plan"));
  summary.appendChild(el("span", "acp-card-meta", `${entries.length} steps`));
  details.appendChild(summary);
  const body = el("div", "acp-card-body");
  const list = el("ul", "acp-plan-list");
  for (const entry of entries) {
    const li = el("li", "acp-plan-item");
    const status = String((entry && entry.status) || "pending");
    const mark = status === "completed" ? "✅" : status === "in_progress" ? "🔄" : "⬜";
    li.appendChild(el("span", "", mark));
    li.appendChild(el("span", "", (entry && entry.content) || ""));
    list.appendChild(li);
  }
  body.appendChild(list);
  details.appendChild(body);
  return details;
}

export function renderMessageBubble(role, text, images = []) {
  const cls = role === "user" ? "acp-msg acp-msg-user" : "acp-msg acp-msg-agent";
  const box = el("div", cls);
  const label = el("div", "acp-msg-role", role === "user" ? "You" : "✦ Agent");
  box.appendChild(label);
  if (Array.isArray(images) && images.length > 0) {
    const imgRow = el("div", "acp-msg-images");
    for (const img of images) {
      const imgLabel = (img && img.label) ? img.label : "image";
      imgRow.appendChild(el("span", "acp-msg-img-badge", `🖼 ${imgLabel}`));
    }
    box.appendChild(imgRow);
  }
  if (text) {
    const content = el("div", "acp-msg-body");
    if (role === "user") {
      content.textContent = text;
    } else {
      content.appendChild(renderMarkdownText(text));
    }
    box.appendChild(content);
  }
  return box;
}

export function classifyToolKind(payload) {
  const kind = String((payload && payload.kind) || "").toLowerCase();
  const title = String((payload && payload.title) || "").toLowerCase();
  const probe = `${kind} ${title}`;
  if (/(invoke_subagent|define_subagent|send_message|manage_subagents|subagent|spawn_agent)/.test(probe)) return "subagent";
  if (/(edit|write|patch|replace|create|delete|modify)/.test(probe)) return "edit";
  if (/(read|view|open|cat|stat|list_dir|ls)/.test(probe)) return "read";
  if (/(search|grep|find|glob|rg|locate)/.test(probe)) return "search";
  if (/(bash|shell|exec|command|terminal|run|cmd)/.test(probe)) return "shell";
  return "other";
}

function parseJsonLike(val) {
  if (!val) return null;
  if (typeof val === "object") return val;
  if (typeof val === "string") {
    try {
      const parsed = JSON.parse(val);
      return parsed && typeof parsed === "object" ? parsed : null;
    } catch (_) {
      return null;
    }
  }
  return null;
}

function normalizeLocalLogPath(rawUri) {
  if (typeof rawUri !== "string") return null;
  const trimmed = rawUri.trim();
  if (!trimmed) return null;
  if (trimmed.startsWith("file://")) return trimmed.slice("file://".length);
  return trimmed;
}

export function renderSubagentCard(payload, onOpenFile) {
  const details = el("details", "acp-card acp-subagent-card");
  const status = String((payload && payload.status) || "pending");
  const input = parseJsonLike(payload && payload.rawInput) || {};
  const texts = extractToolTextOutputs(payload);
  let outputObj = parseJsonLike(payload && payload.rawOutput);
  if (!outputObj) {
    for (const txt of texts) {
      const parsed = parseJsonLike(txt);
      if (parsed && (parsed.conversationId || parsed.logAbsoluteUri || parsed.result)) {
        outputObj = parsed;
        break;
      }
    }
  }
  const nestedResult = outputObj && outputObj.result && typeof outputObj.result === "object"
    ? outputObj.result
    : outputObj;
  const role = input.role || input.Role || (payload && (payload.title || payload.kind)) || "Sub-Agent";
  const typeName = input.typeName || input.TypeName || "";
  const model = input.model || input.Model || "";
  const prompt = input.prompt || input.Prompt || input.message || input.Message || "";
  const conversationId = (nestedResult && nestedResult.conversationId) || (outputObj && outputObj.conversationId) || "";
  const rawLogUri = (nestedResult && nestedResult.logAbsoluteUri) || (outputObj && outputObj.logAbsoluteUri) || "";
  const logPath = normalizeLocalLogPath(rawLogUri);
  const isRunning = status === "pending" || status === "in_progress" || Boolean(outputObj && outputObj.running === true);
  const badgeStatus = status === "failed" ? "failed" : isRunning ? "running" : "completed";
  if (status === "failed") details.open = true;

  const summary = el("summary");
  const titleWrap = el("span", "acp-card-title acp-subagent-title");
  titleWrap.appendChild(el("span", "acp-subagent-role-badge", `🤖 ${role}`));
  if (typeName) titleWrap.appendChild(el("span", "acp-subagent-meta-badge", typeName));
  if (model) titleWrap.appendChild(el("span", "acp-subagent-meta-badge", model));
  summary.appendChild(titleWrap);

  const meta = el("span", "acp-card-meta");
  if (logPath && typeof onOpenFile === "function") {
    const inspectBtn = el("button", "xs-btn", "Inspect Log");
    inspectBtn.type = "button";
    inspectBtn.title = `Open ${logPath} in Editor`;
    inspectBtn.addEventListener("click", (ev) => {
      ev.preventDefault();
      ev.stopPropagation();
      onOpenFile(logPath);
    });
    meta.appendChild(inspectBtn);
  }
  meta.appendChild(el("span", `acp-tool-status ${badgeStatus === "running" ? "in_progress" : badgeStatus}`, badgeStatus));
  summary.appendChild(meta);
  details.appendChild(summary);

  const body = el("div", "acp-card-body");
  if (conversationId) {
    body.appendChild(el("div", "acp-subagent-conv-id", `Conversation: ${conversationId}`));
  }
  if (prompt) {
    body.appendChild(el("pre", "acp-code-pre", String(prompt).slice(0, 1200)));
  }
  if (logPath) {
    body.appendChild(el("div", "acp-subagent-log-path", logPath));
  }
  for (const txt of texts) {
    body.appendChild(el("pre", "acp-code-pre", txt.slice(0, 4000)));
  }
  if (!body.hasChildNodes()) {
    body.appendChild(el("div", "acp-thought-body", "No additional sub-agent details."));
  }
  details.appendChild(body);
  return details;
}

export function createTurnBlock(turnNumber, label, statusText, isActive) {
  const section = el("section", isActive ? "acp-turn-block active" : "acp-turn-block");
  section.dataset.turnIndex = String(turnNumber);
  const hdr = el("div", "acp-turn-hdr");
  const title = el("span", "acp-turn-title", label);
  hdr.appendChild(title);
  if (statusText) {
    hdr.appendChild(el("span", "acp-turn-status", statusText));
  }
  section.appendChild(hdr);
  const body = el("div", "acp-turn-body");
  section.appendChild(body);
  return { section, body };
}

export function createToolBurstStrip(entries, burstKey, savedOpen, getSavedOpen, onToggle, onOpenFile) {
  const details = el("details", "acp-burst");
  details.dataset.cardKey = burstKey;
  const counts = { subagent: 0, read: 0, edit: 0, shell: 0, search: 0, other: 0 };
  const filePaths = [];
  const seenFiles = new Set();
  let thoughtCount = 0;
  let hasFailure = false;
  for (const entry of entries) {
    if (entry.kind === "thought") {
      thoughtCount += 1;
      continue;
    }
    const p = entry.payload || {};
    if (String(p.status || "") === "failed") hasFailure = true;
    const cat = classifyToolKind(p);
    counts[cat] += 1;
    const fp = extractToolPath(p);
    if (fp && !seenFiles.has(fp)) {
      seenFiles.add(fp);
      filePaths.push(fp);
    }
  }
  if (savedOpen !== undefined) details.open = savedOpen;
  else if (hasFailure) details.open = true;

  const summary = el("summary", hasFailure ? "acp-burst-summary has-failure" : "acp-burst-summary");
  const left = el("span", "acp-burst-left");
  left.appendChild(el("span", "acp-burst-icon", hasFailure ? "⚠" : "⚡"));
  const parts = [];
  if (thoughtCount > 0) parts.push(`${thoughtCount} thought`);
  for (const key of ["subagent", "read", "edit", "search", "shell", "other"]) {
    if (counts[key] > 0) parts.push(`${counts[key]} ${key}`);
  }
  left.appendChild(el("span", "acp-burst-counts", parts.join(" · ") || `${entries.length} steps`));
  summary.appendChild(left);

  if (filePaths.length > 0) {
    const filesWrap = el("span", "acp-burst-files");
    for (const fp of filePaths.slice(0, 4)) {
      const base = fp.split("/").pop() || fp;
      const pill = el("button", "acp-file-pill", base);
      pill.type = "button";
      pill.title = fp;
      pill.addEventListener("click", (ev) => {
        ev.preventDefault();
        ev.stopPropagation();
        if (typeof onOpenFile === "function") onOpenFile(fp);
      });
      filesWrap.appendChild(pill);
    }
    if (filePaths.length > 4) {
      filesWrap.appendChild(el("span", "acp-burst-more", `+${filePaths.length - 4}`));
    }
    summary.appendChild(filesWrap);
  }
  details.appendChild(summary);

  const body = el("div", "acp-burst-body");
  entries.forEach((entry, idx) => {
    if (entry.kind === "thought") {
      const card = renderThoughtCard(entry.text || "");
      const key = `thought:${entry.seq ?? `${burstKey}:${idx}`}`;
      card.dataset.cardKey = key;
      const innerSaved = typeof getSavedOpen === "function" ? getSavedOpen(key) : undefined;
      if (innerSaved !== undefined) card.open = innerSaved;
      if (typeof onToggle === "function") {
        card.addEventListener("toggle", () => onToggle(key, card.open));
      }
      body.appendChild(card);
    } else if (entry.kind === "tool") {
      const card = classifyToolKind(entry.payload) === "subagent"
        ? renderSubagentCard(entry.payload, onOpenFile)
        : renderToolCard(entry.payload, onOpenFile);
      const key = `tool:${entry.toolCallId || entry.seq || `${burstKey}:${idx}`}`;
      card.dataset.cardKey = key;
      const innerSaved = typeof getSavedOpen === "function" ? getSavedOpen(key) : undefined;
      if (innerSaved !== undefined) card.open = innerSaved;
      if (typeof onToggle === "function") {
        card.addEventListener("toggle", () => onToggle(key, card.open));
      }
      body.appendChild(card);
    }
  });
  details.appendChild(body);
  if (typeof onToggle === "function") {
    details.addEventListener("toggle", () => onToggle(burstKey, details.open));
  }
  return details;
}

export function renderEphemeralPlanStrip(payload) {
  const entries = Array.isArray(payload && payload.entries) ? payload.entries : [];
  if (entries.length === 0) return null;
  const doneCount = entries.filter((e) => e && e.status === "completed").length;
  const inProg = entries.find((e) => e && e.status === "in_progress");
  const details = el("details", "acp-plan-strip-details");
  const summary = el("summary", "acp-plan-strip-summary");
  summary.appendChild(el("span", "acp-plan-strip-badge", `Plan ${doneCount}/${entries.length}`));
  const label = inProg && inProg.content ? String(inProg.content) : (entries[0] && entries[0].content ? String(entries[0].content) : "");
  if (label) {
    summary.appendChild(el("span", "acp-plan-strip-current", label));
  }
  details.appendChild(summary);
  const list = el("ul", "acp-plan-list acp-plan-strip-list");
  for (const entry of entries) {
    const li = el("li", "acp-plan-item");
    const status = String((entry && entry.status) || "pending");
    const mark = status === "completed" ? "✅" : status === "in_progress" ? "🔄" : "⬜";
    li.appendChild(el("span", "", mark));
    li.appendChild(el("span", "", (entry && entry.content) || ""));
    list.appendChild(li);
  }
  details.appendChild(list);
  return details;
}

export function renderSystemNote(text, isError, isDivider = false) {
  const cls = isDivider ? "acp-sys-note divider" : isError ? "acp-sys-note error" : "acp-sys-note";
  return el("div", cls, text);
}

export function transcriptEntriesToMarkdown(title, entries) {
  const lines = [`# ${title || "ACP Session Transcript"}`, ""];
  const merged = [];
  const toolIdxById = new Map();
  for (const entry of entries || []) {
    const kind = entry.kind || "";
    const p = entry.payload || {};
    if (kind === "tool_call" || kind === "tool_call_update") {
      const toolId = p.toolCallId || p.id || null;
      if (toolId && toolIdxById.has(toolId)) {
        const idx = toolIdxById.get(toolId);
        merged[idx].payload = mergeToolPayload(merged[idx].payload, p);
      } else {
        if (toolId) toolIdxById.set(toolId, merged.length);
        merged.push({ kind: "tool_call", payload: p });
      }
      continue;
    }
    if (kind === "user_message_chunk") {
      const prev = merged[merged.length - 1];
      const text = extractChunkText(p);
      if (prev && prev.kind === "user_message_chunk") {
        prev.text += text;
      } else {
        merged.push({ kind: "user_message_chunk", text, payload: p });
      }
      continue;
    }
    merged.push({ kind, payload: p });
  }
  for (const entry of merged) {
    const kind = entry.kind || "";
    const p = entry.payload || {};
    if (kind === "user_message") {
      const imgs = Array.isArray(p.images) ? p.images : [];
      const imgLines = imgs.map((img) => `[Image: ${(img && img.label) || "image"}]`);
      const bodyText = extractChunkText(p);
      lines.push("## User", "");
      if (imgLines.length > 0) lines.push(imgLines.join(" "));
      if (bodyText) lines.push(bodyText);
      lines.push("");
    } else if (kind === "user_message_chunk") {
      lines.push("## User", "", entry.text || extractChunkText(p), "");
    } else if (kind === "agent_message_chunk") {
      lines.push("## Agent", "", extractChunkText(p), "");
    } else if (kind === "agent_thought_chunk") {
      lines.push("> Thought: " + extractChunkText(p).replace(/\n/g, "\n> "), "");
    } else if (kind === "tool_call") {
      lines.push(`### Tool: ${p.title || p.kind || "call"} (${p.status || "pending"})`, "");
    } else if (kind === "turn_end" || kind === "turn_completed") {
      lines.push(`_Turn completed (${p.stopReason || "end_turn"})_`, "");
    } else if (kind === "session_exited" || kind === "closed") {
      const reason = p.reason || (p.exitCode !== undefined ? `exit ${p.exitCode}` : p.clean === true ? "clean exit" : "exited");
      lines.push(`_Session ended (${reason})_`, "");
    } else if (kind === "error") {
      lines.push(`**Error:** ${p.message || "unknown error"}`, "");
    } else if (kind === "system_note") {
      lines.push("---", "", `_${p.text || ""}_`, "");
    }
  }
  return lines.join("\n");
}
