// Minimal zero-dependency ISO/IEC 18004 QR Code Model 2 SVG generator (Byte mode, EC Level L, Versions 1-10).

const GF_EXP = new Uint8Array(512);
const GF_LOG = new Uint8Array(256);
(() => {
  let x = 1;
  for (let i = 0; i < 255; i++) {
    GF_EXP[i] = x;
    GF_LOG[x] = i;
    x <<= 1;
    if (x & 0x100) x ^= 0x11d;
  }
  for (let i = 255; i < 512; i++) {
    GF_EXP[i] = GF_EXP[i - 255];
  }
})();

function gfMul(a, b) {
  if (a === 0 || b === 0) return 0;
  return GF_EXP[GF_LOG[a] + GF_LOG[b]];
}

function rsGeneratorPoly(ecLen) {
  let poly = new Uint8Array([1]);
  for (let i = 0; i < ecLen; i++) {
    const next = new Uint8Array(poly.length + 1);
    const factor = GF_EXP[i];
    for (let j = 0; j < poly.length; j++) {
      next[j] ^= poly[j];
      next[j + 1] ^= gfMul(poly[j], factor);
    }
    poly = next;
  }
  return poly;
}

function rsComputeRemainder(data, ecLen) {
  const gen = rsGeneratorPoly(ecLen);
  const res = new Uint8Array(ecLen);
  for (let i = 0; i < data.length; i++) {
    const factor = data[i] ^ res[0];
    res.copyWithin(0, 1);
    res[ecLen - 1] = 0;
    if (factor !== 0) {
      for (let j = 0; j < ecLen; j++) {
        res[j] ^= gfMul(gen[j + 1], factor);
      }
    }
  }
  return res;
}

// [ecPerBlock, g1Blocks, g1Data, g2Blocks, g2Data, remainderBits] for Versions 1..10, EC Level L
const VERSION_TABLE = [
  null,
  [7, 1, 19, 0, 0, 0],
  [10, 1, 34, 0, 0, 7],
  [15, 1, 55, 0, 0, 7],
  [20, 1, 80, 0, 0, 7],
  [26, 1, 108, 0, 0, 7],
  [18, 2, 68, 0, 0, 7],
  [20, 2, 78, 0, 0, 0],
  [24, 2, 97, 0, 0, 0],
  [30, 2, 116, 0, 0, 0],
  [18, 2, 68, 2, 69, 0],
];

const ALIGNMENT_CENTERS = [
  null,
  [],
  [6, 18],
  [6, 22],
  [6, 26],
  [6, 30],
  [6, 34],
  [6, 22, 38],
  [6, 24, 42],
  [6, 26, 46],
  [6, 28, 50],
];

function selectVersion(byteLen) {
  for (let v = 1; v <= 10; v++) {
    const [, g1b, g1d, g2b, g2d] = VERSION_TABLE[v];
    const totalDataBits = (g1b * g1d + g2b * g2d) * 8;
    const countBits = v >= 10 ? 16 : 8;
    if (4 + countBits + byteLen * 8 <= totalDataBits) return v;
  }
  return -1;
}

function encodeDataCodewords(bytes, version) {
  const [, g1b, g1d, g2b, g2d] = VERSION_TABLE[version];
  const totalDataBytes = g1b * g1d + g2b * g2d;
  const bits = [];
  const pushBits = (val, len) => {
    for (let i = len - 1; i >= 0; i--) bits.push((val >>> i) & 1);
  };

  pushBits(0b0100, 4); // Byte mode
  pushBits(bytes.length, version >= 10 ? 16 : 8);
  for (const b of bytes) pushBits(b, 8);

  const capBits = totalDataBytes * 8;
  const termLen = Math.min(4, capBits - bits.length);
  pushBits(0, termLen);
  while (bits.length % 8 !== 0) bits.push(0);

  const out = new Uint8Array(totalDataBytes);
  for (let i = 0; i < bits.length; i += 8) {
    let val = 0;
    for (let b = 0; b < 8; b++) val = (val << 1) | bits[i + b];
    out[i / 8] = val;
  }
  let padToggle = true;
  for (let idx = bits.length / 8; idx < totalDataBytes; idx++) {
    out[idx] = padToggle ? 0xec : 0x11;
    padToggle = !padToggle;
  }
  return out;
}

