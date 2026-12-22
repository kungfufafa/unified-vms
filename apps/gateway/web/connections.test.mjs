import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import ts from 'typescript';

const compile = file => ts.transpileModule(readFileSync(new URL(file, import.meta.url), 'utf8'), { compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 } }).outputText;
const url = source => 'data:text/javascript,' + encodeURIComponent(source);
const apiUrl = url(compile('./src/api.ts').replace("'./telemetry'", JSON.stringify(url(compile('./src/telemetry.ts')))));
const { ApiError } = await import(apiUrl);
const connections = await import(url(compile('./src/connections.ts').replace("'./api'", JSON.stringify(apiUrl))));
const { loadOptions, p2pFor, localFor, discover, testConnection, previewChannel, saveConnection, cancelTicket, classify, stopsBatch, runInOrder,
  videoCheck, suggestName, saveDraft, readDraft, clearDraft, lastSite, classicSetup, setClassicSetup } = connections;

const uuid = /^[\da-f]{8}-[\da-f]{4}-4[\da-f]{3}-[89ab][\da-f]{3}-[\da-f]{12}$/;
const tick = () => new Promise(resolve => setTimeout(resolve, 0));
const memory = () => { const map = new Map(); return { getItem: key => map.get(key) ?? null, setItem: (key, value) => map.set(key, String(value)), removeItem: key => map.delete(key), map }; };

test('a catalog refresh keeps newly saved cameras off the free wall across reloads in this tab', () => {
  const { readOffWall, rememberOffWall } = connections;
  const storage = memory();
  const id = '7942e115-9034-412a-b0cd-26bfb67a0171';
  rememberOffWall('operator', new Set([id, 'rtsp://private@host/path']), storage);
  assert.deepEqual([...readOffWall('operator', storage)], [id]);
  assert.equal(readOffWall('other', storage).size, 0);
  assert.doesNotMatch([...storage.map.values()].join(), /private/);
  rememberOffWall('operator', new Set(), storage);
  assert.equal(storage.map.size, 0);
  assert.equal(readOffWall('operator', null).size, 0);
});

test('options come from the gateway; P2P is offered only where it says so', async t => {
  t.mock.method(globalThis, 'fetch', async url => {
    assert.equal(url, '/api/connections/options');
    return Response.json([
      { brand: 'hikvision', account: 'unverified', account_reason: 'Not verified', local: 'ISAPI and RTSP', p2p: null },
      { brand: 'dahua', account: 'unverified', account_reason: 'DMSS import isn’t available', local: 'CGI and RTSP', p2p: null },
      { brand: 'imou', account: 'unverified', account_reason: '', local: null, p2p: 'Imou P2P' },
      { brand: 'unknown', account: 'ok', account_reason: '', local: 'x', p2p: 'x' },
    ]);
  });
  const options = await loadOptions();
  assert.deepEqual(options.map(option => option.brand), ['hikvision', 'dahua', 'imou']);
  assert.equal(p2pFor(options, 'dahua'), null);
  assert.equal(p2pFor(options, 'imou'), 'Imou P2P');
  assert.equal(p2pFor(null, 'dahua'), null, 'unknown options never offer P2P');
  assert.equal(localFor(options, 'hikvision'), 'ISAPI and RTSP');
  assert.equal(localFor(options, 'imou'), null);
  assert.equal(localFor(null, 'ezviz'), 'Local network');
  assert.equal(localFor(options, 'onvif'), 'Local network');
});

test('an older gateway is told apart from a failing one', async t => {
  t.mock.method(globalThis, 'fetch', async () => Response.json({ error: 'Not found.' }, { status: 404 }));
  assert.equal(await loadOptions(), 'legacy');
  t.mock.method(globalThis, 'fetch', async () => Response.json({ error: 'Gateway operation failed; check the server log.' }, { status: 500 }));
  await assert.rejects(loadOptions(), error => error instanceof ApiError && error.status === 500);
});

