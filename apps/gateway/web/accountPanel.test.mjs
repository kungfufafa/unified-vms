import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import ts from 'typescript';

const compile = file => ts.transpileModule(readFileSync(new URL(file, import.meta.url), 'utf8'), {
  fileName: file, compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022, jsx: ts.JsxEmit.ReactJSX },
}).outputText;
const url = source => 'data:text/javascript,' + encodeURIComponent(source);
const link = (source, modules) => Object.entries(modules).reduce((code, [specifier, target]) =>
  code.replaceAll(`'${specifier}'`, JSON.stringify(target)).replaceAll(`"${specifier}"`, JSON.stringify(target)), source);
const apiUrl = url(link(compile('./src/api.ts'), { './telemetry': url(compile('./src/telemetry.ts')) }));
const modelUrl = url(link(compile('./src/vendorAccounts.ts'), { './api': apiUrl }));
// Chrome.tsx loads icons through Vite; icons don't matter here.
const chromeUrl = url('export function Icon() { return null; }');
const panelUrl = url(link(compile('./src/AccountPanel.tsx').replace("import './AccountPanel.css';", ''), {
  './api': apiUrl, './Chrome': chromeUrl, './vendorAccounts': modelUrl,
  react: import.meta.resolve('react'), 'react/jsx-runtime': import.meta.resolve('react/jsx-runtime'),
}));
const { ApiError } = await import(apiUrl);
const model = await import(modelUrl);
const ui = await import(panelUrl);
const render = (component, props) => renderToStaticMarkup(createElement(component, props));
/** The opening tag of the form control called `name`, whatever order React writes its attributes in. */
const control = (html, name) => html.match(new RegExp(`<(input|select)[^>]*\\bname="${name}"[^>]*>`))?.[0] ?? '';
const has = (tag, ...attributes) => attributes.forEach(attribute => assert.ok(tag.includes(attribute), `${tag} lacks ${attribute}`));

// Synthetic fixtures only: no real account, address or serial number.
const ids = { a: '00000000-0000-4000-8000-00000000000a', b: '00000000-0000-4000-8000-00000000000b', link: '00000000-0000-4000-8000-0000000000c1' };
const now = Date.parse('2026-12-21T10:00:00Z');
const capability = (provider, availability, regions = { kind: 'detected' }) =>
  ({ provider, availability, evidence: {}, regions, persistent_sessions: true });
const unavailable = { kind: 'unavailable', reason: 'no_verified_method', alternative: 'serial_number' };
const account = (id, provider, extra = {}) => ({
  id, provider, region: 'ID', label: 'te***@example.test', site_id: 'site-1', status: 'active',
  linked_at: '2026-12-20T08:00:00Z', last_sync_at: '2026-12-21T09:55:00Z', cameras: 3, imported: 1, ...extra,
});
const camera = (id, extra = {}) => ({
  id, recorder_id: extra.device_name ?? 'nvr-1', device_name: 'Test NVR', name: `Gate ${id}`, channel: 1, ownership: 'own', access: 'allowed', online: true,
  missing: false, importable: true, added: false, direct: null, ...extra,
});
const wire = (extra = {}) => ({
  capabilities: [capability('hik_connect', { kind: 'import_camera_list' }, { kind: 'choose', regions: ['ID', 'SG'] }), capability('dmss', unavailable),
    capability('ezviz', unavailable), capability('imou_life', unavailable)],
  accounts: [], selected: null, challenge: null, cameras: [], results: [], sync_error: null, ...extra,
});

