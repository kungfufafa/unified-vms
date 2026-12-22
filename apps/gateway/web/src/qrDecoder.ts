// Reads QR codes from a photo in the browser, for browsers without BarcodeDetector. The
// pipeline follows ISO/IEC 18004 and the ZXing detector: hybrid binarization, finder
// patterns, perspective sampling, then Reed–Solomon correction. Nothing leaves the page.

export type Luminance = { data: ArrayLike<number>; width: number; height: number };
type Point = { x: number; y: number };
type Pattern = Point & { size: number; count: number };

export function luminance(rgba: ArrayLike<number>, width: number, height: number): Luminance {
  const data = new Uint8Array(width * height);
  for (let i = 0, j = 0; i < data.length; i++, j += 4) data[i] = (rgba[j] + 2 * rgba[j + 1] + rgba[j + 2]) >> 2;
  return { data, width, height };
}

/** Every QR code found in the image, as text, at most `limit` of them. */
export function decodeQrCodes(image: Luminance, limit = 8): string[] {
  const { width, height } = image;
  if (width < 21 || height < 21) return [];
  const bits = binarize(image);
  const patterns = findPatterns(bits, width, height);
  const used = new Set<Pattern>();
  const out: string[] = [];
  for (const [tl, tr, bl] of triples(patterns).slice(0, 48)) {
    if (out.length >= limit) break;
    if (used.has(tl) || used.has(tr) || used.has(bl)) continue;
    const text = decodeAt(bits, width, height, tl, tr, bl);
    if (text !== null) {
      out.push(text);
      used.add(tl); used.add(tr); used.add(bl);
    }
  }
  return out;
}

// Black is 1. Thresholds come from the 5×5 neighbourhood of 8×8 blocks (ZXing HybridBinarizer).
function binarize({ data, width, height }: Luminance): Uint8Array {
  const black = new Uint8Array(width * height);
  const block = 8;
  const subW = Math.ceil(width / block), subH = Math.ceil(height / block);
  if (subW < 5 || subH < 5) {
    let sum = 0;
    for (let i = 0; i < black.length; i++) sum += data[i];
    const mean = sum / black.length;
    for (let i = 0; i < black.length; i++) black[i] = data[i] < mean ? 1 : 0;
    return black;
  }
  const maxX = width - block, maxY = height - block;
  const points = new Int32Array(subW * subH);
  for (let by = 0; by < subH; by++) {
    const y0 = Math.min(by * block, maxY);
    for (let bx = 0; bx < subW; bx++) {
      const x0 = Math.min(bx * block, maxX);
      let sum = 0, min = 255, max = 0;
      for (let y = 0; y < block; y++) {
        const row = (y0 + y) * width + x0;
        for (let x = 0; x < block; x++) {
          const value = data[row + x];
          sum += value;
          if (value < min) min = value;
          if (value > max) max = value;
        }
      }
      let average = sum >> 6;
      if (max - min <= 24) {
        // A flat block: assume it is background unless its neighbours say it is dark.
        average = min >> 1;
        if (by > 0 && bx > 0) {
          const neighbours = (points[(by - 1) * subW + bx] + 2 * points[by * subW + bx - 1] + points[(by - 1) * subW + bx - 1]) >> 2;
          if (min < neighbours) average = neighbours;
        }
      }
      points[by * subW + bx] = average;
    }
  }
  for (let by = 0; by < subH; by++) {
    const y0 = Math.min(by * block, maxY);
    const top = Math.min(Math.max(by, 2), subH - 3);
    for (let bx = 0; bx < subW; bx++) {
      const x0 = Math.min(bx * block, maxX);
      const left = Math.min(Math.max(bx, 2), subW - 3);
      let sum = 0;
      for (let dy = -2; dy <= 2; dy++) for (let dx = -2; dx <= 2; dx++) sum += points[(top + dy) * subW + left + dx];
      const threshold = sum / 25;
      for (let y = 0; y < block; y++) {
        const row = (y0 + y) * width + x0;
        for (let x = 0; x < block; x++) black[row + x] = data[row + x] <= threshold ? 1 : 0;
      }
    }
  }
  return black;
}

function crossRatio(counts: number[], variance = 2): boolean {
  const total = counts[0] + counts[1] + counts[2] + counts[3] + counts[4];
  if (total < 7 || counts.some(count => count === 0)) return false;
  const module = total / 7, max = module / variance;
  return Math.abs(module - counts[0]) < max && Math.abs(module - counts[1]) < max
    && Math.abs(3 * module - counts[2]) < 3 * max
    && Math.abs(module - counts[3]) < max && Math.abs(module - counts[4]) < max;
}