test('discovery keeps the serial a device reports, and the test sends exactly the form', async t => {
  t.mock.method(globalThis, 'fetch', async (url, options) => {
    if (url === '/api/devices/discover') return Response.json([
      { address: '192.168.1.64', model: 'DS-7608NI', vendor: 'hikvision', serial: 'DS-7608NI0120190101AAWRX12345678' },
      { address: '192.168.1.108', model: null, vendor: null },
      { address: '', model: 'x', vendor: 'dahua' },
    ]);
    assert.equal(url, '/api/connections/test');
    const { attempt_id, ...form } = JSON.parse(options.body);
    assert.match(attempt_id, uuid);
    assert.deepEqual(form, { site_id: 's', name: 'NVR', brand: 'hikvision', mode: 'local', host: '192.168.1.64', username: 'admin', password: 'pw' });
    return Response.json({ ticket: 't1', duplicate: 'Lobby NVR', name: 'NVR', management_refused: false, model: 'DS-7608NI', channels: [{ index: 1, name: 'Gate' }, { index: 2 }], rtsp: 'Verified', warnings: ['Sub stream off'] });
  });
  assert.deepEqual(await discover(), [
    { address: '192.168.1.64', model: 'DS-7608NI', vendor: 'hikvision', serial: 'DS-7608NI0120190101AAWRX12345678' },
    { address: '192.168.1.108', model: null, vendor: null, serial: null },
  ]);
  const tested = await testConnection({ site_id: 's', name: 'NVR', brand: 'hikvision', mode: 'local', host: '192.168.1.64', username: 'admin', password: 'pw' });
  assert.deepEqual(tested, { ticket: 't1', managementRefused: false, duplicate: 'Lobby NVR', name: 'NVR', model: 'DS-7608NI', channels: [{ index: 1, name: 'Gate' }, { index: 2, name: 'Channel 2' }], rtsp: 'Verified', warnings: ['Sub stream off'] });
});

test('pagehide releases an in-flight check immediately, even before fetch settles', async t => {
  const calls = [];
  let fail;
  t.mock.method(globalThis, 'fetch', (url, options) => {
    calls.push({ url, body: JSON.parse(options.body), keepalive: options.keepalive });
    if (url === '/api/connections/test') return new Promise((_, reject) => { fail = reject; });
    return Promise.resolve(new Response(null, { status: 204 }));
  });
  const stop = new AbortController();
  const work = testConnection({ host: '127.0.0.1' }, stop.signal);
  stop.abort();
  const sentBeforeUnload = calls.slice(1);
  fail(stop.signal.reason);
  await assert.rejects(work, { name: 'AbortError' });
  assert.deepEqual(sentBeforeUnload, [
    { url: '/api/connections/cancel', body: { attempt_id: calls[0].body.attempt_id }, keepalive: true },
  ]);
  await assert.rejects(testConnection({}, stop.signal), { name: 'AbortError' });
  assert.equal(calls.length, 2);
});

test('a test stopped or cut off before its answer is read is released once, by its attempt', async t => {
  // Plain-HTTP LAN pages have no crypto.randomUUID.
  t.mock.method(globalThis.crypto, 'randomUUID', () => { throw new TypeError('crypto.randomUUID is not a function'); });
  for (const method of ['log', 'info', 'warn', 'error']) t.mock.method(console, method, () => assert.fail(`console.${method} during a connection test`));
  const form = { site_id: 's', name: 'NVR', brand: 'hikvision', mode: 'local', host: '192.168.1.64', username: 'admin', password: 'pw' };
  const offline = () => Promise.reject(new TypeError('Failed to fetch'));
  const released = () => new Response(null, { status: 204 });
  const scenarios = {
    'stopped before the gateway answered': {
      test: ({ signal }) => new Promise((_, reject) => signal.addEventListener('abort', () => reject(signal.reason))),
      cancel: released,
    },
    'stopped while the ticket was arriving': {
      test: ({ signal }) => new Response(new ReadableStream({
        start(body) {
          body.enqueue(new TextEncoder().encode('{"ticket":"t'));
          signal.addEventListener('abort', () => body.error(signal.reason));
        },
      }), { headers: { 'Content-Type': 'application/json' } }),
      cancel: released,
    },
    'cut off by the network': { test: offline, cancel: offline },
  };
  const attempts = new Set();
  for (const [name, gateway] of Object.entries(scenarios)) {
    const calls = [];
    t.mock.method(globalThis, 'fetch', async (url, options) => {
      calls.push({ url, body: JSON.parse(options.body), keepalive: options.keepalive === true });
      return url === '/api/connections/test' ? gateway.test(options) : gateway.cancel();
    });
    const stop = new AbortController();
    const failure = testConnection(form, stop.signal).then(() => null, error => error);
    await tick();
    stop.abort();
    const error = await failure;
    assert.ok(error && !(error instanceof ApiError), name);
    await tick();
    const [test, ...rest] = calls;
    assert.match(test.body.attempt_id, uuid, name);
    attempts.add(test.body.attempt_id);
    assert.deepEqual(rest, [{ url: '/api/connections/cancel', body: { attempt_id: test.body.attempt_id }, keepalive: true }], name);
  }
  assert.equal(attempts.size, 3, 'each test has its own attempt');

  // A gateway answer settles the attempt: a refusal leaves nothing behind, and a ticket is the caller's to release.
  const calls = [];
  let answer = () => Response.json({ error: 'Login rejected.', device_problem: { kind: 'credentials_rejected' } }, { status: 502 });
  t.mock.method(globalThis, 'fetch', async (url, options) => {
    calls.push([url, JSON.parse(options.body)]);
    return url === '/api/connections/test' ? answer() : new Response(null, { status: 204 });
  });
  await assert.rejects(testConnection(form), error => error instanceof ApiError && error.status === 502);
  answer = () => Response.json({ ticket: 't9', channels: [] });
  const stop = new AbortController();
  const tested = await testConnection(form, stop.signal);
  stop.abort();
  cancelTicket(tested.ticket);
  await tick();
  assert.deepEqual(calls.map(([url]) => url), ['/api/connections/test', '/api/connections/test', '/api/connections/cancel']);
  assert.deepEqual(calls[2][1], { ticket: 't9' });
});

