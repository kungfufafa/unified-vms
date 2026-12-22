import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import QRCode from 'qrcode';
import ts from 'typescript';

const source = readFileSync(new URL('./src/qrDecoder.ts', import.meta.url), 'utf8');
const { outputText } = ts.transpileModule(source, { compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 } });
const { decodeQrCodes, decodeMatrix, luminance } = await import('data:text/javascript,' + encodeURIComponent(outputText));

const levels = ['L', 'M', 'Q', 'H'];
function grid(text, options = {}) {
  const { modules } = QRCode.create(text, { errorCorrectionLevel: 'M', ...options });
  const matrix = new Uint8Array(modules.size * modules.size);
  for (let y = 0; y < modules.size; y++) for (let x = 0; x < modules.size; x++) matrix[y * modules.size + x] = modules.get(y, x) ? 1 : 0;
  return { matrix, size: modules.size };
}
// A photo of the code: white paper, black modules, `scale` pixels each, inside a quiet zone.
function photo(text, { scale = 4, quiet = 4, ...options } = {}) {
  const { matrix, size } = grid(text, options);
  const side = (size + 2 * quiet) * scale;
  const data = new Uint8Array(side * side).fill(235);
  for (let y = 0; y < side; y++) for (let x = 0; x < side; x++) {
    const mx = Math.floor(x / scale) - quiet, my = Math.floor(y / scale) - quiet;
    if (mx >= 0 && my >= 0 && mx < size && my < size && matrix[my * size + mx]) data[y * side + x] = 25;
  }
  return { data, width: side, height: side };
}
// Re-photographs `image` onto a `width`×`height` canvas: `map` takes output to source coordinates.
function warp(image, width, height, map) {
  const data = new Uint8Array(width * height);
  for (let y = 0; y < height; y++) for (let x = 0; x < width; x++) {
    const [sx, sy] = map(x + 0.5, y + 0.5);
    const x0 = Math.floor(sx - 0.5), y0 = Math.floor(sy - 0.5), fx = sx - 0.5 - x0, fy = sy - 0.5 - y0;
    const at = (px, py) => px < 0 || py < 0 || px >= image.width || py >= image.height ? 235 : image.data[py * image.width + px];
    data[y * width + x] = (at(x0, y0) * (1 - fx) + at(x0 + 1, y0) * fx) * (1 - fy) + (at(x0, y0 + 1) * (1 - fx) + at(x0 + 1, y0 + 1) * fx) * fy;
  }
  return { data, width, height };
}
function rotate(image, degrees) {
  const angle = degrees * Math.PI / 180, cos = Math.cos(angle), sin = Math.sin(angle);
  const side = Math.ceil(Math.hypot(image.width, image.height));
  const c = side / 2, ic = image.width / 2;
  return warp(image, side, side, (x, y) => [cos * (x - c) + sin * (y - c) + ic, -sin * (x - c) + cos * (y - c) + ic]);
}
// Maps points of quadrilateral `from` onto `to` (solved as an 8×8 linear system).
function homography(from, to) {
  const rows = [], rhs = [];
  from.forEach(([x, y], i) => {
    const [u, v] = to[i];
    rows.push([x, y, 1, 0, 0, 0, -u * x, -u * y]); rhs.push(u);
    rows.push([0, 0, 0, x, y, 1, -v * x, -v * y]); rhs.push(v);
  });
  for (let c = 0; c < 8; c++) {
    const p = rows.reduce((best, row, r) => r >= c && Math.abs(row[c]) > Math.abs(rows[best][c]) ? r : best, c);
    [rows[c], rows[p]] = [rows[p], rows[c]]; [rhs[c], rhs[p]] = [rhs[p], rhs[c]];
    for (let r = 0; r < 8; r++) if (r !== c) {
      const f = rows[r][c] / rows[c][c];
      for (let k = c; k < 8; k++) rows[r][k] -= f * rows[c][k];
      rhs[r] -= f * rhs[c];
    }
  }
  const [a, b, c, d, e, f, g, k] = rhs.map((value, i) => value / rows[i][i]);
  return (x, y) => { const z = g * x + k * y + 1; return [(a * x + b * y + c) / z, (d * x + e * y + f) / z]; };
}
let seed = 7;
const random = () => ((seed = (seed * 1103515245 + 12345) % 2147483648) / 2147483648);

test('every version, error correction level and mask decodes from its module grid', () => {
  for (let version = 1; version <= 40; version++) for (const level of levels) {
    const text = `V${version}${level}`;
    const { matrix, size } = grid(text, { version, errorCorrectionLevel: level });
    assert.equal(decodeMatrix(matrix, size), text, `version ${version} ${level}`);
  }
  for (const version of [2, 7]) for (let maskPattern = 0; maskPattern < 8; maskPattern++) {
    const { matrix, size } = grid('www.hik-connect.com\nX12345678', { version, maskPattern });
    assert.equal(decodeMatrix(matrix, size), 'www.hik-connect.com\nX12345678', `mask ${maskPattern}`);
  }
});

test('numeric, alphanumeric, byte and UTF-8 segments decode to the original text', () => {
  for (const text of ['0123456789012345', 'HTTP://EASY4IP.COM/SN', '{SN:5TEST00ABC10042,SC:LC123456}', 'Kamera teras ✓ 東京', 'MIXED 12345678901234 lower']) {
    const { matrix, size } = grid(text);
    assert.equal(decodeMatrix(matrix, size), text);
  }
});