test('every action posts one snake_case request and the answer replaces the panel', async t => {
  const sent = [];
  t.mock.method(globalThis, 'fetch', async (path, options) => {
    sent.push([path, JSON.parse(options.body)]);
    return Response.json(wire({ accounts: [account(ids.a, 'hik_connect')], selected: ids.a, cameras: [camera('c1')] }));
  });
  const requests = [
    { action: 'list' },
    { action: 'begin', provider: 'hik_connect', site: 'site-1', region: 'ID', username: 'tester', password: 'pw' },
    { action: 'verify', link: ids.link, code: '123456' },
    { action: 'cancel', link: ids.link },
    { action: 'open', account: ids.a },
    { action: 'sync', account: ids.a },
    { action: 'import', account: ids.a, site: 'site-2', cameras: ['c1'], save_without_video_check: true },
    { action: 'unlink', account: ids.a },
    { action: 'trial', provider: 'ezviz', enabled: true },
  ];
  for (const body of requests) {
    const panel = await model.accountRequest(body);
    assert.equal(panel.selected, ids.a);
    assert.deepEqual(panel.cameras.map(item => item.id), ['c1']);
  }
  assert.deepEqual(sent, requests.map(body => ['/api/connections/accounts', body]));
});

test('a pending sign-in is dropped with a keepalive request that ignores failures', async t => {
  const calls = [];
  t.mock.method(globalThis, 'fetch', async (path, options) => {
    calls.push([path, JSON.parse(options.body), options.keepalive]);
    return Response.json({ error: 'not signed in or session expired' }, { status: 401 });
  });
  model.cancelLink(ids.link);
  await new Promise(resolve => setTimeout(resolve, 0));
  assert.deepEqual(calls, [['/api/connections/accounts', { action: 'cancel', link: ids.link }, true]]);
});

test('only vendors whose sign-in and camera list are proven are offered', () => {
  const panel = model.parsePanel(wire({
    capabilities: [
      capability('hik_connect', unavailable),
      capability('dmss', { kind: 'unavailable', reason: 'trial_off', alternative: 'serial_number' }),
      capability('ezviz', { kind: 'import_camera_list' }, { kind: 'choose', regions: [] }),
      capability('imou_life', { kind: 'import_camera_list' }),
      capability('future_vendor', { kind: 'import_camera_list' }),
    ],
  }));
  assert.deepEqual(panel.offers, [{ provider: 'imou_life', regions: { kind: 'detected' }, persistent_sessions: true, trial: false }]);
  assert.deepEqual(panel.trials, [{ provider: 'dmss', on: false }]);
});

test('an unproven sign-in shows its switch and is offered only while its trial is on', () => {
  const off = model.parsePanel(wire({ capabilities: [capability('ezviz', { kind: 'unavailable', reason: 'trial_off', alternative: 'search_network' }), capability('dmss', unavailable)] }));
  assert.deepEqual([off.offers, off.trials, model.covered(off), model.panelEmpty(off)], [[], [{ provider: 'ezviz', on: false }], ['ezviz'], false]);
  const list = render(ui.TrialList, { trials: off.trials, busy: false, onToggle() {} });
  assert.match(list, /Trial off\. Nothing is sent to the vendor/);
  assert.match(list, />Try EZVIZ sign-in</);
  assert.match(list, /Check the vendor’s terms/);
  assert.doesNotMatch(list, /<input|DMSS/);

  const on = model.parsePanel(wire({ capabilities: [capability('ezviz', { kind: 'trial' })] }));
  assert.deepEqual([on.offers.map(offer => [offer.provider, offer.trial]), on.trials], [[['ezviz', true]], [{ provider: 'ezviz', on: true }]]);
  assert.match(render(ui.TrialList, { trials: on.trials, busy: true, onToggle() {} }), /disabled="">Turn off the EZVIZ trial</);
  const form = render(ui.SignInForm, { offers: on.offers, provider: 'ezviz', again: null, username: '', busy: false, onUsername() {}, onProvider() {}, onSubmit() {}, onCancel() {} });
  assert.match(form, /This sign-in is experimental/);
  assert.match(form, /not Google, Facebook or Apple sign-in/);
  assert.match(form, /Their video comes through the account/);
});

