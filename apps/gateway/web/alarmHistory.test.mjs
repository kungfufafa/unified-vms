import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import ts from 'typescript';

const source = readFileSync(new URL('./src/alarmUtils.ts', import.meta.url), 'utf8');
const { outputText } = ts.transpileModule(source, { compilerOptions: { module: ts.ModuleKind.ESNext } });
const { alarmFilter, alarmPlayback, clock, clockMinute, siteTime } = await import('data:text/javascript,' + encodeURIComponent(outputText));

test('history filters use UTC bounds and keep an explicit unacknowledged filter', () => {
  const fields = new FormData();
  for (const [name, value] of Object.entries({ from: '2026-12-20T23:00', site: 'hq', camera: 'hall', kind: 'motion', ack: 'no' })) fields.set(name, value);
  assert.deepEqual(alarmFilter(fields), {
    from: '2026-12-20T23:00:00.000Z', to: undefined, site_id: 'hq',
    channel_id: 'hall', kind: 'motion', acknowledged: false,
  });
});

test('site time crosses midnight without changing the exact playback window', () => {
  const at = '2026-12-20T23:59:50Z';
  const local = siteTime(at, 'Asia/Jakarta');
  assert.notEqual(local, siteTime(at, 'UTC'));
  assert.match(local, /GMT\+7/);
  assert.deepEqual(alarmPlayback(at), {
    start: '2026-12-20T23:59:20.000Z', end: '2026-12-21T00:00:20.000Z',
  });
});

test('site time falls back to labeled UTC for unsupported time zones', () => {
  const at = '2026-12-20T23:59:50Z';
  const fallback = siteTime(at, 'Unsupported/Timezone');
  assert.equal(fallback, siteTime(at, 'UTC'));
  assert.match(fallback, /\bUTC\b/);
});

test('notification windows preserve minute values and end-of-day midnight', () => {
  for (const minute of [0, 561, 1439, 1440]) assert.equal(clockMinute(clock(minute)), minute);
  assert.equal(clock(NaN), '');
});
