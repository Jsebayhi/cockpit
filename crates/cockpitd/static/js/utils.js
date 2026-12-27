// Pure leaf utilities shared across UI modules (zero upstream dependencies).

export const DEFAULT_NOTIFY_ON = ["needs_input", "idle"];

export function escapeHtml(str) {
  return String(str ?? "")
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;")
    .replaceAll("'", "&#39;");
}

export function splitTokens(raw) {
  return (raw || "").trim().split(/\s+/).filter(Boolean);
}

export function joinTokens(arr) {
  return (arr || []).join(" ");
}

export function splitLines(raw) {
  return (raw || "").split(/[\r\n,]+/).map((s) => s.trim()).filter(Boolean);
}

export function joinLines(arr) {
  return (arr || []).join("\n");
}