test('damaged modules are repaired and too much damage is refused', () => {
  const text = '{SN:7TEST00IMOU1042,DT:IPC-C22EP-imou,SC:AB123456,NC:005}';
  const { matrix, size } = grid(text, { version: 5, errorCorrectionLevel: 'M' });
  const damaged = matrix.slice();
  for (let y = 12; y < 15; y++) for (let x = 20; x < 24; x++) damaged[y * size + x] ^= 1;
  assert.equal(decodeMatrix(damaged, size), text);
  const ruined = matrix.slice();
  for (let y = 10; y < 28; y++) for (let x = 10; x < 28; x++) ruined[y * size + x] ^= 1;
  assert.equal(decodeMatrix(ruined, size), null);
});

test('photos decode at any scale, rotation and version', () => {
  for (const scale of [2, 3, 5, 9]) assert.deepEqual(decodeQrCodes(photo('X12345678', { scale })), ['X12345678'], `scale ${scale}`);
  const label = photo('www.ezvizlife.com\nY87654321\nABCDEF\nCS-CAMERA', { scale: 6 });
  for (const degrees of [90, 180, 270, 12, 33, 45, 61]) assert.deepEqual(decodeQrCodes(rotate(label, degrees)), ['www.ezvizlife.com\nY87654321\nABCDEF\nCS-CAMERA'], `${degrees}°`);
  for (const version of [1, 2, 4, 6, 7, 10, 14, 20, 27, 33, 40]) {
    const text = `version ${version}`;
    assert.deepEqual(decodeQrCodes(photo(text, { version, scale: 3 })), [text], `version ${version}`);
  }
});

test('tilted, noisy and unevenly lit photos still decode', () => {
  const text = '{SN:5TEST00ABC10042,DT:IPC-A22EP,SC:XX112233,NC:01}';
  const flat = photo(text, { scale: 7 });
  // A camera held below and to the side of the label: the far edge looks narrower.
  const w = flat.width, h = flat.height;
  const tilted = warp(flat, 560, 560, homography([[110, 90], [430, 120], [470, 470], [70, 450]], [[0, 0], [w, 0], [w, h], [0, h]]));
  assert.deepEqual(decodeQrCodes(tilted), [text]);
  for (const [version, quad] of [[3, [[170, 100], [390, 100], [500, 480], [60, 480]]], [6, [[150, 80], [420, 140], [500, 500], [40, 470]]], [15, [[150, 80], [420, 140], [500, 500], [40, 470]]]]) {
    const label = `label v${version}`, image = photo(label, { version, scale: Math.max(2, Math.round(560 / (25 + 4 * version))) });
    const steep = warp(image, 560, 560, homography(quad, [[0, 0], [image.width, 0], [image.width, image.height], [0, image.height]]));
    assert.deepEqual(decodeQrCodes(steep), [label], `steep v${version}`);
  }
  const rough = { ...flat, data: flat.data.map((value, i) => {
    const x = i % flat.width;
    return Math.max(0, Math.min(255, value * (0.55 + 0.45 * x / flat.width) + (random() - 0.5) * 60));
  }) };
  assert.deepEqual(decodeQrCodes(rough), [text]);
});

test('every label in the photo is reported, and blur or noise reads as nothing', () => {
  const one = photo('X12345678', { scale: 5 }), two = photo('https://www.hik-connect.com/download', { scale: 5 });
  const width = one.width + two.width + 40, height = Math.max(one.height, two.height) + 20;
  const both = new Uint8Array(width * height).fill(235);
  for (const [image, left] of [[one, 10], [two, one.width + 30]])
    for (let y = 0; y < image.height; y++) both.set(image.data.subarray(y * image.width, (y + 1) * image.width), (y + 10) * width + left);
  assert.deepEqual(decodeQrCodes({ data: both, width, height }).sort(), ['X12345678', 'https://www.hik-connect.com/download'].sort());

  const radius = 9;
  const blurred = new Uint8Array(one.data.length);
  for (let y = 0; y < one.height; y++) for (let x = 0; x < one.width; x++) {
    let sum = 0, n = 0;
    for (let dy = -radius; dy <= radius; dy++) for (let dx = -radius; dx <= radius; dx++) {
      const px = x + dx, py = y + dy;
      if (px >= 0 && py >= 0 && px < one.width && py < one.height) { sum += one.data[py * one.width + px]; n++; }
    }
    blurred[y * one.width + x] = sum / n;
  }
  assert.deepEqual(decodeQrCodes({ data: blurred, width: one.width, height: one.height }), []);
  const static_ = Uint8Array.from({ length: 400 * 300 }, () => random() < 0.5 ? 20 : 230);
  assert.deepEqual(decodeQrCodes({ data: static_, width: 400, height: 300 }), []);
  assert.deepEqual(decodeQrCodes({ data: new Uint8Array(10 * 10), width: 10, height: 10 }), []);
});

test('RGBA pixels convert to luminance', () => {
  const { data } = luminance(Uint8ClampedArray.from([255, 255, 255, 255, 0, 0, 0, 255, 100, 200, 40, 255]), 3, 1);
  assert.deepEqual([...data], [255, 0, 135]);
});

test('mirrored camera photos preserve the exact label', () => {
  for (const version of [2, 7, 15]) {
    const text = 'UVMS-123456789';
    const image = photo(text, { version, scale: 5 });
    const data = image.data.map((_, i) => image.data[i + image.width - 1 - 2 * (i % image.width)]);
    assert.deepEqual(decodeQrCodes({ ...image, data }), [text], 'version ' + version);
  }
});
