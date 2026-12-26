import { store } from "./state.js";
import { api, getActiveWorkspace } from "./api.js";
import { langFromPath, openFileInSession } from "./editor.js";
import { isImagePath, isPdfPath, isSketchPath, isSvgPath, mediaRawUrl, reloadTree } from "./files.js";
import { fetchMediaMetadata, renderMediaViewer } from "./media-viewer.js";
import { updateMobileChrome } from "./mobile.js";
import { renderMarkdownIntoIframe, updateDirtyIndicator, updateScrollSyncButton } from "./split-markdown.js";
import { sendPathToTerminal } from "./terminal.js";
import { closeActiveWebTabStream } from "./web-tabs.js";

// --- Native Architect Sketchpad (Graphics Tablet Free Draw + Box/Tube/Oval/Arrow/Text + Image Annotator) ---

export function destroyActiveSketch() {
  if (store.activeSketchCtx && store.activeSketchCtx.destroy) {
    store.activeSketchCtx.destroy();
  }
  store.activeSketchCtx = null;
}

export async function createNewSketch() {
  const wsObj = getActiveWorkspace();
  if (!wsObj) { alert("Select or add a workspace first."); return; }
  const d = new Date();
  const pad = (n) => String(n).padStart(2, "0");
  const stamp = `${d.getFullYear()}${pad(d.getMonth() + 1)}${pad(d.getDate())}-${pad(d.getHours())}${pad(d.getMinutes())}${pad(d.getSeconds())}`;
  let relPath = `sketches/sketch-${stamp}.sketch.json`;
  if ((wsObj.extra_roots || []).length > 0) {
    const firstSlug = (wsObj.root_path || "").split("/").filter(Boolean).pop() || "root";
    relPath = `${firstSlug}/${relPath}`;
  }
  const initialDoc = JSON.stringify({ version: 1, paper: "dark", elements: [] }, null, 2);
  try {
    await api(`/api/v1/workspaces/${wsObj.id}/fs/file`, {
      method: "POST",
      body: JSON.stringify({ path: relPath, content: initialDoc }),
    });
    await reloadTree();
    await openFileInSession(wsObj.id, relPath, relPath.split("/").pop());
  } catch (e) {
    alert("Failed to create sketch: " + e.message);
  }
}

export function openImageInSketchpad(fileState) {
  if (!fileState || !fileState.wsId || !fileState.path) return;
  const mv = document.getElementById("media-viewer");
  if (mv) { mv.style.display = "none"; mv.innerHTML = ""; }
  const sv = document.getElementById("sketch-viewer");
  if (!sv) return;
  const basePngPath = fileState.path.replace(/\.[^/.]+$/, "") + "-annotated.png";
  mountArchitectSketchpad(sv, {
    mode: "annotate",
    wsId: fileState.wsId,
    pngPath: basePngPath,
    bgImageUrl: mediaRawUrl(fileState.wsId, fileState.path, fileState.etag),
    initialDoc: { version: 1, paper: "dark", elements: [] },
    onExitAnnotate: () => {
      destroyActiveSketch();
      sv.style.display = "none";
      sv.innerHTML = "";
      applyOpenFileToEditor();
    },
  });
}