/** Along a column (vertical) or row, the 1:1:3:1:1 runs through `start`: the centre and run total. */
function crossCheck(bits: Uint8Array, width: number, height: number, fixed: number, start: number, maxCount: number, original: number, vertical: boolean): [number, number] | null {
  const limit = vertical ? height : width;
  const at = (i: number) => vertical ? bits[i * width + fixed] : bits[fixed * width + i];
  const counts = [0, 0, 0, 0, 0];
  let i = start;
  while (i >= 0 && at(i)) { counts[2]++; i--; }
  if (i < 0) return null;
  while (i >= 0 && !at(i) && counts[1] <= maxCount) { counts[1]++; i--; }
  if (i < 0 || counts[1] > maxCount) return null;
  while (i >= 0 && at(i) && counts[0] <= maxCount) { counts[0]++; i--; }
  if (counts[0] > maxCount) return null;
  i = start + 1;
  while (i < limit && at(i)) { counts[2]++; i++; }
  if (i === limit) return null;
  while (i < limit && !at(i) && counts[3] < maxCount) { counts[3]++; i++; }
  if (i === limit || counts[3] >= maxCount) return null;
  while (i < limit && at(i) && counts[4] < maxCount) { counts[4]++; i++; }
  if (counts[4] >= maxCount) return null;
  const total = counts[0] + counts[1] + counts[2] + counts[3] + counts[4];
  if (5 * Math.abs(total - original) >= 2 * original || !crossRatio(counts)) return null;
  return [i - counts[4] - counts[3] - counts[2] / 2, total];
}

function crossDiagonal(bits: Uint8Array, width: number, height: number, cx: number, cy: number): boolean {
  const at = (x: number, y: number) => bits[y * width + x];
  const counts = [0, 0, 0, 0, 0];
  let i = 0;
  while (cy >= i && cx >= i && at(cx - i, cy - i)) { counts[2]++; i++; }
  while (cy >= i && cx >= i && !at(cx - i, cy - i)) { counts[1]++; i++; }
  while (cy >= i && cx >= i && at(cx - i, cy - i)) { counts[0]++; i++; }
  i = 1;
  while (cy + i < height && cx + i < width && at(cx + i, cy + i)) { counts[2]++; i++; }
  while (cy + i < height && cx + i < width && !at(cx + i, cy + i)) { counts[3]++; i++; }
  while (cy + i < height && cx + i < width && at(cx + i, cy + i)) { counts[4]++; i++; }
  return crossRatio(counts, 1.333);
}

function findPatterns(bits: Uint8Array, width: number, height: number): Pattern[] {
  const found: Pattern[] = [];
  const runs = new Int32Array(width + 1);
  const ends = new Int32Array(width + 1);
  for (let y = 0; y < height; y++) {
    const row = y * width;
    const first = bits[row];
    let n = 0, length = 0, color = first;
    for (let x = 0; x < width; x++) {
      if (bits[row + x] === color) length++;
      else { runs[n] = length; ends[n++] = x; length = 1; color = bits[row + x]; }
    }
    runs[n] = length; ends[n++] = width;
    for (let i = first ? 0 : 1; i + 4 < n; i += 2) {
      const counts = [runs[i], runs[i + 1], runs[i + 2], runs[i + 3], runs[i + 4]];
      if (!crossRatio(counts)) continue;
      const total = counts[0] + counts[1] + counts[2] + counts[3] + counts[4];
      const cx = Math.floor(ends[i + 4] - counts[4] - counts[3] - counts[2] / 2);
      const vertical = crossCheck(bits, width, height, cx, y, counts[2], total, true);
      if (!vertical) continue;
      const cy = Math.floor(vertical[0]);
      const horizontal = crossCheck(bits, width, height, cy, cx, counts[2], total, false);
      if (!horizontal) continue;
      const x = horizontal[0], size = horizontal[1] / 7;
      if (!crossDiagonal(bits, width, height, Math.floor(x), cy)) continue;
      const near = found.find(p => Math.abs(p.y - vertical[0]) <= size && Math.abs(p.x - x) <= size
        && (Math.abs(p.size - size) <= 1 || Math.abs(p.size - size) <= p.size));
      if (near) {
        const weight = near.count + 1;
        near.x = (near.count * near.x + x) / weight;
        near.y = (near.count * near.y + vertical[0]) / weight;
        near.size = (near.count * near.size + size) / weight;
        near.count = weight;
      } else found.push({ x, y: vertical[0], size, count: 1 });
    }
  }
  return found;
}

const distance = (a: Point, b: Point) => Math.hypot(a.x - b.x, a.y - b.y);