test('the panel shows nothing without an offer, an account or a code to enter', () => {
  const none = wire({ capabilities: [capability('hik_connect', unavailable)] });
  assert.equal(model.panelEmpty(model.parsePanel(none)), true);
  assert.equal(model.panelEmpty(model.parsePanel({ ...none, accounts: [account(ids.a, 'dmss')] })), false, 'a linked account stays manageable');
  assert.equal(model.panelEmpty(model.parsePanel({ ...none, challenge: { link: ids.link, prompt: { kind: 'sent', to: null }, wrong: false, expires_at: '2026-12-21T10:05:00Z' } })), false);
  assert.equal(model.panelEmpty(model.parsePanel(wire())), false);
});

test('the snapshot is parsed at the boundary: malformed entries drop out, nullable fields stay null', () => {
  const panel = model.parsePanel(wire({
    accounts: [account(ids.a, 'ezviz', { last_sync_at: null, label: '' }), account('not-a-uuid', 'ezviz'), account(ids.b, 'unknown')],
    selected: ids.a,
    challenge: { link: 'reused', prompt: { kind: 'sent', to: 'x' }, wrong: false, expires_at: 'soon' },
    cameras: [
      camera('c1', { direct: { vendor: 'ezviz', host: '192.0.2.10' }, online: null }),
      camera('c2', { direct: { vendor: 'dahua_easy4ip', host: 'TESTSERIAL0001' }, name: '' }),
      camera('c3', { direct: { vendor: 'hik_connect', host: 'TESTSERIAL0002' }, ownership: 'other', access: 'maybe' }),
      { id: 'c4', channel: 'one' },
    ],
    results: [{ id: 'c1', outcome: { kind: 'saved', channel: 'ch-1' } }, { id: 'c2', outcome: { kind: 'failed' } }, { id: 'c3', outcome: { kind: 'unknown' } }],
    sync_error: 'the vendor service can’t be reached right now',
  }));
  assert.deepEqual(panel.accounts.map(item => [item.id, item.label, item.last_sync_at]), [[ids.a, 'EZVIZ', null]]);
  assert.equal(panel.selected, ids.a);
  assert.equal(panel.challenge, null, 'a challenge without a valid link and expiry is ignored');
  assert.deepEqual(panel.cameras.map(item => [item.id, item.name, item.online, item.ownership, item.access, item.direct]), [
    ['c1', 'Gate c1', null, 'own', 'allowed', { brand: 'ezviz', mode: 'local', host: '192.0.2.10' }],
    ['c2', 'Channel 1', true, 'own', 'allowed', { brand: 'dahua', mode: 'serial', host: 'TESTSERIAL0001' }],
    ['c3', 'Gate c3', true, 'unknown', 'needs_permission', null],
  ]);
  assert.deepEqual(panel.results, [{ id: 'c1', outcome: 'saved', channel: 'ch-1' }, { id: 'c2', outcome: 'failed', channel: null }]);
  assert.equal(panel.sync_error, 'the vendor service can’t be reached right now');
  assert.deepEqual(model.parsePanel(wire({ selected: ids.b, cameras: [camera('c1')] })).cameras, [], 'cameras belong to a listed, selected account');
  assert.throws(() => model.parsePanel({ accounts: [] }), /can’t read/);
  assert.throws(() => model.parsePanel(null), /can’t read/);
});