export function mountArchitectSketchpad(container, opts) {
  if (!opts.isolated) {
    destroyActiveSketch();
  }
  container.innerHTML = "";
  container.style.display = "flex";

  const validVb = opts.initialDoc && opts.initialDoc.viewBox && opts.initialDoc.viewBox.w > 10 && opts.initialDoc.viewBox.h > 10
    ? { w: Number(opts.initialDoc.viewBox.w), h: Number(opts.initialDoc.viewBox.h) }
    : null;

  const doc = opts.initialDoc && Array.isArray(opts.initialDoc.elements)
    ? { version: 1, paper: opts.initialDoc.paper === "light" ? "light" : "dark", viewBox: validVb, elements: JSON.parse(JSON.stringify(opts.initialDoc.elements)) }
    : { version: 1, paper: "dark", viewBox: validVb, elements: [] };

  const state = {
    tool: "pen",
    color: doc.paper === "light" ? "#1f2328" : "#e6edf3",
    strokeWidth: 2.5,
    paper: doc.paper,
    viewBox: doc.viewBox,
    elements: doc.elements,
    selectedIdx: -1,
    history: [JSON.stringify(doc.elements)],
    historyPos: 0,
    dirty: false,
    readOnly: Boolean(opts.readOnly),
    bgImg: null,
    bgLoaded: false,
    opts,
  };

  const pushHistory = () => {
    const snap = JSON.stringify(state.elements);
    if (state.history[state.historyPos] === snap) return;
    state.history = state.history.slice(0, state.historyPos + 1);
    state.history.push(snap);
    if (state.history.length > 60) state.history.shift();
    state.historyPos = state.history.length - 1;
    state.dirty = true;
    updateSaveLabel();
    if (opts.onChange) opts.onChange(state);
  };

  const tb = document.createElement("div");
  tb.className = "sketch-toolbar";
  if (opts.hideToolbar) tb.style.display = "none";

  const tools = [
    ["select", "↖", "Select / Move (Del removes)"],
    ["pen", "✏️", "Free Draw (graphics tablet pen pressure)"],
    ["box", "▭", "Box (Rectangle)"],
    ["tube", "🛢️", "Tube (Cylinder / DB / Queue)"],
    ["oval", "◯", "Oval / Circle (hold Shift for circle)"],
    ["arrow", "➜", "Arrow"],
    ["text", "T", "Text Label (or double-click shape)"],
    ["erase", "⌫", "Erase element"],
  ];
  const toolBtns = {};
  const setTool = (t) => {
    state.tool = t;
    if (t !== "select") state.selectedIdx = -1;
    Object.entries(toolBtns).forEach(([k, b]) => b.classList.toggle("active", k === t));
    canvas.className = `sketch-canvas tool-${t}`;
    redraw();
  };
  for (const [id, icon, title] of tools) {
    const b = document.createElement("button");
    b.type = "button";
    b.className = "xs-btn" + (id === state.tool ? " active" : "");
    b.dataset.sketchTool = id;
    b.textContent = icon;
    b.title = title;
    b.onclick = () => setTool(id);
    toolBtns[id] = b;
    tb.appendChild(b);
  }

  const sep1 = document.createElement("span"); sep1.className = "sketch-sep"; tb.appendChild(sep1);

  const palette = ["#e6edf3", "#58a6ff", "#f85149", "#d29922", "#3fb950"];
  const colorBtns = [];
  const updatePaletteColors = () => {
    const primary = state.paper === "light" ? "#1f2328" : "#e6edf3";
    palette[0] = primary;
    if (colorBtns[0]) {
      colorBtns[0].style.background = primary;
      colorBtns[0].dataset.color = primary;
    }
    if (state.color === "#e6edf3" || state.color === "#1f2328") state.color = primary;
    colorBtns.forEach((cb) => cb.classList.toggle("active", cb.dataset.color === state.color));
  };
  palette.forEach((col, i) => {
    const cb = document.createElement("button");
    cb.type = "button";
    cb.className = "sketch-color-btn" + (i === 0 ? " active" : "");
    cb.style.background = col;
    cb.dataset.color = col;
    cb.title = "Stroke color";
    cb.onclick = () => {
      state.color = cb.dataset.color;
      colorBtns.forEach((x) => x.classList.toggle("active", x === cb));
    };
    colorBtns.push(cb);
    tb.appendChild(cb);
  });
  updatePaletteColors();

  const sep2 = document.createElement("span"); sep2.className = "sketch-sep"; tb.appendChild(sep2);

  const widths = [["S", 1.8], ["M", 2.8], ["L", 5.0]];
  const wBtns = [];
  for (const [lbl, w] of widths) {
    const wb = document.createElement("button");
    wb.type = "button";
    wb.className = "xs-btn" + (lbl === "M" ? " active" : "");
    wb.textContent = lbl;
    wb.title = `Stroke width ${lbl}`;
    wb.onclick = () => {
      state.strokeWidth = w;
      wBtns.forEach((x) => x.classList.toggle("active", x === wb));
    };
    wBtns.push(wb);
    tb.appendChild(wb);
  }

  const sep3 = document.createElement("span"); sep3.className = "sketch-sep"; tb.appendChild(sep3);

  const btnUndo = document.createElement("button");
  btnUndo.type = "button"; btnUndo.className = "xs-btn"; btnUndo.textContent = "↩"; btnUndo.title = "Undo";
  const btnRedo = document.createElement("button");
  btnRedo.type = "button"; btnRedo.className = "xs-btn"; btnRedo.textContent = "↪"; btnRedo.title = "Redo";
  const btnPaper = document.createElement("button");
  btnPaper.type = "button"; btnPaper.className = "xs-btn"; btnPaper.textContent = "🌗"; btnPaper.title = "Toggle Dark / Light canvas";
  const btnClear = document.createElement("button");
  btnClear.type = "button"; btnClear.className = "xs-btn"; btnClear.textContent = "🗑️"; btnClear.title = "Clear canvas";
  const btnSave = document.createElement("button");
  btnSave.type = "button"; btnSave.className = "xs-btn primary"; btnSave.dataset.sketchSave = "1"; btnSave.textContent = "💾 Save";
  const btnSaveTerm = document.createElement("button");
  btnSaveTerm.type = "button"; btnSaveTerm.className = "xs-btn"; btnSaveTerm.dataset.sketchSend = "1"; btnSaveTerm.textContent = "📤 Save & To Term";
  btnSaveTerm.title = "Save PNG and paste its path into the active terminal";

  tb.append(btnUndo, btnRedo, btnPaper, btnClear, btnSave, btnSaveTerm);
  if (opts.onExitAnnotate) {
    const btnBack = document.createElement("button");
    btnBack.type = "button"; btnBack.className = "xs-btn"; btnBack.textContent = "✕ Done";
    btnBack.onclick = () => opts.onExitAnnotate();
    tb.appendChild(btnBack);
  }

  const wrap = document.createElement("div");
  wrap.className = "sketch-canvas-wrap" + (state.paper === "light" ? " paper-light" : "");
  const canvas = document.createElement("canvas");
  canvas.className = "sketch-canvas tool-pen";
  wrap.appendChild(canvas);
  container.append(tb, wrap);

  const ctx = canvas.getContext("2d");
  let dpr = Math.min(window.devicePixelRatio || 1, 2);

  const updateSaveLabel = () => {
    btnSave.textContent = state.dirty ? "💾 Save ●" : "💾 Saved";
  };
  updateSaveLabel();

  const resizeCanvas = () => {
    const rect = wrap.getBoundingClientRect();
    if (rect.width < 10 || rect.height < 10) return;
    if (!state.viewBox) {
      state.viewBox = { w: Math.round(rect.width), h: Math.round(rect.height) };
    }
    dpr = Math.min(window.devicePixelRatio || 1, 2);
    canvas.width = Math.round(rect.width * dpr);
    canvas.height = Math.round(rect.height * dpr);
    redraw();
  };

  const drawElement = (g, el, isSelected) => {
    g.save();
    g.strokeStyle = el.color || "#e6edf3";
    g.fillStyle = el.color || "#e6edf3";
    g.lineWidth = el.width || 2.5;
    g.lineCap = "round";
    g.lineJoin = "round";

    if (el.type === "pen" && Array.isArray(el.points) && el.points.length > 0) {
      const pts = el.points;
      if (pts.length === 1) {
        g.beginPath();
        g.arc(pts[0][0], pts[0][1], (el.width || 2.5) * 0.5, 0, Math.PI * 2);
        g.fill();
      } else {
        for (let i = 1; i < pts.length; i++) {
          const prev = pts[i - 1];
          const curr = pts[i];
          const p = curr[2] != null ? curr[2] : 0.5;
          g.lineWidth = Math.max(1, (el.width || 2.5) * (0.55 + p * 1.15));
          g.beginPath();
          g.moveTo(prev[0], prev[1]);
          g.lineTo(curr[0], curr[1]);
          g.stroke();
        }
      }
    } else if (el.type === "box") {
      const x = Math.min(el.x, el.x + el.w), y = Math.min(el.y, el.y + el.h);
      const w = Math.abs(el.w), h = Math.abs(el.h);
      const r = Math.min(8, w / 4, h / 4);
      g.beginPath();
      g.moveTo(x + r, y);
      g.arcTo(x + w, y, x + w, y + h, r);
      g.arcTo(x + w, y + h, x, y + h, r);
      g.arcTo(x, y + h, x, y, r);
      g.arcTo(x, y, x + w, y, r);
      g.closePath();
      g.stroke();
      if (el.label) drawCenteredLabel(g, el.label, x + w / 2, y + h / 2, el.color);
    } else if (el.type === "tube") {
      const x = Math.min(el.x, el.x + el.w), y = Math.min(el.y, el.y + el.h);
      const w = Math.abs(el.w), h = Math.abs(el.h);
      const rx = w / 2;
      const ry = Math.min(Math.max(8, h * 0.16), h / 3, 28);
      const cx = x + rx;
      // Top ellipse
      g.beginPath();
      g.ellipse(cx, y + ry, Math.max(1, rx), Math.max(1, ry), 0, 0, Math.PI * 2);
      g.stroke();
      // Vertical walls
      g.beginPath();
      g.moveTo(x, y + ry);
      g.lineTo(x, y + h - ry);
      g.moveTo(x + w, y + ry);
      g.lineTo(x + w, y + h - ry);
      g.stroke();
      // Bottom front arc
      g.beginPath();
      g.ellipse(cx, y + h - ry, Math.max(1, rx), Math.max(1, ry), 0, 0, Math.PI);
      g.stroke();
      if (el.label) drawCenteredLabel(g, el.label, cx, y + h / 2 + ry * 0.2, el.color);
    } else if (el.type === "oval") {
      const x = Math.min(el.x, el.x + el.w), y = Math.min(el.y, el.y + el.h);
      const w = Math.abs(el.w), h = Math.abs(el.h);
      g.beginPath();
      g.ellipse(x + w / 2, y + h / 2, Math.max(1, w / 2), Math.max(1, h / 2), 0, 0, Math.PI * 2);
      g.stroke();
      if (el.label) drawCenteredLabel(g, el.label, x + w / 2, y + h / 2, el.color);
    } else if (el.type === "arrow") {
      const { x1, y1, x2, y2 } = el;
      g.beginPath();
      g.moveTo(x1, y1);
      g.lineTo(x2, y2);
      g.stroke();
      const ang = Math.atan2(y2 - y1, x2 - x1);
      const headLen = Math.max(10, (el.width || 2.5) * 4.2);
      g.beginPath();
      g.moveTo(x2, y2);
      g.lineTo(x2 - headLen * Math.cos(ang - Math.PI / 6), y2 - headLen * Math.sin(ang - Math.PI / 6));
      g.moveTo(x2, y2);
      g.lineTo(x2 - headLen * Math.cos(ang + Math.PI / 6), y2 - headLen * Math.sin(ang + Math.PI / 6));
      g.stroke();
    } else if (el.type === "text" && el.text) {
      g.font = `600 15px -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif`;
      g.textBaseline = "top";
      g.fillText(el.text, el.x, el.y);
    }

    if (isSelected) {
      const b = elementBounds(el);
      if (b) {
        g.strokeStyle = "#58a6ff";
        g.lineWidth = 1.25;
        g.setLineDash([4, 3]);
        g.strokeRect(b.x - 4, b.y - 4, b.w + 8, b.h + 8);
      }
    }
    g.restore();
  };

  const drawCenteredLabel = (g, text, cx, cy, color) => {
    g.save();
    g.fillStyle = color || "#e6edf3";
    g.font = `600 14px -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif`;
    g.textAlign = "center";
    g.textBaseline = "middle";
    g.fillText(text, cx, cy);
    g.restore();
  };

  const elementBounds = (el) => {
    if (el.type === "box" || el.type === "tube" || el.type === "oval") {
      return { x: Math.min(el.x, el.x + el.w), y: Math.min(el.y, el.y + el.h), w: Math.abs(el.w), h: Math.abs(el.h) };
    }
    if (el.type === "arrow") {
      const x = Math.min(el.x1, el.x2), y = Math.min(el.y1, el.y2);
      return { x, y, w: Math.max(12, Math.abs(el.x2 - el.x1)), h: Math.max(12, Math.abs(el.y2 - el.y1)) };
    }
    if (el.type === "text") {
      return { x: el.x, y: el.y, w: Math.max(24, (el.text || "").length * 9), h: 20 };
    }
    if (el.type === "pen" && el.points && el.points.length) {
      let minX = Infinity, minY = Infinity, maxX = -Infinity, maxY = -Infinity;
      for (const pt of el.points) {
        if (pt[0] < minX) minX = pt[0];
        if (pt[1] < minY) minY = pt[1];
        if (pt[0] > maxX) maxX = pt[0];
        if (pt[1] > maxY) maxY = pt[1];
      }
      return { x: minX, y: minY, w: Math.max(10, maxX - minX), h: Math.max(10, maxY - minY) };
    }
    return null;
  };

  const hitTest = (px, py) => {
    for (let i = state.elements.length - 1; i >= 0; i--) {
      const b = elementBounds(state.elements[i]);
      if (b && px >= b.x - 8 && px <= b.x + b.w + 8 && py >= b.y - 8 && py <= b.y + b.h + 8) {
        return i;
      }
    }
    return -1;
  };

  const moveElement = (el, dx, dy) => {
    if (el.type === "box" || el.type === "tube" || el.type === "oval" || el.type === "text") {
      el.x += dx; el.y += dy;
    } else if (el.type === "arrow") {
      el.x1 += dx; el.y1 += dy; el.x2 += dx; el.y2 += dy;
    } else if (el.type === "pen" && el.points) {
      for (const pt of el.points) { pt[0] += dx; pt[1] += dy; }
    }
  };

  const computeViewTransform = (widthCss, heightCss) => {
    const vb = state.viewBox;
    if (!vb || vb.w <= 0 || vb.h <= 0) {
      return { scale: 1, ox: 0, oy: 0 };
    }
    const scale = Math.min(widthCss / vb.w, heightCss / vb.h);
    const ox = (widthCss - vb.w * scale) / 2;
    const oy = (heightCss - vb.h * scale) / 2;
    return { scale, ox, oy };
  };

  const renderScene = (g, widthCss, heightCss, showSelection) => {
    g.fillStyle = state.paper === "light" ? "#ffffff" : "#0d1117";
    g.fillRect(0, 0, widthCss, heightCss);
    if (state.bgImg && state.bgLoaded) {
      const scale = Math.min(widthCss / state.bgImg.naturalWidth, heightCss / state.bgImg.naturalHeight, 1);
      const dw = state.bgImg.naturalWidth * scale;
      const dh = state.bgImg.naturalHeight * scale;
      g.drawImage(state.bgImg, (widthCss - dw) / 2, (heightCss - dh) / 2, dw, dh);
    }
    const { scale, ox, oy } = computeViewTransform(widthCss, heightCss);
    g.save();
    g.translate(ox, oy);
    g.scale(scale, scale);
    state.elements.forEach((el, idx) => drawElement(g, el, showSelection && idx === state.selectedIdx));
    if (draftEl) drawElement(g, draftEl, false);
    g.restore();
  };

  let draftEl = null;
  let dragState = null;

  const redraw = () => {
    if (!ctx || canvas.width === 0 || canvas.height === 0) return;
    ctx.save();
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    renderScene(ctx, canvas.width / dpr, canvas.height / dpr, true);
    ctx.restore();
  };

  const canvasCoords = (ev) => {
    const rect = canvas.getBoundingClientRect();
    const { scale, ox, oy } = computeViewTransform(rect.width, rect.height);
    return {
      x: (ev.clientX - rect.left - ox) / (scale || 1),
      y: (ev.clientY - rect.top - oy) / (scale || 1),
    };
  };

  const openInlineTextInput = (x, y, initialVal, onCommit) => {
    wrap.querySelectorAll(".sketch-text-input").forEach((n) => n.remove());
    const inp = document.createElement("input");
    inp.className = "sketch-text-input";
    inp.value = initialVal || "";
    inp.placeholder = "Label…";
    const { scale, ox, oy } = computeViewTransform(wrap.clientWidth, wrap.clientHeight);
    const cssX = ox + x * scale;
    const cssY = oy + y * scale;
    inp.style.left = `${Math.max(4, Math.min(cssX, wrap.clientWidth - 140))}px`;
    inp.style.top = `${Math.max(4, Math.min(cssY, wrap.clientHeight - 36))}px`;
    let committed = false;
    const finish = (save) => {
      if (committed) return;
      committed = true;
      const val = inp.value.trim();
      inp.remove();
      if (save) onCommit(val);
    };
    inp.onkeydown = (e) => {
      e.stopPropagation();
      if (e.key === "Enter") finish(true);
      else if (e.key === "Escape") finish(false);
    };
    inp.onblur = () => finish(true);
    wrap.appendChild(inp);
    inp.focus();
  };

  canvas.addEventListener("dblclick", (ev) => {
    if (state.readOnly) return;
    const { x, y } = canvasCoords(ev);
    const idx = hitTest(x, y);
    if (idx >= 0) {
      const el = state.elements[idx];
      if (el.type === "box" || el.type === "tube" || el.type === "oval") {
        openInlineTextInput(x, y, el.label || "", (val) => {
          el.label = val;
          pushHistory();
          redraw();
        });
      } else if (el.type === "text") {
        openInlineTextInput(el.x, el.y, el.text || "", (val) => {
          if (val) el.text = val;
          else state.elements.splice(idx, 1);
          pushHistory();
          redraw();
        });
      }
    }
  });

  canvas.addEventListener("pointerdown", (ev) => {
    if (state.readOnly) return;
    if (ev.button !== 0 && ev.pointerType === "mouse") return;
    if (dragState) return;
    const { x, y } = canvasCoords(ev);
    if (state.tool === "text") {
      ev.preventDefault();
      openInlineTextInput(x, y, "", (val) => {
        if (!val) return;
        state.elements.push({ type: "text", x, y, text: val, color: state.color, width: state.strokeWidth });
        pushHistory();
        redraw();
      });
      return;
    }
    if (state.tool === "erase") {
      const idx = hitTest(x, y);
      if (idx >= 0) {
        state.elements.splice(idx, 1);
        state.selectedIdx = -1;
        pushHistory();
        redraw();
      }
      dragState = { mode: "erase", pointerId: ev.pointerId };
      canvas.setPointerCapture(ev.pointerId);
      return;
    }
    if (state.tool === "select") {
      const idx = hitTest(x, y);
      state.selectedIdx = idx;
      if (idx >= 0) {
        dragState = { mode: "move", pointerId: ev.pointerId, idx, lastX: x, lastY: y, moved: false };
        canvas.setPointerCapture(ev.pointerId);
      }
      redraw();
      return;
    }
    const pressure = ev.pointerType === "pen" ? (ev.pressure || 0.5) : 0.5;
    if (state.tool === "pen") {
      draftEl = { type: "pen", color: state.color, width: state.strokeWidth, points: [[x, y, pressure]] };
    } else if (state.tool === "box" || state.tool === "tube" || state.tool === "oval") {
      draftEl = { type: state.tool, x, y, w: 0, h: 0, color: state.color, width: state.strokeWidth, label: "" };
    } else if (state.tool === "arrow") {
      draftEl = { type: "arrow", x1: x, y1: y, x2: x, y2: y, color: state.color, width: state.strokeWidth };
    }
    dragState = { mode: "draw", pointerId: ev.pointerId, startX: x, startY: y };
    canvas.setPointerCapture(ev.pointerId);
    redraw();
  });

  canvas.addEventListener("pointermove", (ev) => {
    if (!dragState || ev.pointerId !== dragState.pointerId) return;
    const { x, y } = canvasCoords(ev);
    if (dragState.mode === "erase") {
      const idx = hitTest(x, y);
      if (idx >= 0) {
        state.elements.splice(idx, 1);
        pushHistory();
        redraw();
      }
      return;
    }
    if (dragState.mode === "move") {
      const dx = x - dragState.lastX, dy = y - dragState.lastY;
      if (Math.abs(dx) > 0 || Math.abs(dy) > 0) {
        moveElement(state.elements[dragState.idx], dx, dy);
        dragState.lastX = x; dragState.lastY = y; dragState.moved = true;
        redraw();
      }
      return;
    }
    if (dragState.mode === "draw" && draftEl) {
      if (draftEl.type === "pen") {
        const pressure = ev.pointerType === "pen" ? (ev.pressure || 0.5) : 0.5;
        draftEl.points.push([x, y, pressure]);
      } else if (draftEl.type === "arrow") {
        draftEl.x2 = x; draftEl.y2 = y;
      } else {
        let w = x - dragState.startX;
        let h = y - dragState.startY;
        if (ev.shiftKey && (draftEl.type === "oval" || draftEl.type === "box")) {
          const side = Math.max(Math.abs(w), Math.abs(h));
          w = Math.sign(w || 1) * side;
          h = Math.sign(h || 1) * side;
        }
        draftEl.w = w; draftEl.h = h;
      }
      redraw();
    }
  });

  const finishPointer = (ev) => {
    if (!dragState || ev.pointerId !== dragState.pointerId) return;
    try { canvas.releasePointerCapture(ev.pointerId); } catch (_) {}
    if (dragState.mode === "move" && dragState.moved) {
      pushHistory();
    } else if (dragState.mode === "draw" && draftEl) {
      const valid = draftEl.type === "pen"
        ? draftEl.points.length >= 1
        : draftEl.type === "arrow"
          ? Math.hypot(draftEl.x2 - draftEl.x1, draftEl.y2 - draftEl.y1) >= 4
          : (Math.abs(draftEl.w) >= 4 || Math.abs(draftEl.h) >= 4);
      if (valid) {
        state.elements.push(draftEl);
        pushHistory();
      }
      draftEl = null;
    }
    dragState = null;
    redraw();
  };
  canvas.addEventListener("pointerup", finishPointer);
  canvas.addEventListener("pointercancel", finishPointer);

  btnUndo.onclick = () => {
    if (state.historyPos <= 0) return;
    state.historyPos--;
    state.elements = JSON.parse(state.history[state.historyPos]);
    state.selectedIdx = -1;
    state.dirty = true;
    updateSaveLabel();
    redraw();
  };
  btnRedo.onclick = () => {
    if (state.historyPos >= state.history.length - 1) return;
    state.historyPos++;
    state.elements = JSON.parse(state.history[state.historyPos]);
    state.selectedIdx = -1;
    state.dirty = true;
    updateSaveLabel();
    redraw();
  };
  btnPaper.onclick = () => {
    state.paper = state.paper === "dark" ? "light" : "dark";
    wrap.classList.toggle("paper-light", state.paper === "light");
    updatePaletteColors();
    state.dirty = true;
    updateSaveLabel();
    redraw();
  };
  btnClear.onclick = () => {
    if (!state.elements.length) return;
    state.elements = [];
    state.selectedIdx = -1;
    pushHistory();
    redraw();
  };

  const exportPngBlob = () => new Promise((resolve) => {
    const exportCanvas = document.createElement("canvas");
    const vb = state.viewBox;
    const baseW = vb && vb.w > 10 ? Math.round(vb.w) : Math.max(1, Math.round(canvas.width / dpr));
    const baseH = vb && vb.h > 10 ? Math.round(vb.h) : Math.max(1, Math.round(canvas.height / dpr));
    const exportScale = Math.min(2, 2048 / Math.max(baseW, baseH, 1));
    exportCanvas.width = Math.max(1, Math.round(baseW * exportScale));
    exportCanvas.height = Math.max(1, Math.round(baseH * exportScale));
    const eg = exportCanvas.getContext("2d");
    eg.setTransform(exportScale, 0, 0, exportScale, 0, 0);
    renderScene(eg, baseW, baseH, false);
    exportCanvas.toBlob((blob) => resolve(blob), "image/png");
  });

  let isSaving = false;
  const saveSketch = async (alsoSendToTerm = false) => {
    if (isSaving) return null;
    isSaving = true;
    const targetWsId = opts.wsId;
    const targetSketchPath = opts.sketchPath || null;
    const targetEtag = opts.sketchEtag || (store.openFileState && store.openFileState.wsId === targetWsId && store.openFileState.path === targetSketchPath ? store.openFileState.etag : null);
    try {
      btnSave.textContent = "Saving…";
      const pngBlob = await exportPngBlob();
      if (!pngBlob) throw new Error("Failed to encode PNG");
      const pngRes = await fetch(
        `/api/v1/workspaces/${targetWsId}/file/raw?path=${encodeURIComponent(opts.pngPath)}`,
        { method: "PUT", headers: { "Content-Type": "image/png" }, body: pngBlob }
      );
      if (!pngRes.ok) {
        const errTxt = await pngRes.text().catch(() => `HTTP ${pngRes.status}`);
        throw new Error(errTxt);
      }

      if (opts.mode === "sketch" && targetSketchPath && targetEtag) {
        const jsonText = JSON.stringify({ version: 1, paper: state.paper, elements: state.elements }, null, 2);
        const updated = await api(`/api/v1/workspaces/${targetWsId}/file`, {
          method: "PUT",
          body: JSON.stringify({ path: targetSketchPath, etag: targetEtag, content: jsonText }),
        });
        opts.sketchEtag = updated.etag;
        if (store.openFileState && store.openFileState.wsId === targetWsId && store.openFileState.path === targetSketchPath) {
          store.openFileState.etag = updated.etag;
          store.openFileState.sizeBytes = updated.size_bytes;
          store.openFileState.originalContent = updated.content;
          if (store.monacoReady && store.monacoEditor) {
            store.monacoEditor.setValue(updated.content);
            store.monacoLoadedFileKey = `${store.openFileState.wsId}:${store.openFileState.path}:${updated.etag}`;
          }
        }
      }

      state.dirty = false;
      updateSaveLabel();
      await reloadTree();
      if (alsoSendToTerm) {
        sendPathToTerminal(opts.pngPath);
      }
      return opts.pngPath;
    } catch (e) {
      btnSave.textContent = "💾 Save ●";
      alert("Sketch save failed: " + e.message);
      return null;
    } finally {
      isSaving = false;
    }
  };

  btnSave.onclick = () => saveSketch(false);
  btnSaveTerm.onclick = () => saveSketch(true);

  if (opts.bgImageUrl) {
    const bg = new Image();
    bg.onload = () => { state.bgImg = bg; state.bgLoaded = true; redraw(); };
    bg.src = opts.bgImageUrl;
  }

  const ro = new ResizeObserver(() => resizeCanvas());
  ro.observe(wrap);
  requestAnimationFrame(() => resizeCanvas());

  const controller = {
    state,
    saveSketch,
    setTool,
    setColor: (c) => {
      state.color = c;
      redraw();
    },
    setStrokeWidth: (w) => {
      state.strokeWidth = w;
      redraw();
    },
    togglePaper: () => {
      btnPaper.click();
    },
    undo: () => {
      btnUndo.click();
      if (opts.onChange) opts.onChange(state);
    },
    redo: () => {
      btnRedo.click();
      if (opts.onChange) opts.onChange(state);
    },
    clear: () => {
      if (!state.elements.length && !state.bgLoaded) return;
      state.elements = [];
      state.bgImg = null;
      state.bgLoaded = false;
      state.selectedIdx = -1;
      pushHistory();
      redraw();
    },
    setBackgroundImage: (srcUrl) => new Promise((resolve, reject) => {
      const bg = new Image();
      bg.onload = () => {
        state.bgImg = bg;
        state.bgLoaded = true;
        state.dirty = true;
        updateSaveLabel();
        redraw();
        if (opts.onChange) opts.onChange(state);
        resolve();
      };
      bg.onerror = () => reject(new Error("Failed to load photo"));
      bg.src = srcUrl;
    }),
    loadDoc: (nextDoc, { markDirty = false } = {}) => {
      const nVb = nextDoc && nextDoc.viewBox && nextDoc.viewBox.w > 10 && nextDoc.viewBox.h > 10
        ? { w: Number(nextDoc.viewBox.w), h: Number(nextDoc.viewBox.h) }
        : state.viewBox;
      state.paper = nextDoc && nextDoc.paper === "light" ? "light" : "dark";
      wrap.classList.toggle("paper-light", state.paper === "light");
      state.viewBox = nVb;
      state.elements = nextDoc && Array.isArray(nextDoc.elements)
        ? JSON.parse(JSON.stringify(nextDoc.elements))
        : [];
      state.selectedIdx = -1;
      state.history = [JSON.stringify(state.elements)];
      state.historyPos = 0;
      state.dirty = markDirty;
      updateSaveLabel();
      redraw();
      if (opts.onChange) opts.onChange(state);
    },
    getDoc: () => ({
      version: 1,
      paper: state.paper,
      viewBox: state.viewBox || { w: 1000, h: 700 },
      elements: JSON.parse(JSON.stringify(state.elements)),
    }),
    setReadOnly: (roFlag) => {
      state.readOnly = Boolean(roFlag);
      canvas.style.pointerEvents = state.readOnly ? "none" : "auto";
      if (state.readOnly) {
        state.selectedIdx = -1;
        redraw();
      }
    },
    exportPngBlob,
    isDirty: () => state.dirty,
    markSaved: () => {
      state.dirty = false;
      updateSaveLabel();
    },
    canUndo: () => state.historyPos > 0,
    canRedo: () => state.historyPos < state.history.length - 1,
    deleteSelected: () => {
      if (state.selectedIdx >= 0 && state.selectedIdx < state.elements.length) {
        state.elements.splice(state.selectedIdx, 1);
        state.selectedIdx = -1;
        pushHistory();
        redraw();
      }
    },
    destroy: () => { ro.disconnect(); },
  };
  if (state.readOnly) {
    controller.setReadOnly(true);
  }
  if (!opts.isolated) {
    store.activeSketchCtx = controller;
  }
  return controller;
}

