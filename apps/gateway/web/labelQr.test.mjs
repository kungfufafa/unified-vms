import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { gzipSync } from 'node:zlib';
import QRCode from 'qrcode';
import ts from 'typescript';

const load = file => {
  const { outputText } = ts.transpileModule(readFileSync(new URL(file, import.meta.url), 'utf8'), { compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 } });
  return import('data:text/javascript,' + encodeURIComponent(outputText));
};
const { readLabel, readPayload, maskSerial, sameSerial, matchesLabel, validSerial } = await load('./src/labelQr.ts');
const { decodeQrCodes } = await load('./src/qrDecoder.ts');

const serials = async (payload, brand) => {
  const found = new Map();
  await readPayload(payload, brand, found);
  return [...found];
};
// A label photo: each payload a QR code, side by side on white.
function photo(...payloads) {
  const codes = payloads.map(text => QRCode.create(text, { errorCorrectionLevel: 'M' }).modules);
  const scale = 4, quiet = 4;
  const width = codes.reduce((sum, code) => sum + (code.size + 2 * quiet) * scale, 0);
  const height = Math.max(...codes.map(code => (code.size + 2 * quiet) * scale));
  const data = new Uint8Array(width * height).fill(240);
  let left = 0;
  for (const code of codes) {
    for (let y = 0; y < code.size * scale; y++) for (let x = 0; x < code.size * scale; x++)
      if (code.get(Math.floor(y / scale), Math.floor(x / scale))) data[(y + quiet * scale) * width + left + quiet * scale + x] = 20;
    left += (code.size + 2 * quiet) * scale;
  }
  return { data, width, height };
}
const scan = (image, brand) => readLabel(decodeQrCodes(image), brand);

test('label photos of each brand give the serial, and only Imou keeps its safety code', async () => {
  for (const [brand, payload, serial, code] of [
    ['dahua', '{SN:5TEST00ABC10042,DT:IPC-A22EP,SC:XX112233,NC:01}', '5TEST00ABC10042', undefined],
    ['imou', '{SN:7TEST00IMOU1042,DT:IPC-C22EP-imou,SC:AB123456,NC:005}', '7TEST00IMOU1042', 'AB123456'],
    ['hikvision', 'www.hik-connect.com\r\nX12345678', 'X12345678', undefined],
    ['ezviz', 'www.ezvizlife.com\nY87654321\nABCDEF\nCS-CAMERA', 'Y87654321', undefined],
  ]) {
    const outcome = await scan(photo(payload), brand);
    assert.deepEqual(outcome, { kind: 'found', label: code ? { serial, code } : { serial } }, brand);
  }
});

test('download codes are skipped, two serials are refused and another brand is named', async () => {
  assert.deepEqual(await scan(photo('X12345678', 'https://www.hik-connect.com/download'), 'hikvision'), { kind: 'found', label: { serial: 'X12345678' } });
  assert.deepEqual(await scan(photo('X12345678', 'www.hik-connect.com X12345678'), 'hikvision'), { kind: 'found', label: { serial: 'X12345678' } });
  assert.deepEqual(await scan(photo('X12345678', 'X12345679'), 'hikvision'), { kind: 'multiple' });
  assert.deepEqual(await scan(photo('www.hik-connect.com\r\nX12345678'), 'dahua'),
    { kind: 'other-brand', matches: [{ brand: 'hikvision', label: { serial: 'X12345678' } }] });
  assert.deepEqual(await scan(photo('https://www.hik-connect.com/download'), 'hikvision'), { kind: 'none' });
  assert.deepEqual(await readLabel([], 'imou'), { kind: 'none' });
});

test('two different vendor labels cannot silently select one device', async () => {
  const mixed = photo('www.hik-connect.com X12345678', 'www.ezvizlife.com Y87654321');
  for (const brand of ['hikvision', 'ezviz', 'dahua', 'imou']) {
    assert.deepEqual(await scan(mixed, brand), { kind: 'multiple' }, brand);
  }
});