function interleaveCodewords(data, version) {
  const [ecLen, g1b, g1d, g2b, g2d] = VERSION_TABLE[version];
  const blocks = [];
  const ecBlocks = [];
  let offset = 0;
  for (let i = 0; i < g1b; i++) {
    const slice = data.subarray(offset, offset + g1d);
    blocks.push(slice);
    ecBlocks.push(rsComputeRemainder(slice, ecLen));
    offset += g1d;
  }
  for (let i = 0; i < g2b; i++) {
    const slice = data.subarray(offset, offset + g2d);
    blocks.push(slice);
    ecBlocks.push(rsComputeRemainder(slice, ecLen));
    offset += g2d;
  }

  const maxData = Math.max(g1d, g2d);
  const result = [];
  for (let col = 0; col < maxData; col++) {
    for (const b of blocks) {
      if (col < b.length) result.push(b[col]);
    }
  }
  for (let col = 0; col < ecLen; col++) {
    for (const eb of ecBlocks) {
      result.push(eb[col]);
    }
  }
  return new Uint8Array(result);
}

function computeFormatBits(mask) {
  const data = (0b01 << 3) | mask; // EC Level L (01) + mask
  let rem = data << 10;
  for (let i = 14; i >= 10; i--) {
    if ((rem >>> i) & 1) rem ^= 0x537 << (i - 10);
  }
  return ((data << 10) | rem) ^ 0x5412;
}

function computeVersionBits(version) {
  let rem = version << 12;
  for (let i = 17; i >= 12; i--) {
    if ((rem >>> i) & 1) rem ^= 0x1f25 << (i - 12);
  }
  return (version << 12) | rem;
}

function buildMatrix(codewords, version) {
  const size = version * 4 + 17;
  const grid = Array.from({ length: size }, () => new Uint8Array(size));
  const isFunc = Array.from({ length: size }, () => new Uint8Array(size));

  const setFunc = (r, c, val) => {
    if (r >= 0 && r < size && c >= 0 && c < size) {
      grid[r][c] = val ? 1 : 0;
      isFunc[r][c] = 1;
    }
  };

  const drawFinder = (top, left) => {
    for (let dr = -1; dr <= 7; dr++) {
      for (let dc = -1; dc <= 7; dc++) {
        const dark =
          dr >= 0 && dr <= 6 && dc >= 0 && dc <= 6 &&
          (dr === 0 || dr === 6 || dc === 0 || dc === 6 || (dr >= 2 && dr <= 4 && dc >= 2 && dc <= 4));
        setFunc(top + dr, left + dc, dark);
      }
    }
  };

  drawFinder(0, 0);
  drawFinder(0, size - 7);
  drawFinder(size - 7, 0);

  for (let i = 8; i < size - 8; i++) {
    setFunc(6, i, i % 2 === 0);
    setFunc(i, 6, i % 2 === 0);
  }

  const centers = ALIGNMENT_CENTERS[version];
  for (const cr of centers) {
    for (const cc of centers) {
      if ((cr === 6 && cc === 6) || (cr === 6 && cc === size - 7) || (cr === size - 7 && cc === 6)) continue;
      for (let dr = -2; dr <= 2; dr++) {
        for (let dc = -2; dc <= 2; dc++) {
          const dark = Math.abs(dr) === 2 || Math.abs(dc) === 2 || (dr === 0 && dc === 0);
          setFunc(cr + dr, cc + dc, dark);
        }
      }
    }
  }

  setFunc(4 * version + 9, 8, 1); // Dark module

  // Reserve format info cells
  for (let i = 0; i < 9; i++) {
    if (i !== 6) {
      setFunc(8, i, 0);
      setFunc(i, 8, 0);
    }
  }
  for (let i = 0; i < 8; i++) {
    setFunc(8, size - 1 - i, 0);
    if (i < 7) setFunc(size - 1 - i, 8, 0);
  }

  if (version >= 7) {
    const vbits = computeVersionBits(version);
    for (let i = 0; i < 18; i++) {
      const bit = (vbits >>> i) & 1;
      const a = Math.floor(i / 3);
      const b = size - 11 + (i % 3);
      setFunc(a, b, bit);
      setFunc(b, a, bit);
    }
  }

  // Place data bits in zig-zag columns
  let bitIdx = 0;
  const totalBits = codewords.length * 8;
  let upward = true;
  for (let right = size - 1; right >= 1; right -= 2) {
    if (right === 6) right = 5;
    for (let step = 0; step < size; step++) {
      const r = upward ? size - 1 - step : step;
      for (let dx = 0; dx < 2; dx++) {
        const c = right - dx;
        if (!isFunc[r][c]) {
          let bit = 0;
          if (bitIdx < totalBits) {
            bit = (codewords[bitIdx >>> 3] >>> (7 - (bitIdx & 7))) & 1;
          }
          grid[r][c] = bit;
          bitIdx++;
        }
      }
    }
    upward = !upward;
  }

  // Choose best mask (0..7)
  let bestMask = 0;
  let bestPenalty = Infinity;
  let bestGrid = null;
  for (let mask = 0; mask < 8; mask++) {
    const candidate = grid.map((row) => row.slice());
    applyMaskAndFormat(candidate, isFunc, size, mask);
    const p = penaltyScore(candidate, size);
    if (p < bestPenalty) {
      bestPenalty = p;
      bestMask = mask;
      bestGrid = candidate;
    }
  }
  return { grid: bestGrid, size, mask: bestMask };
}