export function createSketchCanvas(container, opts) {
  return mountArchitectSketchpad(container, { ...opts, isolated: true, hideToolbar: true });
}

export async function loadFileIntoEditor(wsId, filePath) {
  const seq = ++store.fileLoadSeq;
  const isMd = filePath.toLowerCase().endsWith(".md");
  const isImg = isImagePath(filePath);
  const isSvg = isSvgPath(filePath);
  const isPdf = isPdfPath(filePath);
  const isSketch = isSketchPath(filePath);

  if ((isImg && !isSvg) || isPdf) {
    const meta = await fetchMediaMetadata(wsId, filePath);
    if (seq !== store.fileLoadSeq) return;
    store.openFileState = {
      wsId,
      path: filePath,
      etag: meta.etag,
      sizeBytes: meta.size_bytes,
      originalContent: "",
      isBinary: true,
      isMarkdown: false,
      isSvg: false,
      isSketch: false,
      mediaKind: isPdf ? "pdf" : "image",
      previewMode: true,
    };
    applyOpenFileToEditor();
    updateMobileChrome();
    return;
  }

  const data = await api(`/api/v1/workspaces/${wsId}/file?path=${encodeURIComponent(filePath)}`);
  if (seq !== store.fileLoadSeq) return;
  store.openFileState = {
    wsId,
    path: filePath,
    etag: data.etag,
    sizeBytes: data.size_bytes,
    originalContent: data.content,
    isBinary: data.is_binary,
    isMarkdown: isMd,
    isSvg,
    isSketch,
    mediaKind: isSvg ? "image" : null,
    previewMode: isMd || isSvg || isSketch,
  };
  applyOpenFileToEditor();
  updateMobileChrome();
}