test('a matching serial cannot override another known brand', () => {
  const label = { serial: 'X12345678' };
  const matches = (vendor, serial) => matchesLabel({ vendor, serial }, 'hikvision', label);
  assert.ok(matches('hikvision', 'x12345678'));
  assert.ok(matches(null, 'X12345678'));
  assert.ok(!matches('ezviz', 'X12345678'));
  assert.ok(!matches('hikvision', '12345678'));
  assert.ok(!matches(null, null));
});

test('the serial in a DMSS device card is read, never its password', async () => {
  const card = json => gzipSync(Buffer.from(json)).toString('base64');
  for (const [json, expected] of [
    ['[{"deviceType":0,"ip":"5TEST00ABC10042","port":"37777","deviceName":"Toko","userName":"admin","passWord":"secret"}]', ['5TEST00ABC10042']],
    ['[{"ip":"192.168.1.108","port":"37777"}]', []],
    ['[{"ip":"1234567890"}]', []],
    ['{"sn":"5TEST00ABC10042"}', []],
    ['null', []],
  ]) {
    const found = await serials(card(json), 'imou');
    assert.deepEqual(found.map(([serial]) => serial), expected, json);
    assert.doesNotMatch(JSON.stringify(found), /secret/);
  }
  assert.deepEqual(await serials('H4sIAAAA-not-a-card', 'dahua'), []);
  assert.deepEqual(await serials(card('x'.repeat(70 * 1024)), 'dahua'), []);
});

test('structured codes give only their named serial fields', async () => {
  for (const [payload, expected] of [
    ['{"SN":"5TEST00ABC10042","SC":"LC123456"}', '5TEST00ABC10042'],
    ['https://www.imoulife.com/add?deviceSerial=5TEST00ABC10042&code=LC123456', '5TEST00ABC10042'],
    ['https://example.org/add?sn=5TEST00ABC10042', undefined],
    ['https://imoulife.com.other.test/?sn=5TEST00ABC10042', undefined],
    ['www.hik-connect.com X12345678', undefined],
    ['{SC:LC123456,DT:TEST12345}', undefined],
    ['ABCDEF', undefined],
  ]) assert.deepEqual(await serials(payload, 'dahua'), expected ? [[expected, undefined]] : [], payload);
});

test('an Imou safety code is kept only when it is valid and the label is Imou', async () => {
  for (const [payload, brand, code] of [
    ['{"SN":"5TEST00ABC10042","SC":"LC123456"}', 'imou', 'LC123456'],
    ['{SC:lc123456,SN:5TEST00ABC10042}', 'imou', 'lc123456'],
    ['{SN:5TEST00ABC10042,DT:IPC-C22EP}', 'imou', undefined],
    ['{SN:5TEST00ABC10042,SC:a b}', 'imou', undefined],
    ['{SN:5TEST00ABC10042,SC:}', 'imou', undefined],
    ['{SN:5TEST00ABC10042,SC:LC123456}', 'dahua', undefined],
  ]) assert.deepEqual(await serials(payload, brand), [['5TEST00ABC10042', code]], payload);
});

test('serials are masked for display and matched exactly', () => {
  assert.equal(maskSerial('5TEST00ABC10042'), '••••••••••0042');
  assert.equal(maskSerial('X12345678'), '•••••5678');
  assert.equal(maskSerial('AB12'), '••••');
  assert.ok(sameSerial(' x12345678 ', 'X12345678'));
  assert.ok(!sameSerial('DS-2CD2143G0-I20190101AAWRX12345678', 'X12345678'));
  assert.ok(!sameSerial('', ''));
  assert.ok(!sameSerial(null, 'X12345678'));
  assert.ok(validSerial('5TEST-00ABC'));
  assert.ok(!validSerial('5TEST 00ABC'));
  assert.ok(!validSerial('A'.repeat(51)));
});