/** Top-left (at the right angle), top-right and bottom-left, as ZXing orders them. */
function order(a: Pattern, b: Pattern, c: Pattern): [Pattern, Pattern, Pattern] {
  const ab = distance(a, b), bc = distance(b, c), ac = distance(a, c);
  let [bl, tl, tr] = bc >= ab && bc >= ac ? [b, a, c] : ac >= bc && ac >= ab ? [a, b, c] : [a, c, b];
  if ((tr.x - tl.x) * (bl.y - tl.y) - (tr.y - tl.y) * (bl.x - tl.x) < 0) [bl, tr] = [tr, bl];
  return [tl, tr, bl];
}

/** Sets of three finder patterns that could be one code, most square first. */
function triples(patterns: Pattern[]): [Pattern, Pattern, Pattern][] {
  const confirmed = patterns.filter(p => p.count >= 2);
  const pool = (confirmed.length >= 3 ? confirmed : patterns).sort((a, b) => b.count - a.count).slice(0, 24);
  const scored: { score: number; patterns: [Pattern, Pattern, Pattern] }[] = [];
  for (let i = 0; i < pool.length; i++) for (let j = i + 1; j < pool.length; j++) for (let k = j + 1; k < pool.length; k++) {
    const sizes = [pool[i].size, pool[j].size, pool[k].size];
    const sizeSpread = Math.max(...sizes) / Math.min(...sizes);
    if (sizeSpread > 2.5) continue;
    const [tl, tr, bl] = order(pool[i], pool[j], pool[k]);
    const top = distance(tl, tr), left = distance(tl, bl), diagonal = distance(tr, bl);
    const modules = (top + left) / (2 * (sizes[0] + sizes[1] + sizes[2]) / 3);
    if (modules < 9 || modules > 190) continue;
    const legs = Math.abs(top - left) / Math.min(top, left);
    const expected = Math.hypot(top, left);
    const corner = Math.abs(diagonal - expected) / Math.min(diagonal, expected);
    if (legs > 0.6 || corner > 0.3) continue;
    scored.push({ score: legs + corner + (sizeSpread - 1) / 2, patterns: [tl, tr, bl] });
  }
  return scored.sort((a, b) => a.score - b.score).map(entry => entry.patterns);
}

/** Black-white-black run along a line from a finder centre (ZXing sizeOfBlackWhiteBlackRun). */
function runLength(bits: Uint8Array, width: number, height: number, fromX: number, fromY: number, toX: number, toY: number): number {
  const steep = Math.abs(toY - fromY) > Math.abs(toX - fromX);
  if (steep) { [fromX, fromY] = [fromY, fromX]; [toX, toY] = [toY, toX]; }
  const dx = Math.abs(toX - fromX), dy = Math.abs(toY - fromY);
  let error = -dx / 2;
  const xStep = fromX < toX ? 1 : -1, yStep = fromY < toY ? 1 : -1;
  let state = 0;
  for (let x = fromX, y = fromY; x !== toX + xStep; x += xStep) {
    const rx = steep ? y : x, ry = steep ? x : y;
    if (rx < 0 || ry < 0 || rx >= width || ry >= height) break;
    if ((state === 1) === (bits[ry * width + rx] === 1)) {
      if (state === 2) return Math.hypot(x - fromX, y - fromY);
      state++;
    }
    error += dy;
    if (error > 0) {
      if (y === toY) break;
      y += yStep;
      error -= dx;
    }
  }
  return state === 2 ? Math.hypot(toX + xStep - fromX, toY - fromY) : NaN;
}

function runBothWays(bits: Uint8Array, width: number, height: number, from: Point, to: Point): number {
  const fx = Math.floor(from.x), fy = Math.floor(from.y);
  let result = runLength(bits, width, height, fx, fy, Math.floor(to.x), Math.floor(to.y));
  let otherX = fx - (Math.floor(to.x) - fx), scale = 1;
  if (otherX < 0) { scale = fx / (fx - otherX); otherX = 0; }
  else if (otherX >= width) { scale = (width - 1 - fx) / (otherX - fx); otherX = width - 1; }
  let otherY = Math.floor(fy - (Math.floor(to.y) - fy) * scale);
  scale = 1;
  if (otherY < 0) { scale = fy / (fy - otherY); otherY = 0; }
  else if (otherY >= height) { scale = (height - 1 - fy) / (otherY - fy); otherY = height - 1; }
  otherX = Math.floor(fx + (otherX - fx) * scale);
  result += runLength(bits, width, height, fx, fy, otherX, otherY);
  return result - 1;
}

function moduleSize(bits: Uint8Array, width: number, height: number, a: Pattern, b: Pattern): number {
  const one = runBothWays(bits, width, height, a, b), two = runBothWays(bits, width, height, b, a);
  if (Number.isNaN(one)) return two / 7;
  if (Number.isNaN(two)) return one / 7;
  return (one + two) / 14;
}