test('select all covers only cameras the account may import that are not added yet', () => {
  const cameras = model.parsePanel(wire({ accounts: [account(ids.a, 'hik_connect')], selected: ids.a, cameras: [
    camera('c1'), camera('c2', { added: true }), camera('c3', { importable: false, access: 'needs_permission' }),
    camera('c4', { importable: false, missing: true }), camera('c5', { device_name: 'Doorbell' }),
  ] })).cameras;
  assert.deepEqual(cameras.filter(model.selectable).map(item => item.id), ['c1', 'c5']);
  const same = model.parsePanel(wire({ accounts: [account(ids.a, 'hik_connect'), account(ids.b, 'ezviz')], selected: ids.a, cameras: [camera('c1'), camera('c2', { added: true })] }));
  assert.deepEqual([...model.carrySelection(new Set(['c1', 'c2', 'gone']), ids.a, same)], ['c1'], 'cameras added or gone since drop out');
  assert.deepEqual([...model.carrySelection(new Set(['c1']), ids.b, same)], [], 'another account starts with nothing chosen');
  assert.deepEqual(model.byDevice(cameras).map(group => [group.device, group.cameras.map(item => item.id)]),
    [['Test NVR', ['c1', 'c2', 'c3', 'c4']], ['Doorbell', ['c5']]]);
});

test('search by name and channel keeps equally named recorders separate and respects permission', () => {
  const cameras = model.parsePanel(wire({ accounts: [account(ids.a, 'hik_connect')], selected: ids.a, cameras: [
    camera('a'), camera('b', { channel: 4, recorder_id: 'nvr-2' }),
    camera('c', { channel: 4, access: 'needs_permission' }),
  ] })).cameras;
  assert.equal(model.byDevice(model.matchingCameras(cameras, ' TEST NVr ')).length, 2);
  assert.deepEqual(model.matchingCameras(cameras, '4').filter(model.selectable).map(c => c.id), ['b']);
  assert.deepEqual(model.matchingCameras(cameras, 'gate A').map(c => c.id), ['a']);
  assert.equal(model.matchingCameras(cameras, 'missing').length, 0);
});

test('the import summary counts outcomes and retries only failed or permission-blocked cameras', () => {
  const results = [
    ...Array.from({ length: 9 }, (_, i) => ({ id: `s${i}`, outcome: 'saved', channel: `ch-${i}` })),
    { id: 'a1', outcome: 'already_added', channel: 'ch-a1' }, { id: 'a2', outcome: 'already_added', channel: 'ch-a2' },
    { id: 'p1', outcome: 'needs_permission', channel: null }, { id: 'f1', outcome: 'failed', channel: null },
    { id: 'r1', outcome: 'needs_review', channel: null }, { id: 'l1', outcome: 'not_listed', channel: null },
    { id: 'n1', outcome: 'needs_camera_access', channel: null },
  ];
  assert.deepEqual(model.tally(results), { saved: 9, already_added: 2, needs_review: 1, needs_permission: 1, needs_camera_access: 1, not_listed: 1, failed: 1 });
  assert.deepEqual(model.retryable(results), ['p1', 'f1']);
  assert.deepEqual(model.savedChannels(results), Array.from({ length: 9 }, (_, i) => `ch-${i}`), 'already added cameras are not new channels');
});

test('code expiry, sync times and an older gateway are told apart', () => {
  assert.equal(model.secondsLeft('2026-12-21T10:04:05Z', now), 245);
  assert.equal(model.clock(245), '4:05');
  assert.equal(model.secondsLeft('2026-12-21T09:59:00Z', now), 0);
  assert.equal(model.syncedText(null, now), 'Not synced yet');
  assert.equal(model.syncedText('2026-12-21T09:59:40Z', now), 'Synced just now');
  assert.equal(model.syncedText('2026-12-21T09:55:00Z', now), 'Synced 5 min ago');
  assert.equal(model.syncedText('2026-12-21T07:00:00Z', now), 'Synced 3 h ago');
  assert.equal(model.routeMissing(new ApiError(404, 'Not found.')), true);
  assert.equal(model.routeMissing(new ApiError(404, 'vendor account not found')), false);
});

test('the panel waits for the gateway before offering anything', () => {
  const html = render(ui.AccountPanel, { site: { id: 'site-1', name: 'Lobby' }, sites: [] });
  assert.match(html, /Loading linked accounts…/);
  assert.doesNotMatch(html, /<form|password/i);
});