test('preview returns only a JPEG, inventory consent is explicit and cancel survives unload', async t => {
  const calls = [];
  t.mock.method(globalThis, 'fetch', async (url, options) => {
    calls.push([url, options.body, options.keepalive]);
    if (url === '/api/connections/preview') return JSON.parse(options.body).index === 1
      ? new Response(new Uint8Array([0xff, 0xd8, 0xff]), { headers: { 'Content-Type': 'image/jpeg' } })
      : new Response('<html>', { headers: { 'Content-Type': 'text/html' } });
    if (url === '/api/connections/save') return Response.json({ device: { id: 'd1', name: 'NVR' }, record: {}, channels: [{ id: 'c1', index: 1, name: 'Gate' }, { id: 'c2', index: 2 }] }, { status: 201 });
    return new Response(null, { status: 204 });
  });
  assert.equal((await previewChannel('t1', 1)).size, 3);
  await assert.rejects(previewChannel('t1', 2), /wasn’t a picture/);
  assert.deepEqual(await saveConnection('t1'), { device: { id: 'd1', name: 'NVR' }, channels: [{ id: 'c1', index: 1, name: 'Gate' }, { id: 'c2', index: 2, name: undefined }] });
  await saveConnection('t2', { inventoryOnly: true });
  cancelTicket('t1');
  await new Promise(resolve => setTimeout(resolve, 0));
  assert.deepEqual(calls.map(([url, body]) => [url, JSON.parse(body)]), [
    ['/api/connections/preview', { ticket: 't1', index: 1 }], ['/api/connections/preview', { ticket: 't1', index: 2 }],
    ['/api/connections/save', { ticket: 't1' }], ['/api/connections/save', { ticket: 't2', inventory_only: true }],
    ['/api/connections/cancel', { ticket: 't1' }],
  ]);
  assert.equal(calls.at(-1)[2], true);
});

test('failures that could cost a password stop the batch; network trouble does not', () => {
  const error = (status, text, certificate) => new ApiError(status, text, certificate);
  for (const [failure, value] of [
    ['rejected', error(502, 'device rejected credentials')],
    ['rejected', error(502, 'the device rejected the username or password; 2 tries left')],
    ['rejected', error(502, 'the device refused the username or password for P2P')],
    ['rejected', error(502, 'ONVIF rejected the credentials')],
    ['locked', error(502, 'the device is blocking this computer after too many wrong passwords')],
    ['unreachable', error(504, 'timed out: probe')],
    ['unreachable', error(502, 'network error: no route to host')],
    ['certificate', error(502, 'HTTPS certificate needs trust. SHA-256: ab', { presented: 'ab' })],
    ['access', error(502, 'the account may not use /ISAPI/System (HTTP 403)')],
    ['forbidden', error(403, 'permission denied: manage_device on global')],
    ['session', error(401, 'not signed in or session expired')],
    ['limit', error(503, 'resource limit reached: 32 pending connection tests')],
    ['invalid', error(400, 'invalid input: host is required')],
    ['missing', error(404, 'Not found.')],
    ['offline', new TypeError('Failed to fetch')],
    ['other', error(502, 'device protocol error: unexpected answer')],
  ]) assert.equal(classify(value), failure, value.message);
  assert.equal(classify(error(404, 'Not found.'), true), 'expired');
  assert.equal(classify(error(404, 'connection test expired'), true), 'expired');
  assert.notEqual(classify(error(404, 'Video stream unavailable.'), true), 'expired');
  for (const failure of ['rejected', 'locked', 'forbidden', 'session', 'limit', 'offline', 'other']) assert.ok(stopsBatch(failure), failure);
  for (const failure of ['unreachable', 'certificate', 'access', 'invalid', 'wrong-brand']) assert.ok(!stopsBatch(failure), failure);
});