function decodeAt(bits: Uint8Array, width: number, height: number, tl: Pattern, tr: Pattern, bl: Pattern): string | null {
  let size = (moduleSize(bits, width, height, tl, tr) + moduleSize(bits, width, height, tl, bl)) / 2;
  if (!(size >= 1)) size = (tl.size + tr.size + bl.size) / 3;
  const raw = (Math.round(distance(tl, tr) / size) + Math.round(distance(tl, bl) / size)) / 2 + 7;
  const estimate = Math.round((raw - 17) / 4);
  const versions = [estimate, estimate - 1, estimate + 1].filter(v => v >= 1 && v <= 40);
  const tried = new Set<number>();
  while (versions.length) {
    const version = versions.shift()!;
    if (tried.has(version)) continue;
    tried.add(version);
    const dimension = 17 + 4 * version;
    const corners: (Point | null)[] = version >= 2 ? alignmentFrames(tl, tr, bl, dimension).map(frame => findAlignment(bits, width, height, frame)) : [];
    corners.push(null);
    for (const corner of corners.filter((point, index) => index === corners.findIndex(other => other === point || (point && other && distance(point, other) < 1)))) {
      const matrix = sample(bits, width, height, tl, tr, bl, corner, dimension);
      if (!matrix) continue;
      const result = decodeMatrix(matrix, dimension);
      if (typeof result === 'string') return result;
      if (result && !tried.has(result.version)) versions.unshift(result.version);
    }
  }
  return null;
}

type Frame = { x: number; y: number; ux: number; uy: number; vx: number; vy: number };

/**
 * Where to look for the bottom-right alignment pattern, and the module vectors there. Under
 * perspective the finder patterns differ in size, and opposite edges stop being parallel:
 * one guess keeps the bottom edge parallel to the top (a camera below or above the label),
 * one keeps the right edge parallel to the left (a camera to the side), one splits the
 * difference, and one assumes a flat, square-on photo.
 */
function alignmentFrames(tl: Pattern, tr: Pattern, bl: Pattern, dimension: number): Frame[] {
  const span = dimension - 7;
  const clamp = (value: number) => Math.min(2.5, Math.max(0.4, value));
  const bottom = clamp(bl.size / tl.size), right = clamp(tr.size / tl.size), scale = clamp(bottom * right);
  const top = { x: (tr.x - tl.x) / span, y: (tr.y - tl.y) / span }, left = { x: (bl.x - tl.x) / span, y: (bl.y - tl.y) / span };
  const frame = (cx: number, cy: number, u: Point, v: Point): Frame =>
    ({ x: cx - 3 * (u.x + v.x), y: cy - 3 * (u.y + v.y), ux: u.x, uy: u.y, vx: v.x, vy: v.y });
  const belowX = bl.x + (tr.x - tl.x) * bottom, belowY = bl.y + (tr.y - tl.y) * bottom;
  const besideX = tr.x + (bl.x - tl.x) * right, besideY = tr.y + (bl.y - tl.y) * right;
  const scaled = (vector: Point, factor: number) => ({ x: vector.x * factor, y: vector.y * factor });
  return [
    frame((belowX + besideX) / 2, (belowY + besideY) / 2, scaled(top, scale), scaled(left, scale)),
    frame(tr.x + span * left.x, tr.y + span * left.y, top, left),
    frame(belowX, belowY, scaled(top, bottom), { x: (belowX - tr.x) / span, y: (belowY - tr.y) / span }),
    frame(besideX, besideY, { x: (besideX - bl.x) / span, y: (besideY - bl.y) / span }, scaled(left, right)),
  ];
}

/** The alignment pattern near `frame`, matched as a 5×5 module template. */
function findAlignment(bits: Uint8Array, width: number, height: number, { x: ex, y: ey, ux, uy, vx, vy }: Frame): Point | null {
  const score = (cx: number, cy: number) => {
    let matches = 0;
    for (let b = -2; b <= 2; b++) for (let a = -2; a <= 2; a++) {
      const x = Math.floor(cx + a * ux + b * vx), y = Math.floor(cy + a * uy + b * vy);
      if (x < 0 || y < 0 || x >= width || y >= height) return -1;
      const dark = Math.max(Math.abs(a), Math.abs(b)) !== 1;
      if ((bits[y * width + x] === 1) === dark) matches++;
    }
    return matches;
  };
  for (const radius of [4, 8, 16]) {
    let best: { x: number; y: number; score: number; distance: number } | null = null;
    for (let b = -radius; b <= radius; b += 0.5) for (let a = -radius; a <= radius; a += 0.5) {
      const x = ex + a * ux + b * vx, y = ey + a * uy + b * vy;
      const value = score(x, y);
      const away = a * a + b * b;
      if (value >= 22 && (!best || value > best.score || (value === best.score && away < best.distance))) best = { x, y, score: value, distance: away };
    }
    if (best) {
      // Centre on the middle of the matching positions around the best one.
      let sx = 0, sy = 0, n = 0;
      for (let b = -0.5; b <= 0.5; b += 0.125) for (let a = -0.5; a <= 0.5; a += 0.125) {
        const x = best.x + a * ux + b * vx, y = best.y + a * uy + b * vy;
        if (score(x, y) >= best.score) { sx += x; sy += y; n++; }
      }
      return n ? { x: sx / n, y: sy / n } : best;
    }
  }
  return null;
}