function maskBit(mask, r, c) {
  switch (mask) {
    case 0: return (r + c) % 2 === 0;
    case 1: return r % 2 === 0;
    case 2: return c % 3 === 0;
    case 3: return (r + c) % 3 === 0;
    case 4: return (Math.floor(r / 2) + Math.floor(c / 3)) % 2 === 0;
    case 5: return ((r * c) % 2 + (r * c) % 3) === 0;
    case 6: return (((r * c) % 2 + (r * c) % 3) % 2) === 0;
    case 7: return (((r + c) % 2 + (r * c) % 3) % 2) === 0;
    default: return false;
  }
}

function applyMaskAndFormat(grid, isFunc, size, mask) {
  for (let r = 0; r < size; r++) {
    for (let c = 0; c < size; c++) {
      if (!isFunc[r][c] && maskBit(mask, r, c)) {
        grid[r][c] ^= 1;
      }
    }
  }
  const fbits = computeFormatBits(mask);
  for (let i = 0; i < 15; i++) {
    const bit = (fbits >>> i) & 1;
    if (i < 6) grid[8][i] = bit;
    else if (i < 8) grid[8][i + 1] = bit;
    else grid[8][size - 15 + i] = bit;

    if (i < 8) grid[size - 1 - i][8] = bit;
    else if (i < 9) grid[15 - i][8] = bit;
    else grid[14 - i][8] = bit;
  }
}

function penaltyScore(grid, size) {
  let score = 0;
  for (let r = 0; r < size; r++) {
    let runColor = grid[r][0];
    let runLen = 1;
    for (let c = 1; c < size; c++) {
      if (grid[r][c] === runColor) {
        runLen++;
        if (runLen === 5) score += 3;
        else if (runLen > 5) score += 1;
      } else {
        runColor = grid[r][c];
        runLen = 1;
      }
    }
  }
  for (let c = 0; c < size; c++) {
    let runColor = grid[0][c];
    let runLen = 1;
    for (let r = 1; r < size; r++) {
      if (grid[r][c] === runColor) {
        runLen++;
        if (runLen === 5) score += 3;
        else if (runLen > 5) score += 1;
      } else {
        runColor = grid[r][c];
        runLen = 1;
      }
    }
  }
  for (let r = 0; r < size - 1; r++) {
    for (let c = 0; c < size - 1; c++) {
      const v = grid[r][c];
      if (v === grid[r][c + 1] && v === grid[r + 1][c] && v === grid[r + 1][c + 1]) {
        score += 3;
      }
    }
  }
  return score;
}

export function renderQrSvg(text, sizePx = 148) {
  if (!text) return "";
  const bytes = new TextEncoder().encode(String(text));
  const version = selectVersion(bytes.length);
  if (version < 0) return "";
  const rawData = encodeDataCodewords(bytes, version);
  const codewords = interleaveCodewords(rawData, version);
  const { grid, size } = buildMatrix(codewords, version);

  const quiet = 4;
  const total = size + quiet * 2;
  const paths = [];
  for (let r = 0; r < size; r++) {
    let c = 0;
    while (c < size) {
      if (grid[r][c]) {
        const start = c;
        while (c < size && grid[r][c]) c++;
        paths.push(`M${start + quiet},${r + quiet}h${c - start}v1h-${c - start}z`);
      } else {
        c++;
      }
    }
  }
  const px = Number.isFinite(sizePx) ? Math.max(64, Math.round(sizePx)) : 148;
  return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${total} ${total}" width="${px}" height="${px}" shape-rendering="crispEdges" role="img" aria-label="Home LAN pairing QR code"><rect width="100%" height="100%" fill="#ffffff"/><path d="${paths.join("")}" fill="#111111"/></svg>`;
}