test('sign-in asks for the region it must and never keeps the password', () => {
  const panel = model.parsePanel(wire());
  const html = render(ui.SignInForm, { offers: panel.offers, provider: 'hik_connect', again: null, username: 'tester', busy: false,
    onUsername() {}, onProvider() {}, onSubmit() {}, onCancel() {} });
  assert.match(html, /Connect your Hik-Connect account/);
  has(control(html, 'region'), 'required=""');
  assert.match(html, /<option value="ID">ID<\/option><option value="SG">SG<\/option>/);
  has(control(html, 'password'), 'type="password"', 'autoComplete="off"');
  assert.doesNotMatch(html, /value="pw"|current-password/);
  assert.match(html, /then forgotten/);
  assert.doesNotMatch(html, /role="group" aria-label="Vendor"/, 'one offered vendor needs no switcher');

  const two = model.parsePanel(wire({ capabilities: [capability('hik_connect', { kind: 'import_camera_list' }),
    { ...capability('ezviz', { kind: 'import_camera_list' }), persistent_sessions: false }] }));
  const switcher = render(ui.SignInForm, { offers: two.offers, provider: 'ezviz', again: null, username: '', busy: false,
    onUsername() {}, onProvider() {}, onSubmit() {}, onCancel() {} });
  assert.match(switcher, /aria-pressed="false"[^>]*>Hik-Connect<\/button><button[^>]*aria-pressed="true"[^>]*>EZVIZ</);
  assert.match(switcher, /until it restarts/);
  assert.doesNotMatch(switcher, /name="region"/, 'a detected region is not asked');

  const again = render(ui.SignInForm, { offers: panel.offers, provider: 'hik_connect', again: model.parsePanel(wire({ accounts: [account(ids.a, 'hik_connect', { region: 'SG' })] })).accounts[0],
    username: '', busy: false, onUsername() {}, onProvider() {}, onSubmit() {}, onCancel() {} });
  assert.match(again, /Sign in to te\*\*\*@example.test again/);
  assert.match(again, /<option value="SG" selected="">/);
});

test('a vendor that is not offered never gets a sign-in form', () => {
  const html = render(ui.SignInForm, { offers: [], provider: 'dmss', again: null, username: '', busy: false,
    onUsername() {}, onProvider() {}, onSubmit() {}, onCancel() {} });
  assert.match(html, /Linking DMSS accounts isn’t available on this gateway/);
  assert.doesNotMatch(html, /<input|<form/);
});

test('the code step is ready for one-time codes and ends when the code expires', () => {
  const challenge = { link: ids.link, prompt: { kind: 'sent', to: '***890' }, wrong: false, expires_at: '2026-12-21T10:04:05Z' };
  const html = render(ui.CodeForm, { challenge, provider: 'ezviz', now, busy: false, onVerify() {}, onCancel() {} });
  assert.match(html, /EZVIZ sent a code to \*\*\*890/);
  assert.match(html, /autoComplete="one-time-code"/);
  assert.match(html, /Expires in 4:05/);
  assert.match(html, /<button type="submit" class="primary">Verify<\/button>/);
  assert.match(html, />Cancel</);
  assert.doesNotMatch(html, /That wasn’t right/);
  assert.match(render(ui.CodeForm, { challenge: { ...challenge, wrong: true }, provider: 'ezviz', now, busy: false, onVerify() {}, onCancel() {} }), /role="alert">That wasn’t right/);
  const expired = render(ui.CodeForm, { challenge: { ...challenge, prompt: { kind: 'sent', to: null } }, provider: null, now: now + 10 * 60 * 1000, busy: false, onVerify() {}, onCancel() {} });
  assert.match(expired, /The vendor sent a code\./);
  assert.match(expired, /This code expired/);
  has(control(expired, 'code'), 'disabled=""');
  assert.match(expired, />Start again</);
  assert.doesNotMatch(expired, />Verify</);
});