type Transform = (x: number, y: number) => [number, number];
type Matrix3 = number[];
function squareToQuad(x0: number, y0: number, x1: number, y1: number, x2: number, y2: number, x3: number, y3: number): Matrix3 {
  const dx3 = x0 - x1 + x2 - x3, dy3 = y0 - y1 + y2 - y3;
  if (dx3 === 0 && dy3 === 0) return [x1 - x0, x2 - x1, x0, y1 - y0, y2 - y1, y0, 0, 0, 1];
  const dx1 = x1 - x2, dx2 = x3 - x2, dy1 = y1 - y2, dy2 = y3 - y2;
  const denominator = dx1 * dy2 - dx2 * dy1;
  const a13 = (dx3 * dy2 - dx2 * dy3) / denominator, a23 = (dx1 * dy3 - dx3 * dy1) / denominator;
  return [x1 - x0 + a13 * x1, x3 - x0 + a23 * x3, x0, y1 - y0 + a13 * y1, y3 - y0 + a23 * y3, y0, a13, a23, 1];
}
function adjoint([a11, a21, a31, a12, a22, a32, a13, a23, a33]: Matrix3): Matrix3 {
  return [a22 * a33 - a23 * a32, a23 * a31 - a21 * a33, a21 * a32 - a22 * a31,
    a13 * a32 - a12 * a33, a11 * a33 - a13 * a31, a12 * a31 - a11 * a32,
    a12 * a23 - a13 * a22, a13 * a21 - a11 * a23, a11 * a22 - a12 * a21];
}
function times([a11, a21, a31, a12, a22, a32, a13, a23, a33]: Matrix3, [b11, b21, b31, b12, b22, b32, b13, b23, b33]: Matrix3): Matrix3 {
  return [a11 * b11 + a21 * b12 + a31 * b13, a11 * b21 + a21 * b22 + a31 * b23, a11 * b31 + a21 * b32 + a31 * b33,
    a12 * b11 + a22 * b12 + a32 * b13, a12 * b21 + a22 * b22 + a32 * b23, a12 * b31 + a22 * b32 + a32 * b33,
    a13 * b11 + a23 * b12 + a33 * b13, a13 * b21 + a23 * b22 + a33 * b23, a13 * b31 + a23 * b32 + a33 * b33];
}
function quadToQuad(from: number[], to: number[]): Transform {
  const [a11, a21, a31, a12, a22, a32, a13, a23, a33] = times(
    squareToQuad(to[0], to[1], to[2], to[3], to[4], to[5], to[6], to[7]),
    adjoint(squareToQuad(from[0], from[1], from[2], from[3], from[4], from[5], from[6], from[7])),
  );
  return (x, y) => {
    const d = a13 * x + a23 * y + a33;
    return [(a11 * x + a21 * y + a31) / d, (a12 * x + a22 * y + a32) / d];
  };
}

function sample(bits: Uint8Array, width: number, height: number, tl: Point, tr: Point, bl: Point, alignment: Point | null, dimension: number): Uint8Array | null {
  const far = dimension - 3.5;
  const br = alignment ?? { x: tr.x - tl.x + bl.x, y: tr.y - tl.y + bl.y };
  const source = alignment ? far - 3 : far;
  const transform = quadToQuad([3.5, 3.5, far, 3.5, source, source, 3.5, far], [tl.x, tl.y, tr.x, tr.y, br.x, br.y, bl.x, bl.y]);
  const matrix = new Uint8Array(dimension * dimension);
  for (let y = 0; y < dimension; y++) for (let x = 0; x < dimension; x++) {
    const [px, py] = transform(x + 0.5, y + 0.5);
    if (!Number.isFinite(px) || !Number.isFinite(py) || px < -2 || py < -2 || px > width + 2 || py > height + 2) return null;
    const ix = Math.min(width - 1, Math.max(0, Math.floor(px))), iy = Math.min(height - 1, Math.max(0, Math.floor(py)));
    matrix[y * dimension + x] = bits[iy * width + ix];
  }
  return matrix;
}