export function sanitizeMarkdownHtml(html) {
  return String(html)
    .replace(/<script\b[^<]*(?:(?!<\/script>)<[^<]*)*<\/script>/gi, "")
    .replace(/<style\b[^<]*(?:(?!<\/style>)<[^<]*)*<\/style>/gi, "")
    .replace(/<(?:meta|base|iframe|object|embed|link)\b[^>]*>/gi, "")
    .replace(/\son[a-z]+\s*=\s*(?:"[^"]*"|'[^']*'|[^\s>]+)/gi, "")
    .replace(/javascript:/gi, "blocked:");
}

export function resolveRelativeWorkspacePath(baseFilePath, relHref) {
  let cleanHref = String(relHref || "").split("#")[0].split("?")[0].trim();
  if (!cleanHref || /^(?:https?:|data:|blob:|\/|#)/i.test(cleanHref)) return null;
  try {
    cleanHref = decodeURIComponent(cleanHref).trim();
  } catch {
    return null;
  }
  if (!cleanHref || /^(?:https?:|data:|blob:|\/|#)/i.test(cleanHref)) return null;
  const baseParts = String(baseFilePath || "").split("/").slice(0, -1).filter(Boolean);
  const hrefParts = cleanHref.split("/");
  for (const seg of hrefParts) {
    if (!seg || seg === ".") continue;
    if (seg === "..") {
      if (baseParts.length === 0) return null;
      baseParts.pop();
    } else {
      baseParts.push(seg);
    }
  }
  return baseParts.length ? baseParts.join("/") : null;
}

export function rewriteMarkdownImageUrls(html, wsId, mdPath) {
  if (!wsId || !mdPath) return html;
  return String(html).replace(
    /(<img\b[^>]*?\bsrc\s*=\s*)(["'])([^"']+)\2/gi,
    (full, prefix, _quote, srcVal) => {
      const trimmed = String(srcVal || "").trim();
      if (trimmed.startsWith("/") && !trimmed.startsWith("//")) {
        return `${prefix}""`;
      }
      const resolved = resolveRelativeWorkspacePath(mdPath, trimmed);
      if (!resolved) return full;
      const rawUrl = `/api/v1/workspaces/${encodeURIComponent(wsId)}/file/raw?path=${encodeURIComponent(resolved)}`;
      return `${prefix}"${rawUrl}"`;
    }
  );
}

export function buildSandboxedMarkdownDoc(bodyHtml, wsId, mdPath) {
  const safeHtml = rewriteMarkdownImageUrls(sanitizeMarkdownHtml(bodyHtml), wsId, mdPath);
  const imgSrcCsp = wsId
    ? `${window.location.origin}/api/v1/workspaces/${encodeURIComponent(wsId)}/file/raw data:`
    : "data:";
  return `<!doctype html><html><head><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; img-src ${imgSrcCsp}; base-uri 'none'; form-action 'none';"><meta name="viewport" content="width=device-width, initial-scale=1"><style>
    html, body { margin: 0; padding: 0; background: #0d1117; color: #e6edf3; }
    body { padding: 16px 18px 64px 18px; font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif; font-size: 15px; line-height: 1.65; overflow-wrap: anywhere; }
    h1, h2, h3 { border-bottom: 1px solid #30363d; padding-bottom: 6px; }
    a { color: #58a6ff; }
    img { max-width: 100%; height: auto; border-radius: 6px; }
    code { background: #1c2128; padding: 2px 5px; border-radius: 4px; font-size: 13px; }
    pre { background: #161b22; padding: 12px; border-radius: 6px; overflow-x: auto; border: 1px solid #30363d; font-size: 12.5px; }
    pre code { background: transparent; padding: 0; }
    blockquote { border-left: 3px solid #30363d; margin: 0; padding-left: 12px; color: #8b949e; }
    table { display: block; overflow-x: auto; border-collapse: collapse; }
  </style></head><body class="mob-pane-terminal">${safeHtml}</body></html>`;
}

export function setPreviewToggleBtn(inPreview) {
  const btn = document.getElementById("btn-md-preview");
  if (!btn) return;
  btn.textContent = inPreview ? "</>" : "👁";
  btn.title = inPreview ? "Switch to Source" : "Switch to Preview";
  btn.setAttribute("aria-label", inPreview ? "Source" : "Preview");
  btn.dataset.mode = inPreview ? "preview" : "source";
  btn.classList.toggle("active", Boolean(inPreview));
}

export function applyOpenFileToEditor() {
  if (!store.openFileState) return;
  closeActiveWebTabStream();
  const wv = document.getElementById("web-tab-viewer");
  if (wv) { wv.style.display = "none"; wv.innerHTML = ""; }
  document.getElementById("editor-empty").style.display = "none";
  const stage = document.getElementById("editor-stage");
  if (stage) stage.style.display = "flex";
  const canTogglePreview = Boolean(store.openFileState.isMarkdown || store.openFileState.isSvg || store.openFileState.isSketch);
  document.getElementById("btn-md-preview").style.display = (canTogglePreview && !store.isEditorSplit) ? "inline-flex" : "none";
  document.getElementById("btn-save-file").style.display = "none";
  const p1Title = document.getElementById("pane1-title");
  if (p1Title) p1Title.textContent = store.openFileState.path.split("/").pop() || store.openFileState.path;
  const p1MdBtn = document.getElementById("btn-pane1-md-preview");
  if (p1MdBtn) {
    p1MdBtn.style.display = canTogglePreview ? "inline-block" : "none";
    p1MdBtn.textContent = store.openFileState.previewMode ? "Source" : "Preview";
  }

  const sv = document.getElementById("sketch-viewer");
  if (store.openFileState.isSketch && store.openFileState.previewMode) {
    document.getElementById("monaco-host").style.display = "none";
    document.getElementById("md-preview").style.display = "none";
    const mv = document.getElementById("media-viewer");
    if (mv) { mv.style.display = "none"; mv.innerHTML = ""; }
    const fileKey = `${store.openFileState.wsId}:${store.openFileState.path}:${store.openFileState.etag}`;
    const rawJson = (store.monacoReady && store.monacoEditor && store.monacoLoadedFileKey === fileKey)
      ? store.monacoEditor.getValue()
      : store.openFileState.originalContent;
    if (store.monacoReady && store.monacoEditor && store.monacoLoadedFileKey !== fileKey) {
      window.monaco.editor.setModelLanguage(store.monacoEditor.getModel(), "json");
      store.monacoEditor.setValue(store.openFileState.originalContent);
      store.monacoEditor.updateOptions({ readOnly: false });
      store.monacoLoadedFileKey = fileKey;
    }
    let parsedDoc = { version: 1, paper: "dark", elements: [] };
    try { parsedDoc = JSON.parse(rawJson || "{}"); } catch (_) {}
    mountArchitectSketchpad(sv, {
      mode: "sketch",
      wsId: store.openFileState.wsId,
      sketchPath: store.openFileState.path,
      sketchEtag: store.openFileState.etag,
      pngPath: store.openFileState.path.replace(/\.sketch\.json$/i, ".png"),
      initialDoc: parsedDoc,
    });
    setPreviewToggleBtn(true);
    updateScrollSyncButton();
    return;
  }
  if (sv) {
    if (store.activeSketchCtx && store.activeSketchCtx.state && store.activeSketchCtx.state.dirty && store.openFileState.isSketch && store.monacoReady && store.monacoEditor) {
      const serialized = JSON.stringify({
        version: 1,
        paper: store.activeSketchCtx.state.paper,
        elements: store.activeSketchCtx.state.elements,
      }, null, 2);
      store.monacoEditor.setValue(serialized);
      store.monacoLoadedFileKey = `${store.openFileState.wsId}:${store.openFileState.path}:${store.openFileState.etag}`;
    }
    destroyActiveSketch();
    sv.style.display = "none";
    sv.innerHTML = "";
  }

  const mv = document.getElementById("media-viewer");
  // Image / PDF viewer mode (for raster images, PDFs, and SVGs in Preview mode)
  if (store.openFileState.mediaKind && (!store.openFileState.isSvg || store.openFileState.previewMode)) {
    document.getElementById("monaco-host").style.display = "none";
    document.getElementById("md-preview").style.display = "none";
    if (store.openFileState.isSvg) {
      const fileKey = `${store.openFileState.wsId}:${store.openFileState.path}:${store.openFileState.etag}`;
      if (store.monacoReady && store.monacoEditor && store.monacoLoadedFileKey !== fileKey) {
        const model = store.monacoEditor.getModel();
        window.monaco.editor.setModelLanguage(model, "xml");
        store.monacoEditor.setValue(store.openFileState.originalContent);
        store.monacoEditor.updateOptions({ readOnly: false });
        store.monacoLoadedFileKey = fileKey;
      }
      setPreviewToggleBtn(true);
    }
    renderMediaViewer("media-viewer", store.openFileState);
    updateDirtyIndicator();
    updateScrollSyncButton();
    return;
  }
  if (mv) { mv.style.display = "none"; mv.innerHTML = ""; }

  // Always sync Monaco when switching to a different file (even if opening directly in mobile Markdown Preview)
  // so stale content from a previous session can never bleed into the preview.
  const fileKey = `${store.openFileState.wsId}:${store.openFileState.path}:${store.openFileState.etag}`;
  if (store.monacoReady && store.monacoEditor && store.monacoLoadedFileKey !== fileKey) {
    const model = store.monacoEditor.getModel();
    window.monaco.editor.setModelLanguage(model, store.openFileState.isSvg ? "xml" : langFromPath(store.openFileState.path));
    store.monacoEditor.setValue(store.openFileState.isBinary ? `[Binary file: ${store.openFileState.path}]` : store.openFileState.originalContent);
    store.monacoEditor.updateOptions({ readOnly: store.openFileState.isBinary });
    store.monacoLoadedFileKey = fileKey;
  }

  if (store.openFileState.previewMode && store.openFileState.isMarkdown) {
    document.getElementById("monaco-host").style.display = "none";
    const md = document.getElementById("md-preview");
    md.style.display = "block";
    const src = (store.monacoReady && store.monacoEditor && store.monacoLoadedFileKey === fileKey)
      ? store.monacoEditor.getValue()
      : store.openFileState.originalContent;
    renderMarkdownIntoIframe(md, src, 1);
    setPreviewToggleBtn(true);
    updateDirtyIndicator();
    updateScrollSyncButton();
    return;
  }

  document.getElementById("md-preview").style.display = "none";
  document.getElementById("monaco-host").style.display = "block";
  setPreviewToggleBtn(false);
  if (store.monacoReady && store.monacoEditor) store.monacoEditor.layout();
  updateDirtyIndicator();
  updateScrollSyncButton();
}

export function toggleMarkdownPreview() {
  if (!store.openFileState || (!store.openFileState.isMarkdown && !store.openFileState.isSvg && !store.openFileState.isSketch)) return;
  store.openFileState.previewMode = !store.openFileState.previewMode;
  applyOpenFileToEditor();
}