test('a picture is shown only from the answer itself, for a person to read', () => {
  const asked = prompt => model.parsePanel(wire({ challenge: { link: ids.link, prompt, wrong: false, expires_at: '2026-12-21T10:04:05Z' } })).challenge;
  const url = 'data:image/png;base64,iVBORw0KGgo=';
  const challenge = asked({ kind: 'image', url });
  assert.deepEqual(challenge.prompt, { kind: 'image', url });
  const html = render(ui.CodeForm, { challenge, provider: 'hik_connect', now, busy: false, onVerify() {}, onCancel() {} });
  assert.match(html, /Hik-Connect asks this to make sure a person signs in/);
  assert.ok(html.includes(`src="${url}"`));
  has(control(html, 'code'), 'autoComplete="off"');
  assert.match(html, />Start again</);
  for (const bad of ['https://vendor.example/captcha.png', 'data:text/html;base64,PGI+', 'data:image/svg+xml;base64,PGI+', undefined]) {
    assert.deepEqual(asked({ kind: 'image', url: bad }).prompt, { kind: 'image', url: null }, String(bad));
  }
  assert.match(render(ui.CodeForm, { challenge: asked({ kind: 'image' }), provider: null, now, busy: false, onVerify() {}, onCancel() {} }), /picture can’t be shown/);
  assert.equal(asked({ kind: 'push' }), null, 'a prompt this app does not know is not answered');
});

test('linked accounts show their vendor, masked name, site, sync time and session', () => {
  const panel = model.parsePanel(wire({ accounts: [
    account(ids.a, 'hik_connect'),
    account(ids.b, 'imou_life', { site_id: 'site-9', status: 'access_revoked', last_sync_at: null }),
  ], selected: ids.a }));
  const props = { accounts: panel.accounts, selected: panel.selected, sites: [{ id: 'site-1', name: 'Lobby' }], now, busy: false, onOpen() {} };
  const html = render(ui.AccountList, { ...props, onAdd() {} });
  assert.match(html, /aria-pressed="true"[^>]*><span class="account-name"><strong>Hik-Connect<\/strong><span>te\*\*\*@example.test/);
  assert.match(html, /Lobby · ID · Synced 5 min ago/);
  assert.match(html, /Another site · ID · Not synced yet/);
  assert.match(html, /Signed in/);
  assert.match(html, /Access turned off/);
  assert.match(html, /Add another account/);
  assert.doesNotMatch(render(ui.AccountList, props), /Add another account|Connect an account/, 'no sign-in without an offered vendor');
});

test('account management matches its session and whether the vendor is still offered', () => {
  const base = { syncError: null, busy: false, onSync() {}, onSignInAgain() {}, onUnlink() {} };
  const active = model.parsePanel(wire({ accounts: [account(ids.a, 'hik_connect')] })).accounts[0];
  const ok = render(ui.AccountDetail, { ...base, account: active, offered: true });
  assert.match(ok, /3 cameras listed · 1 imported/);
  assert.match(ok, />Sync</);
  assert.match(ok, />Unlink</);
  assert.doesNotMatch(ok, /Sign in again/);

  const ended = render(ui.AccountDetail, { ...base, account: { ...active, status: 'needs_sign_in' }, offered: true });
  assert.match(ended, />Sign in again</);
  assert.doesNotMatch(ended, />Sync</);

  const off = render(ui.AccountDetail, { ...base, account: { ...active, status: 'needs_sign_in' }, offered: false, syncError: 'the vendor service can’t be reached right now' });
  assert.match(off, /turned off on this gateway/);
  assert.match(off, />Unlink</);
  assert.doesNotMatch(off, /Sign in again|>Sync|Sync again/);
  assert.match(off, /The vendor service can’t be reached right now\. The list below is from the last sync\./);

  const revoked = render(ui.AccountDetail, { ...base, account: { ...active, provider: 'imou_life', status: 'access_revoked' }, offered: true, syncError: 'x' });
  assert.match(revoked, /Third-Party Client Authorization/);
  assert.match(revoked, /Sign in again/);
});