// Galois field GF(256) with the QR polynomial x^8 + x^4 + x^3 + x^2 + 1.
const EXP = new Uint8Array(512), LOG = new Uint8Array(256);
for (let i = 0, x = 1; i < 255; i++) {
  EXP[i] = x; LOG[x] = i;
  x <<= 1;
  if (x & 0x100) x ^= 0x11d;
}
for (let i = 255; i < 512; i++) EXP[i] = EXP[i - 255];
const mul = (a: number, b: number) => a && b ? EXP[LOG[a] + LOG[b]] : 0;
const div = (a: number, b: number) => a ? EXP[(LOG[a] + 255 - LOG[b]) % 255] : 0;
const power = (a: number, e: number) => e === 0 ? 1 : a ? EXP[(LOG[a] * e) % 255] : 0;

function syndromes(codeword: Uint8Array, count: number): Uint8Array {
  const result = new Uint8Array(count);
  for (let j = 0; j < count; j++) {
    let value = 0;
    for (const byte of codeword) value = mul(value, EXP[j]) ^ byte;
    result[j] = value;
  }
  return result;
}

/** Corrects `codeword` in place (data then `ecLength` check bytes). False when beyond repair. */
export function correctErrors(codeword: Uint8Array, ecLength: number): boolean {
  const s = syndromes(codeword, ecLength);
  if (s.every(value => value === 0)) return true;
  let c = [1], b = [1], errors = 0, shift = 1, last = 1;
  for (let i = 0; i < ecLength; i++) {
    let delta = s[i];
    for (let k = 1; k <= errors; k++) delta ^= mul(c[k] ?? 0, s[i - k]);
    if (delta === 0) { shift++; continue; }
    const previous = c.slice();
    const factor = div(delta, last);
    while (c.length < b.length + shift) c.push(0);
    for (let k = 0; k < b.length; k++) c[k + shift] ^= mul(factor, b[k]);
    if (2 * errors <= i) { errors = i + 1 - errors; b = previous; last = delta; shift = 1; } else shift++;
  }
  if (2 * errors > ecLength) return false;
  const n = codeword.length;
  const positions: number[] = [];
  for (let k = 0; k < n; k++) {
    const inverse = EXP[(255 - ((n - 1 - k) % 255)) % 255];
    let value = 0;
    for (let i = c.length - 1; i >= 0; i--) value = mul(value, inverse) ^ c[i];
    if (value === 0) positions.push(k);
  }
  if (positions.length !== errors) return false;
  const omega = new Uint8Array(ecLength);
  for (let i = 0; i < ecLength; i++) {
    let value = 0;
    for (let k = 0; k <= i && k < c.length; k++) value ^= mul(c[k], s[i - k]);
    omega[i] = value;
  }
  for (const k of positions) {
    const degree = (n - 1 - k) % 255;
    const x = EXP[degree], inverse = EXP[(255 - degree) % 255];
    let numerator = 0;
    for (let i = ecLength - 1; i >= 0; i--) numerator = mul(numerator, inverse) ^ omega[i];
    let derivative = 0;
    for (let i = 1; i < c.length; i += 2) derivative ^= mul(c[i], power(inverse, i - 1));
    if (derivative === 0) return false;
    codeword[k] ^= mul(x, div(numerator, derivative));
  }
  return syndromes(codeword, ecLength).every(value => value === 0);
}

function bch(value: number, generator: number, bits: number): number {
  let remainder = value << bits;
  const top = 31 - Math.clz32(generator);
  for (let i = 31 - Math.clz32(remainder); i >= top; i--) if (remainder & (1 << i)) remainder ^= generator << (i - top);
  return (value << bits) | remainder;
}
const FORMATS = Array.from({ length: 32 }, (_, data) => bch(data, 0x537, 10) ^ 0x5412);
const VERSIONS = Array.from({ length: 34 }, (_, i) => bch(i + 7, 0x1f25, 12));
const bitCount = (value: number) => { let n = 0; for (; value; value &= value - 1) n++; return n; };
function closest(codes: number[], ...reads: number[]): number {
  let best = -1, fewest = 4;
  codes.forEach((code, index) => {
    for (const read of reads) {
      const differences = bitCount(code ^ read);
      if (differences < fewest) { fewest = differences; best = index; }
    }
  });
  return best;
}