test('the gateway can stop a batch on device lockout regardless of the error language', async t => {
  for (const [kind, expected] of [['locked', 'locked'], ['credentials_rejected', 'rejected']]) {
    t.mock.method(globalThis, 'fetch', async () => Response.json({ error: 'Login ditolak.', device_problem: { kind } }, { status: 502 }));
    await assert.rejects(testConnection({}), error => classify(error) === expected && stopsBatch(classify(error)));
  }
});

test('a batch tests one device at a time and stops at the first rejection', async () => {
  const sent = [], reports = [];
  const answers = { a: () => 'ok-a', b: () => { throw new ApiError(504, 'timed out'); }, c: () => { throw new ApiError(502, 'device rejected credentials'); }, d: () => 'ok-d' };
  const result = await runInOrder(['a', 'b', 'c', 'd'], async item => { sent.push(item); return answers[item](); }, (index, outcome) => reports.push([index, outcome.ok ? outcome.value : outcome.failure]));
  assert.deepEqual(sent, ['a', 'b', 'c']);
  assert.deepEqual(reports, [[0, 'ok-a'], [1, 'unreachable'], [2, 'rejected']]);
  assert.deepEqual(result, { stoppedAt: 2, failure: 'rejected' });
  const controller = new AbortController();
  controller.abort();
  assert.deepEqual(await runInOrder(['a'], async () => assert.fail('aborted batches send nothing'), () => {}, controller.signal), { stoppedAt: 0 });
});

test('the video check never claims a picture', () => {
  for (const value of ['Verified', 'CredentialsRejected', 'UnsupportedAuth', 'Unreachable', 'NotChecked', 'Anything']) {
    assert.doesNotMatch(videoCheck(value).text, /\b(is live|live now|works|working|playing|connected)\b/i);
  }
  assert.equal(videoCheck('Verified').tone, 'ok');
  assert.equal(suggestName('dahua', '192.168.1.108'), 'Dahua 108');
  assert.equal(suggestName('hikvision', 'nvr.local', 'DS-7608NI'), 'DS-7608NI nvr.local');
});

test('drafts keep progress but never a secret, and expire', () => {
  const storage = memory();
  saveDraft({ user: 'u1', savedAt: 1000, step: 'connect', method: 'discover', brand: 'dahua', siteId: 's1',
    password: 'secret', ticket: 'tk', serial: '5TEST00ABC10042',
    targets: [{ address: '192.168.1.108', brand: 'dahua', name: 'Gate', model: null, password: 'secret', code: 'AB123456' }] }, storage);
  assert.doesNotMatch([...storage.map.values()].join(), /secret|tk|5TEST|AB123456/);
  assert.deepEqual(readDraft('u1', 2000, storage), { user: 'u1', savedAt: 1000, step: 'connect', method: 'discover', brand: 'dahua', siteId: 's1',
    targets: [{ address: '192.168.1.108', brand: 'dahua', name: 'Gate', model: null }] });
  assert.equal(readDraft('u2', 2000, storage), null, 'another person');
  assert.equal(readDraft('u1', 1000 + 31 * 60 * 1000, storage), null, 'expired');
  storage.setItem('uvms-connect-draft', '{"user":"u1","savedAt":1000,"step":"review","method":"discover"}');
  assert.equal(readDraft('u1', 2000, storage), null, 'unknown step');
  storage.setItem('uvms-connect-draft', 'not json');
  assert.equal(readDraft('u1', 2000, storage), null);
  clearDraft(storage);
  assert.equal(storage.map.size, 0);
});