test('the camera list groups by device, explains what cannot be chosen and offers the direct test only with a destination', () => {
  const panel = model.parsePanel(wire({ accounts: [account(ids.a, 'imou_life')], selected: ids.a, cameras: [
    camera('c1', { direct: { vendor: 'imou', host: 'TESTSERIAL0001' } }),
    camera('c2', { added: true, ownership: 'shared', online: false }),
    camera('c3', { importable: false, access: 'needs_permission' }),
    camera('c4', { importable: false, missing: true, direct: { vendor: 'imou', host: 'TESTSERIAL0004' } }),
    camera('c5', { device_name: 'Doorbell', online: null }),
  ] }));
  const props = { cameras: panel.cameras, provider: 'imou_life', selection: new Set(['c1']), onSelection() {}, busy: false, importable: true, onImport() {} };
  const html = render(ui.CameraPicker, { ...props, onDirect() {} });
  assert.match(html, /aria-label="Test NVR"[\s\S]*4 cameras[\s\S]*aria-label="Doorbell"[\s\S]*1 camera</);
  assert.match(html, /Select all importable \(2\)/);
  assert.match(html, /Already added/);
  assert.match(html, /Shared · <span class="dot "><\/span> Offline/);
  assert.match(html, /Needs the owner’s permission/);
  assert.match(html, /No longer listed/);
  assert.equal((html.match(/type="checkbox" disabled=""/g) ?? []).length, 3, 'added, blocked and missing cameras cannot be chosen');
  assert.equal((html.match(/Check video/g) ?? []).length, 1, 'only a listed camera with a destination');
  assert.match(html, /1 selected[\s\S]*Import 1 camera</);
  assert.match(html, /Third-Party Client Authorization/);
  assert.doesNotMatch(html, /\b(live|playing|streaming)\b/i);
  assert.doesNotMatch(render(ui.CameraPicker, props), /Check video/, 'no direct test without a handler');

  const locked = render(ui.CameraPicker, { ...props, importable: false });
  assert.doesNotMatch(locked, /Import \d|Select all|Third-Party Client Authorization/);
  assert.equal((locked.match(/type="checkbox" disabled=""/g) ?? []).length, 5);
});

test('importing needs an explicit agreement to save without a video check', () => {
  const props = { count: 3, site: { id: 'site-1', name: 'Lobby' }, busy: false, onConfirm() {}, onCancel() {} };
  assert.match(render(ui.ImportConfirm, { ...props, relayed: true }), /Video comes through the account\..*verification code on its label/);
  const html = render(ui.ImportConfirm, { ...props, relayed: false });
  assert.match(html, /gateway there, the owner’s permission or the device password/);
  assert.match(html, /Import 3 cameras to Lobby/);
  assert.match(html, /No password is saved, and no video is checked/);
  assert.match(html, /<input type="checkbox" required=""\/>\s*Save these cameras without a video check/);
  assert.match(html, /<button type="submit" class="primary" disabled="">Import 3 cameras<\/button>/);
});