// Indexed [level][version] with levels L, M, Q, H (from Nayuki's QR Code generator).
const EC_PER_BLOCK = [
  [-1, 7, 10, 15, 20, 26, 18, 20, 24, 30, 18, 20, 24, 26, 30, 22, 24, 28, 30, 28, 28, 28, 28, 30, 30, 26, 28, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30],
  [-1, 10, 16, 26, 18, 24, 16, 18, 22, 22, 26, 30, 22, 22, 24, 24, 28, 28, 26, 26, 26, 26, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28],
  [-1, 13, 22, 18, 26, 18, 24, 18, 22, 20, 24, 28, 26, 24, 20, 30, 24, 28, 28, 26, 30, 28, 30, 30, 30, 30, 28, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30],
  [-1, 17, 28, 22, 16, 22, 28, 26, 26, 24, 28, 24, 28, 22, 24, 24, 30, 28, 28, 26, 28, 30, 24, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30],
];
const BLOCKS = [
  [-1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 4, 4, 4, 4, 4, 6, 6, 6, 6, 7, 8, 8, 9, 9, 10, 12, 12, 12, 13, 14, 15, 16, 17, 18, 19, 19, 20, 21, 22, 24, 25],
  [-1, 1, 1, 1, 2, 2, 4, 4, 4, 5, 5, 5, 8, 9, 9, 10, 10, 11, 13, 14, 16, 17, 17, 18, 20, 21, 23, 25, 26, 28, 29, 31, 33, 35, 37, 38, 40, 43, 45, 47, 49],
  [-1, 1, 1, 2, 2, 4, 4, 6, 6, 8, 8, 8, 10, 12, 16, 12, 17, 16, 18, 21, 20, 23, 23, 25, 27, 29, 34, 34, 35, 38, 40, 43, 45, 48, 51, 53, 56, 59, 62, 65, 68],
  [-1, 1, 1, 2, 4, 4, 4, 5, 6, 8, 8, 11, 11, 16, 16, 18, 16, 19, 21, 25, 25, 25, 34, 30, 32, 35, 37, 40, 42, 45, 48, 51, 54, 57, 60, 63, 66, 70, 74, 77, 81],
];

function alignmentPositions(version: number): number[] {
  if (version === 1) return [];
  const count = Math.floor(version / 7) + 2;
  const step = Math.floor((version * 8 + count * 3 + 5) / (count * 4 - 4)) * 2;
  const result = [6];
  for (let position = 17 + 4 * version - 7; result.length < count; position -= step) result.splice(1, 0, position);
  return result;
}

function rawModules(version: number): number {
  let result = (16 * version + 128) * version + 64;
  if (version >= 2) {
    const count = Math.floor(version / 7) + 2;
    result -= (25 * count - 10) * count - 55;
    if (version >= 7) result -= 36;
  }
  return result;
}

function functionModules(version: number): Uint8Array {
  const dimension = 17 + 4 * version;
  const marks = new Uint8Array(dimension * dimension);
  const region = (left: number, top: number, w: number, h: number) => {
    for (let y = top; y < top + h; y++) marks.fill(1, y * dimension + left, y * dimension + left + w);
  };
  region(0, 0, 9, 9); region(dimension - 8, 0, 8, 9); region(0, dimension - 8, 9, 8);
  const centers = alignmentPositions(version), last = centers.length - 1;
  centers.forEach((cx, xi) => centers.forEach((cy, yi) => {
    if ((xi === 0 && (yi === 0 || yi === last)) || (xi === last && yi === 0)) return;
    region(cx - 2, cy - 2, 5, 5);
  }));
  region(6, 9, 1, dimension - 17); region(9, 6, dimension - 17, 1);
  if (version > 6) { region(dimension - 11, 0, 3, 6); region(0, dimension - 11, 6, 3); }
  return marks;
}

const MASKS: ((row: number, col: number) => boolean)[] = [
  (i, j) => (i + j) % 2 === 0, i => i % 2 === 0, (_, j) => j % 3 === 0, (i, j) => (i + j) % 3 === 0,
  (i, j) => (Math.floor(i / 2) + Math.floor(j / 3)) % 2 === 0, (i, j) => (i * j) % 6 === 0,
  (i, j) => (i * j) % 6 < 3, (i, j) => (i + j + ((i * j) % 3)) % 2 === 0,
];

/** Decodes a sampled module grid (1 = dark): its text, a better version to resample at, or null. */
export function decodeMatrix(matrix: Uint8Array, dimension: number): string | { version: number } | null {
  const normal = readGrid(dimension, (x, y) => matrix[y * dimension + x]);
  // Finder ordering turns a camera reflection into a diagonal transpose.
  // Retry on the small sampled grid without copying the entire photo.
  return normal ?? readGrid(dimension, (x, y) => matrix[x * dimension + y]);
}