test('an address pasted into the wizard cannot persist a password, a signed URL or a label', () => {
  const storage = memory();
  const draft = { user: 'u', savedAt: 1000, step: 'connect', method: 'address', siteId: 's', brand: 'onvif' };
  for (const address of ['rtsp://operator:private@camera.local/live', 'operator:private@camera.local',
    'camera.local?token=private', 'camera.local#private', 'https%3A%2F%2Fprivate', 'rtsp://private']) {
    const value = { ...draft, targets: [{ address, brand: 'onvif', name: 'Gate', model: null }] };
    saveDraft(value, storage);
    assert.doesNotMatch([...storage.map.values()].join(), /private/);
    storage.setItem('uvms-connect-draft', JSON.stringify(value));
    assert.deepEqual(readDraft('u', 1001, storage)?.targets, []);
    assert.doesNotMatch([...storage.map.values()].join(), /private/, 'remove unsafe legacy fields');
  }
  for (const method of ['serial', 'qr', 'account']) {
    saveDraft({ ...draft, method, targets: [{ address: 'private12345', brand: 'imou', name: 'Imou', model: null }] }, storage);
    assert.doesNotMatch([...storage.map.values()].join(), /private/);
  }
  saveDraft({ ...draft, targets: [{ address: 'camera.local', name: 'https://private@camera.local', model: 'Cam?key=private', brand: 'onvif' }] }, storage);
  assert.doesNotMatch([...storage.map.values()].join(), /private/);
});

test('resuming a device preserves its HTTPS and port choices and discards paths and other fields', () => {
  const storage = memory();
  const network = { http: '8443', rtsp: '8554', https: true };
  for (const address of ['nvr-1.local', '192.168.3.9', '2001:db8::2', '[2001:db8::2]']) {
    saveDraft({ user: 'u', savedAt: 1000, step: 'connect', method: 'address', siteId: 's', brand: 'onvif',
      targets: [{ address, name: 'Front', brand: 'onvif', model: null }],
      network: { ...network, live: '/live?key=private', sub: '/private' } }, storage);
    const restored = readDraft('u', 1001, storage);
    assert.equal(restored.targets[0].address, address);
    assert.deepEqual(restored.network, network);
    assert.doesNotMatch([...storage.map.values()].join(), /private/);
    assert.equal(readDraft('u', 1000 + 31 * 60 * 1000, storage), null);
    assert.equal(storage.map.size, 0);
  }
});

test('a suspended camera list keeps only opaque picks, site and position for its signed-in user', () => {
  const storage = memory();
  const account = '00000000-0000-4000-8000-00000000000a';
  const camera = 'c'.repeat(64);
  const draft = { user: 'u', savedAt: 1000, step: 'accounts', method: 'account', siteId: 's', brand: null, targets: [],
    scrollTop: 512, picks: { account, cameras: [camera, camera, 'private-serial'], login: 'private', code: 'private', link: 'private' } };
  saveDraft(draft, storage);
  assert.doesNotMatch([...storage.map.values()].join(), /private/);
  const recovered = readDraft('u', 1001, storage);
  assert.deepEqual(recovered.picks, { account, cameras: [camera] });
  assert.equal(recovered.scrollTop, 512);
  assert.equal(readDraft('someone-else', 1001, storage), null);
  assert.equal(storage.map.size, 0);
  saveDraft({ ...draft, step: 'method' }, storage);
  assert.equal(readDraft('u', 1001, storage)?.picks, undefined);
});

test('the last site and the classic form are remembered per browser', () => {
  const storage = memory();
  assert.equal(lastSite(['a'], storage), null);
  storage.setItem('uvms-last-site', 'gone');
  assert.equal(lastSite(['a'], storage), null, 'a site no longer available is ignored');
  storage.setItem('uvms-last-site', 'a');
  assert.equal(lastSite(['a', 'b'], storage), 'a');
  assert.equal(classicSetup(storage), false);
  setClassicSetup(true, storage);
  assert.equal(classicSetup(storage), true);
  setClassicSetup(false, storage);
  assert.equal(classicSetup(storage), false);
});

test('a saved duplicate cannot be overridden and a channel list needs a picture or consent', () => {
  const checked = { rtsp: 'Verified', channels: [{index: 2}], duplicate: null };
  assert.equal(connections.canSave(checked, undefined, false), false);
  assert.equal(connections.canSave(checked, 1, false), false);
  assert.equal(connections.canSave(checked, 2, false), true);
  assert.equal(connections.canSave(checked, undefined, true), true);
  assert.equal(connections.canSave({...checked, duplicate: 'Side gate'}, 2, true), false);
});

test('a refusal after initial sign in stops the remaining batch even with a channel list', async () => {
  for (const partial of [{managementRefused: true}, {rtsp: 'CredentialsRejected'}]) {
    const sent = [];
    const result = await runInOrder(['a','b'], async item => { sent.push(item); return partial; }, () => {}, undefined, connections.probeRefusal);
    assert.deepEqual(sent,['a']);
    assert.equal(result.failure, 'rejected');
  }
});