test('the import summary reads like the plan and retries only what may still work', () => {
  const cameras = [camera('p1', { name: 'Back door' }), camera('f1', { name: 'Yard' })];
  const results = [
    ...Array.from({ length: 9 }, (_, i) => ({ id: `s${i}`, outcome: 'saved', channel: `ch-${i}` })),
    { id: 'a1', outcome: 'already_added', channel: 'ch-a1' }, { id: 'a2', outcome: 'already_added', channel: 'ch-a2' },
    { id: 'p1', outcome: 'needs_permission', channel: null },
  ];
  const html = render(ui.ImportSummary, { results, cameras, busy: false, onRetry() {} });
  assert.match(html, /12 selected<\/strong> → 9 saved, 2 already added, 1 needs permission/);
  assert.match(html, /Test NVR · Back door[\s\S]*The owner has to allow this camera first/);
  assert.match(html, /Retry 1 camera/);
  assert.match(html, /haven’t shown video here yet/);
  assert.doesNotMatch(html, /\b(live|playing|streaming)\b/i);

  const done = render(ui.ImportSummary, { results: results.slice(0, 11), cameras, busy: false, onRetry() {} });
  assert.doesNotMatch(done, /Retry/);
  const failed = render(ui.ImportSummary, { results: [{ id: 'f1', outcome: 'failed', channel: null }, { id: 'x', outcome: 'needs_review', channel: null }],
    cameras, busy: false, onRetry() {} });
  assert.match(failed, /2 selected<\/strong> → 1 to check by hand, 1 failed/);
  assert.match(failed, /Test NVR · Yard[\s\S]*Retrying may work/);
  assert.match(failed, /Retry 1 camera/);
});

test('unlinking explains what stays before it is confirmed', () => {
  const html = render(ui.UnlinkConfirm, { account: model.parsePanel(wire({ accounts: [account(ids.a, 'dmss', { imported: 4 })] })).accounts[0],
    busy: false, onConfirm() {}, onCancel() {} });
  assert.match(html, /Unlink DMSS · te\*\*\*@example.test\?/);
  assert.match(html, /forgets the account’s camera list/);
  assert.match(html, /4 cameras imported from it and every device added directly stay/);
  assert.match(html, />Unlink account</);
  assert.match(html, />Keep account</);
  assert.doesNotMatch(html, /show no video/);
  assert.match(render(ui.UnlinkConfirm, { account: model.parsePanel(wire({ accounts: [account(ids.a, 'ezviz')] })).accounts[0], busy: false, onConfirm() {}, onCancel() {} }),
    /Cameras watched through the account show no video until it is linked again/);
});

test('the direct test confirms the destination and asks for the device’s own password', () => {
  const cameras = model.parsePanel(wire({ accounts: [account(ids.a, 'imou_life')], selected: ids.a, cameras: [
    camera('c1', { direct: { vendor: 'imou', host: 'TESTSERIAL0001' } }),
    camera('c2', { direct: { vendor: 'hikvision', host: '192.0.2.64' }, device_name: 'Lab NVR', channel: 2 }),
  ] })).cameras;
  const p2p = render(ui.DirectTestForm, { camera: cameras[0], provider: 'imou_life', onSubmit() {}, onCancel() {} });
  assert.match(p2p, /P2P through the vendor’s service · SN •••0001/);
  assert.doesNotMatch(p2p, /TESTSERIAL/, 'the serial number is masked');
  has(control(p2p, 'confirm'), 'type="checkbox"', 'required=""');
  assert.match(p2p, /Safety code or device password/);
  assert.match(p2p, /not your Imou Life password/);
  assert.doesNotMatch(p2p, /name="username"/);

  assert.deepEqual(model.directTest('site-2', cameras[0], { password: 'device-pw' }),
    { site_id: 'site-2', name: 'Test NVR', brand: 'imou', mode: 'serial', host: 'TESTSERIAL0001', password: 'device-pw' });
  assert.deepEqual(model.directTest('site-2', cameras[1], { username: 'admin', password: 'device-pw' }),
    { site_id: 'site-2', name: 'Lab NVR', brand: 'hikvision', mode: 'local', host: '192.0.2.64', username: 'admin', password: 'device-pw' });

  const lan = render(ui.DirectTestForm, { camera: cameras[1], provider: 'hik_connect', onSubmit() {}, onCancel() {} });
  assert.match(lan, /Hikvision · Local network · 192\.0\.2\.64/);
  assert.match(lan, /This is my Hikvision device at 192\.0\.2\.64\./);
  assert.match(lan, /Gate c2 · channel 2/);
  has(control(lan, 'username'), 'value="admin"', 'required=""');
  assert.match(lan, /Device password/);
});