function readGrid(dimension: number, get: (x: number, y: number) => number): string | { version: number } | null {
  let first = 0, second = 0;
  for (let i = 0; i < 6; i++) first = (first << 1) | get(i, 8);
  first = (((((first << 1) | get(7, 8)) << 1) | get(8, 8)) << 1) | get(8, 7);
  for (let j = 5; j >= 0; j--) first = (first << 1) | get(8, j);
  for (let j = dimension - 1; j >= dimension - 7; j--) second = (second << 1) | get(8, j);
  for (let i = dimension - 8; i < dimension; i++) second = (second << 1) | get(i, 8);
  const format = closest(FORMATS, first, second);
  if (format < 0) return null;
  const level = [1, 0, 3, 2][format >> 3], mask = MASKS[format & 7];
  const version = (dimension - 17) / 4;
  if (version >= 7) {
    let right = 0, left = 0;
    for (let j = 5; j >= 0; j--) for (let i = dimension - 9; i >= dimension - 11; i--) right = (right << 1) | get(i, j);
    for (let i = 5; i >= 0; i--) for (let j = dimension - 9; j >= dimension - 11; j--) left = (left << 1) | get(i, j);
    const read = closest(VERSIONS, right, left);
    if (read >= 0 && read + 7 !== version) return { version: read + 7 };
  }
  const marks = functionModules(version);
  const total = Math.floor(rawModules(version) / 8);
  const raw = new Uint8Array(total);
  let count = 0, byte = 0, bitsRead = 0, upward = true;
  for (let j = dimension - 1; j > 0; j -= 2) {
    if (j === 6) j--;
    for (let step = 0; step < dimension; step++) {
      const i = upward ? dimension - 1 - step : step;
      for (let col = 0; col < 2; col++) {
        const x = j - col;
        if (marks[i * dimension + x]) continue;
        byte = (byte << 1) | (get(x, i) ^ (mask(i, x) ? 1 : 0));
        if (++bitsRead === 8) {
          if (count < total) raw[count++] = byte;
          bitsRead = 0; byte = 0;
        }
      }
    }
    upward = !upward;
  }
  const blockCount = BLOCKS[level][version], ecLength = EC_PER_BLOCK[level][version];
  const shortBlocks = blockCount - (total % blockCount), shortLength = Math.floor(total / blockCount);
  const blocks = Array.from({ length: blockCount }, (_, index) => ({ data: [] as number[], ec: [] as number[], length: shortLength - ecLength + (index >= shortBlocks ? 1 : 0) }));
  let offset = 0;
  for (let i = 0; i <= shortLength - ecLength; i++) for (const block of blocks) if (i < block.length) block.data.push(raw[offset++]);
  for (let i = 0; i < ecLength; i++) for (const block of blocks) block.ec.push(raw[offset++]);
  const data: number[] = [];
  for (const block of blocks) {
    const codeword = Uint8Array.from([...block.data, ...block.ec]);
    if (!correctErrors(codeword, ecLength)) return null;
    for (let i = 0; i < block.length; i++) data.push(codeword[i]);
  }
  return readSegments(data, version);
}

const ALPHANUMERIC = '0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ $%*+-./:';
function readSegments(data: number[], version: number): string | null {
  let position = 0;
  const available = () => data.length * 8 - position;
  const read = (count: number) => {
    let value = 0;
    for (let i = 0; i < count; i++, position++) value = (value << 1) | ((data[position >> 3] >> (7 - (position & 7))) & 1);
    return value;
  };
  const size = version <= 9 ? 0 : version <= 26 ? 1 : 2;
  const bytes: number[] = [];
  while (available() >= 4) {
    const mode = read(4);
    if (mode === 0) break;
    if (mode === 1) {
      let length = read([10, 12, 14][size]);
      for (; length >= 3; length -= 3) {
        const value = read(10);
        if (value > 999) return null;
        bytes.push(...String(value).padStart(3, '0').split('').map(c => c.charCodeAt(0)));
      }
      if (length === 2) {
        const value = read(7);
        if (value > 99) return null;
        bytes.push(...String(value).padStart(2, '0').split('').map(c => c.charCodeAt(0)));
      } else if (length === 1) {
        const value = read(4);
        if (value > 9) return null;
        bytes.push(48 + value);
      }
    } else if (mode === 2) {
      let length = read([9, 11, 13][size]);
      for (; length >= 2; length -= 2) {
        const value = read(11);
        if (value >= 45 * 45) return null;
        bytes.push(ALPHANUMERIC.charCodeAt(Math.floor(value / 45)), ALPHANUMERIC.charCodeAt(value % 45));
      }
      if (length === 1) {
        const value = read(6);
        if (value >= 45) return null;
        bytes.push(ALPHANUMERIC.charCodeAt(value));
      }
    } else if (mode === 4) {
      const length = read([8, 16, 16][size]);
      if (length * 8 > available()) return null;
      for (let i = 0; i < length; i++) bytes.push(read(8));
    } else if (mode === 7) {
      const first = read(8);
      if ((first & 0x80) !== 0) read((first & 0xc0) === 0x80 ? 8 : 16);
    } else if (mode === 3) read(16);
    else if (mode === 5) continue;
    else if (mode === 9) read(8);
    else return null;
    if (available() < 0) return null;
  }
  const array = Uint8Array.from(bytes);
  try { return new TextDecoder('utf-8', { fatal: true }).decode(array); }
  catch { return String.fromCharCode(...array); }
}
