import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { runInNewContext } from 'node:vm';

test('device offline and recovery pushes replace each other and open Live Alarms', async () => {
  const handlers = new Map();
  const shown = [];
  const opened = [];
  const self = {
    addEventListener: (type, handler) => handlers.set(type, handler),
    registration: { showNotification: async (_title, options) => shown.push(options) },
    location: { origin: 'https://gateway.example' },
    clients: { matchAll: async () => [], openWindow: async url => opened.push(url) },
  };
  runInNewContext(readFileSync(new URL('./public/sw.js', import.meta.url), 'utf8'), { self, URL });
  let pending;
  const waitUntil = work => { pending = work; };
  for (const kind of ['Device offline', 'Device recovered']) {
    handlers.get('push')({ data: { json: () => ({ device_id: 'recorder', device_name: 'Office NVR', kind }) }, waitUntil });
    await pending;
    assert.equal(shown.at(-1).body, `${kind}: Office NVR`);
    assert.equal(shown.at(-1).tag, 'health:recorder');
  }
  handlers.get('notificationclick')({ notification: { data: shown.at(-1).data, close() {} }, waitUntil });
  await pending;
  assert.equal(opened[0], 'https://gateway.example/?view=alarms');

  handlers.get('push')({ data: { json: () => ({ channel_id: 'entry', kind: 'Motion' }) }, waitUntil });
  await pending;
  assert.equal(shown.at(-1).body, 'Motion');
  handlers.get('notificationclick')({ notification: { data: shown.at(-1).data, close() {} }, waitUntil });
  await pending;
  assert.equal(opened[1], 'https://gateway.example/?alarm=entry');
});
