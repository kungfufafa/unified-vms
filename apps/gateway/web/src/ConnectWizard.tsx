import { AccountPanel } from './AccountPanel';
import type { AccountProvider, DirectTest } from './vendorAccounts';
import { useEffect, useMemo, useRef, useState, type FormEvent, type ReactNode } from 'react';
import { brands, message, type Brand, type Device, type Site, type User } from './api';
import { Modal } from './Catalog';
import { BrandMark, Icon } from './Chrome';
import {
  accountNames, bareHost, cancelTicket, canSave, probeRefusal, classify, clearDraft, discover, failureHints, lastSite, loadOptions, localFor, p2pFor, previewChannel,
  rememberSite, runInOrder, sameHost, saveConnection, saveDraft, suggestName, testConnection, videoCheck,
  type CameraPicks, type ConnectionInput, type ConnectionOption, type Draft, type Failure, type Found, type Method, type Saved, type Step, type Tested, type VendorBrand,
} from './connections';
import { maskSerial, matchesLabel, sameSerial, type Label } from './labelQr';
import { QrScanner } from './QrScanner';

export type WizardStart = { method?: Method; brand?: Brand; draft?: Draft };
type Stage = Step | 'review' | 'done';
type Target = { key: string; address: string; brand: Brand | null; mode: 'local' | 'serial'; name: string; model: string | null };
type Item = {
  status: 'testing' | 'tested' | 'failed' | 'skipped' | 'saving' | 'saved';
  message?: string; failure?: Failure; tested?: Tested; testedAt?: number; saved?: Saved; include?: boolean; inventoryOnly?: boolean; viewed?: number;
};
type Preview = { key: string; index: number; url?: string; error?: string };

// A little under the gateway's five minutes, so a ticket is never used as it expires.
const TICKET_LIFETIME = 5 * 60 * 1000 - 15_000;
const MAX_SELECTED = 32;
const defaults = { http: '', rtsp: '', https: false, live: '', sub: '' };
const vendorBrands: VendorBrand[] = ['hikvision', 'dahua', 'ezviz', 'imou'];
const providers: Record<VendorBrand, AccountProvider> = { hikvision: 'hik_connect', dahua: 'dmss', ezviz: 'ezviz', imou: 'imou_life' };
const manualBrands: Brand[] = ['hikvision', 'dahua', 'ezviz', 'onvif', 'generic_rtsp'];
const webBrands: Brand[] = ['hikvision', 'dahua', 'onvif'];

const methodCards: { method: Method; icon: string; title: string; text: string }[] = [
  { method: 'account', icon: 'key-round', title: 'Connect an existing account', text: 'Check sign-in availability for your vendor.' },
  { method: 'discover', icon: 'search', title: 'Discover local devices', text: 'Find cameras and recorders on the gateway’s network.' },
  { method: 'qr', icon: 'camera', title: 'Scan a QR code', text: 'Use the camera or a photo of the device label.' },
  { method: 'serial', icon: 'server', title: 'Connect by serial number', text: 'Match a device using its full serial number.' },
  { method: 'address', icon: 'video', title: 'Manual connection', text: 'Enter an address or choose ONVIF or RTSP.' },
];

/** The five ways to add a connection, as cards. */
export function ConnectMethods({ onPick }: { onPick: (method: Method) => void }) {
  return <div className="method-grid">{methodCards.map(card => <button type="button" key={card.method} className="method-card" onClick={() => onPick(card.method)}>
    <Icon name={card.icon} /><span><strong>{card.title}</strong><small>{card.text}</small></span><Icon name="chevron-right" />
  </button>)}</div>;
}

const accountFallback: Record<VendorBrand, string> = {
  hikvision: 'Hik-Connect sign-in isn’t verified in Unified VMS. Add Hikvision recorders and cameras with the device’s own password on the gateway’s network.',
  dahua: 'DMSS accounts can’t be imported. Use the recorder’s own password on the gateway’s network.',
  ezviz: 'EZVIZ account sign-in isn’t verified in Unified VMS. Add the camera on the gateway’s network with the verification code on its label.',
  imou: 'Imou Life account sign-in isn’t verified in Unified VMS. Cameras with ONVIF or RTSP can be added on the gateway’s network.',
};
const passwordLabel = (brand: Brand | null, mode: Target['mode']) => brand === 'ezviz' ? 'Verification code'
  : brand === 'imou' && mode === 'serial' ? 'Safety code or device password'
    : brand === 'generic_rtsp' ? 'Device password (optional)' : 'Device password';
const sentence = (text: string) => text ? text[0].toUpperCase() + text.slice(1) + (/[.!?]$/.test(text) ? '' : '.') : text;
const describe = (error: unknown, failure: Failure) => [sentence(message(error)), failureHints[failure]].filter(Boolean).join(' ');
const tone = (status: Item['status'] | undefined) => status === 'tested' || status === 'saved' ? 'ok'
  : status === 'failed' ? 'danger' : status === 'skipped' ? 'warn' : 'neutral';
const statusText: Record<Item['status'], string> = {
  testing: 'Testing…', tested: 'Device checked', failed: 'Failed', skipped: 'Not tested', saving: 'Saving…', saved: 'Saved',
};

function Chip({ kind = 'neutral', children }: { kind?: string; children: ReactNode }) {
  return <span className={`chip ${kind}`}>{children}</span>;
}

function restoredNotice(draft: Draft) {
  if (draft.step === 'connect') return 'Picked up where you left off. Enter the password again: it isn’t kept when you leave this page.';
  if (draft.step === 'serial') return 'Picked up where you left off. Read the label again: the serial number isn’t kept when you leave this page.';
  return 'Picked up where you left off.';
}

function manualTarget(brand: Brand, address = '', name = ''): Target {
  return { key: 'manual', address, brand, mode: 'local', name, model: null };
}

function initialStage(start: WizardStart | undefined): Stage {
  const draft = start?.draft;
  if (draft) return draft.step === 'connect' && !draft.targets.length ? (draft.method === 'serial' || draft.method === 'qr' ? 'serial' : 'method') : draft.step;
  switch (start?.method) {
    case 'account': return 'accounts';
    case 'discover': return 'discover';
    case 'qr': case 'serial': return 'serial';
    case 'address': case 'other': return 'connect';
    default: return 'method';
  }
}

function initialTargets(start: WizardStart | undefined): Target[] {
  const draft = start?.draft;
  if (draft?.step === 'connect') {
    const manual = draft.method === 'address' || draft.method === 'other';
    return draft.targets.map(target => manual
      ? manualTarget(target.brand ?? 'hikvision', target.address, target.name)
      : { key: 'd:' + target.address, address: target.address, brand: target.brand, mode: 'local', name: target.name, model: target.model });
  }
  if (start?.method === 'address') return [manualTarget(start.brand && manualBrands.includes(start.brand) ? start.brand : 'hikvision')];
  if (start?.method === 'other') return [manualTarget(start.brand === 'generic_rtsp' ? 'generic_rtsp' : 'onvif')];
  return [];
}

export function ConnectWizard({ user, sites, devices, start, close, refreshCatalog, openLive, openClassic }: {
  user: User; sites: Site[]; devices: Device[]; start?: WizardStart; close: () => void;
  refreshCatalog: (newChannels: string[]) => Promise<void>; openLive: (channelId: string) => void;
  openClassic: (prefill?: { brand?: Brand; address?: string }) => void;
}) {
  const gateway = window.location.host;
  const siteIds = sites.map(site => site.id);
  const draft = start?.draft?.siteId && !siteIds.includes(start.draft.siteId) ? undefined : start?.draft;
  const [stage, setStage] = useState<Stage>(() => initialStage({ ...start, draft }));
  const [history, setHistory] = useState<Stage[]>([]);
  const [method, setMethod] = useState<Method>(draft?.method ?? start?.method ?? 'discover');
  const [brand, setBrand] = useState<Brand | null>(draft?.brand ?? start?.brand ?? null);
  const [siteId, setSiteId] = useState(() => (draft?.siteId && siteIds.includes(draft.siteId) ? draft.siteId : null) ?? lastSite(siteIds) ?? siteIds[0] ?? '');
  const [targets, setTargets] = useState<Target[]>(() => initialTargets({ ...start, draft }));
  const [picks, setPicks] = useState<CameraPicks | undefined>(draft?.picks);
  const scroll = useRef<HTMLDivElement>(null);
  const restorePosition = useRef(draft?.scrollTop);
  const [items, setItems] = useState<Record<string, Item>>({});
  const [label, setLabel] = useState<Label | null>(null);
  const [useLabelCode, setUseLabelCode] = useState(false);
  const [username, setUsername] = useState('admin');
  const [password, setPassword] = useState('');
  const [advanced, setAdvanced] = useState(() => ({ ...defaults, ...draft?.network }));
  const [options, setOptions] = useState<ConnectionOption[] | null>(null);
  const [offers, setOffers] = useState<AccountProvider[] | null>(null);
  const [optionsError, setOptionsError] = useState('');
  const [optionsLoad, setOptionsLoad] = useState(0);
  const [found, setFound] = useState<Found[] | null>(null);
  const [discoverError, setDiscoverError] = useState('');
  const [scan, setScan] = useState(0);
  const [selected, setSelected] = useState<string[]>(() => draft?.step === 'discover' ? draft.targets.map(target => target.address) : []);
  const [busy, setBusy] = useState<'' | 'testing' | 'saving'>('');
  const [notice, setNotice] = useState(draft ? restoredNotice(draft) : '');
  const [problem, setProblem] = useState('');
  const [preview, setPreview] = useState<Preview | null>(null);
  const [channelChoice, setChannelChoice] = useState<Record<string, number>>({});
  const [liveChoice, setLiveChoice] = useState('');
  const tickets = useRef(new Map<string, string>());
  const work = useRef<AbortController | null>(null);
  const previewWork = useRef<AbortController | null>(null);
  const previewUrl = useRef('');
  const heading = useRef<HTMLHeadingElement>(null);
  const passwordInput = useRef<HTMLInputElement>(null);

  // Tickets: at most one per device, released on change, cancel, close and page unload.
  const release = (key: string) => {
    const ticket = tickets.current.get(key);
    if (ticket) cancelTicket(ticket);
    tickets.current.delete(key);
  };
  const releaseAll = () => {
    for (const ticket of tickets.current.values()) cancelTicket(ticket);
    tickets.current.clear();
  };
  const dropPreview = () => {
    previewWork.current?.abort();
    if (previewUrl.current) URL.revokeObjectURL(previewUrl.current);
    previewUrl.current = '';
    setPreview(null);
  };
  useEffect(() => {
    const unload = () => {
      work.current?.abort();
      dropPreview();
      releaseAll();
      clearPassword();
    };
    window.addEventListener('pagehide', unload);
    return () => {
      window.removeEventListener('pagehide', unload);
      work.current?.abort();
      previewWork.current?.abort();
      if (previewUrl.current) URL.revokeObjectURL(previewUrl.current);
      releaseAll();
    };
  }, []);

  useEffect(() => {
    const controller = new AbortController();
    setOptionsError('');
    loadOptions(controller.signal).then(result => {
      if (result !== 'legacy') { setOptions(result); return; }
      releaseAll(); clearDraft(); openClassic();
    }).catch(error => { if (!controller.signal.aborted) setOptionsError(message(error)); });
    return () => controller.abort();
  }, [optionsLoad]);

  useEffect(() => { heading.current?.focus(); }, [stage]);
  useEffect(() => {
    if (!restorePosition.current || !scroll.current) return;
    if ((stage === 'discover' && !found) || (stage === 'accounts' && !offers)) return;
    scroll.current.scrollTop = restorePosition.current;
    restorePosition.current = undefined;
  }, [stage, found, offers]);

  const expireStale = (rejected?: string) => {
    const expired = Object.entries(items).filter(([key, item]) => item.status === 'tested' && (
      key === rejected || !tickets.current.has(key) || !item.testedAt || Date.now() - item.testedAt >= TICKET_LIFETIME));
    if (!expired.length) return;
    for (const [key] of expired) {
      release(key);
      if (preview?.key === key) dropPreview();
    }
    setItems(previous => {
      const next = { ...previous };
      for (const [key, item] of expired) {
        if (next[key]?.tested === item.tested) next[key] = { status: 'failed', failure: 'expired', message: failureHints.expired };
      }
      return next;
    });
  };
  useEffect(() => {
    if (busy || stage === 'done') return;
    const checked = Object.values(items).filter(item => item.status === 'tested');
    if (!checked.length) return;
    const expiry = Math.min(...checked.map(item => item.testedAt ?? 0)) + TICKET_LIFETIME;
    const timer = window.setTimeout(() => expireStale(), Math.max(0, expiry - Date.now()));
    const visible = () => { if (document.visibilityState === 'visible') expireStale(); };
    document.addEventListener('visibilitychange', visible);
    window.addEventListener('pageshow', visible);
    return () => {
      clearTimeout(timer);
      document.removeEventListener('visibilitychange', visible);
      window.removeEventListener('pageshow', visible);
    };
  }, [items, busy, stage, preview]);

  // Progress this tab keeps for a phone that switches apps: never a password, code, serial or ticket.
  useEffect(() => {
    if (stage === 'done') { clearDraft(); return; }
    const kept = stage === 'discover'
      ? selected.map(address => { const device = found?.find(item => item.address === address); return { address, brand: device?.vendor ?? null, name: '', model: device?.model ?? null }; })
      : targets.filter(target => target.mode === 'local').map(({ address, brand, name, model }) => ({ address, brand, name, model }));
    const step = stage === 'review' ? (method === 'account' ? 'accounts' : 'connect') : stage;
    const remember = () => saveDraft({
      user: user.id, savedAt: Date.now(), step, method, brand, siteId: siteId || null, targets: kept, network: advanced,
      picks, scrollTop: stage === 'review' ? undefined : restorePosition.current ?? scroll.current?.scrollTop,
    });
    remember();
    const hidden = () => { if (document.visibilityState === 'hidden') remember(); };
    document.addEventListener('visibilitychange', hidden);
    window.addEventListener('pagehide', remember);
    return () => {
      document.removeEventListener('visibilitychange', hidden);
      window.removeEventListener('pagehide', remember);
    };
  }, [stage, method, brand, siteId, targets, selected, found, user.id, advanced, picks]);

  useEffect(() => {
    if (stage !== 'discover') return;
    const controller = new AbortController();
    setFound(null); setDiscoverError('');
    discover(controller.signal).then(list => {
      if (controller.signal.aborted) return;
      setFound(list);
      setSelected(previous => previous.filter(address => list.some(device => device.address === address)));
    }).catch(error => { if (!controller.signal.aborted) setDiscoverError(message(error)); });
    return () => controller.abort();
  }, [stage, scan]);

  function go(next: Stage) {
    restorePosition.current = undefined;
    setProblem('');
    setHistory(previous => [...previous, stage]);
    setStage(next);
  }
  function resetChecks() {
    work.current?.abort();
    dropPreview();
    releaseAll();
    setItems({});
    setChannelChoice({});
    setLiveChoice('');
  }
  function clearPassword() {
    setUseLabelCode(false);
    setPassword('');
  }
  function editCredentials() {
    if (tickets.current.size && targets.every(target => items[target.key]?.status === 'tested')) resetChecks();
    setUseLabelCode(false);
  }
  function changeNetwork(change: Partial<typeof advanced>) {
    clearPassword();
    resetChecks();
    setAdvanced(previous => ({ ...previous, ...change }));
  }
  function back() {
    restorePosition.current = undefined;
    const previous = history.at(-1) ?? 'method';
    setHistory(list => list.slice(0, -1));
    setProblem(''); setNotice('');
    if (stage === 'review' && previous !== 'accounts') dropPreview();
    else { resetChecks(); clearPassword(); setAdvanced(defaults); }
    setStage(previous);
  }
  function finish() {
    work.current?.abort();
    releaseAll();
    clearDraft();
    setPassword('');
    close();
  }

  function pick(next: Method, preset: Brand | null = brand) {
    setMethod(next); setNotice('');
    if (next === 'account') return go('accounts');
    if (next === 'discover') return go('discover');
    if (next === 'qr' || next === 'serial') return go('serial');
    setTargets([manualTarget(next === 'other' ? (preset === 'generic_rtsp' ? 'generic_rtsp' : 'onvif') : preset && manualBrands.includes(preset) ? preset : 'hikvision')]);
    go('connect');
  }
  function shortcut(next: Method, preset: Brand) {
    setBrand(preset);
    pick(next, preset);
  }

  function chooseFound() {
    const chosen = (found ?? []).filter(device => selected.includes(device.address));
    if (!chosen.length) return;
    setTargets(chosen.map(device => {
      const vendor = device.vendor === 'imou' ? null : device.vendor;
      const restored = draft?.targets.find(target => target.address === device.address && target.name);
      return {
        key: 'd:' + device.address, address: device.address, mode: 'local', model: device.model,
        brand: vendor ?? (brand === 'imou' ? 'onvif' : null),
        name: restored?.name || suggestName(vendor ?? 'onvif', device.address, device.model ?? (vendor ? null : 'Camera')),
      };
    }));
    setUseLabelCode(false);
    go('connect');
  }

  function choosePeerToPeer() {
    if (!label || (brand !== 'dahua' && brand !== 'imou')) return;
    setTargets([{ key: 'serial', address: label.serial, brand, mode: 'serial', name: `${brands[brand]} ${label.serial.slice(-4)}`, model: null }]);
    setPassword(brand === 'imou' && label.code ? label.code : '');
    setMethod('serial');
    go('connect');
  }

  function updateTarget(key: string, change: Partial<Target>) {
    if (change.address !== undefined || change.brand !== undefined) clearPassword();
    release(key);
    setChannelChoice(previous => { const next = { ...previous }; delete next[key]; return next; });
    setItems(previous => { const next = { ...previous }; delete next[key]; return next; });
    setTargets(list => list.map(target => target.key === key ? { ...target, ...change } : target));
  }

  function inputFor(target: Target, single: boolean): ConnectionInput {
    const brand = target.brand as Brand;
    const input: ConnectionInput = { site_id: siteId, name: target.name.trim(), brand, mode: target.mode, host: target.address.trim() };
    const user = username.trim();
    if (brand !== 'ezviz' && user && (password || brand !== 'generic_rtsp')) input.username = user;
    if (password) input.password = password;
    if (single && target.mode === 'local') {
      const port = (value: string) => value.trim() ? Number(value) : undefined;
      if (webBrands.includes(brand)) {
        input.http_port = port(advanced.http);
        input.https = advanced.https;
      }
      input.rtsp_port = port(advanced.rtsp);
      if (brand === 'generic_rtsp') {
        input.live_path = advanced.live.trim();
        if (advanced.sub.trim()) input.sub_path = advanced.sub.trim();
      }
    }
    return input;
  }

  async function test(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (busy) return;
    setProblem(''); setNotice('');
    const pending = targets.filter(target => !items[target.key] || ['failed', 'skipped'].includes(items[target.key].status));
    if (!pending.length) { if (targets.some(target => items[target.key]?.status === 'tested')) go('review'); return; }
    if (!siteId) return setProblem('Choose a site for the device.');
    if (pending.some(target => target.mode === 'local' && !bareHost(target.address.trim()))) {
      return setProblem('Enter only the IP address or hostname. Use the separate fields for credentials, ports and stream paths.');
    }
    const unbranded = pending.find(target => !target.brand);
    if (unbranded) return setProblem(`Choose the brand of ${unbranded.address}. It didn’t say which it is.`);
    if (targets.length > 1 && targets.some(target => target.brand === 'ezviz')) return setProblem('EZVIZ cameras each have their own verification code. Add them one at a time.');
    const single = targets.length === 1;
    const controller = new AbortController();
    work.current = controller;
    setBusy('testing');
    pending.forEach(target => release(target.key));
    setItems(previous => {
      const next = { ...previous };
      for (const target of pending) next[target.key] = { status: 'testing' };
      return next;
    });
    let passed = 0;
    const result = await runInOrder(pending, target => testConnection(inputFor(target, single), controller.signal), (index, outcome) => {
      const target = pending[index];
      if (outcome.ok) {
        if (controller.signal.aborted) { cancelTicket(outcome.value.ticket); return; }
        tickets.current.set(target.key, outcome.value.ticket);
        passed++;
        setItems(previous => ({ ...previous, [target.key]: { status: 'tested', tested: outcome.value, testedAt: Date.now(), include: !outcome.value.duplicate } }));
      } else setItems(previous => ({ ...previous, [target.key]: { status: 'failed', failure: outcome.failure, message: describe(outcome.error, outcome.failure) } }));
    }, controller.signal, probeRefusal);
    if (work.current === controller) work.current = null;
    setBusy('');
    if (controller.signal.aborted) {
      setItems(previous => Object.fromEntries(Object.entries(previous).filter(([, item]) => item.status !== 'testing')));
      return;
    }
    if (result.stoppedAt !== null && result.failure) {
      const skipped = pending.slice(result.stoppedAt + 1);
      const why = result.failure === 'rejected' || result.failure === 'locked'
        ? 'Not tested: stopped so the same password isn’t sent again.' : 'Not tested: stopped after the failure above.';
      setItems(previous => {
        const next = { ...previous };
        for (const target of skipped) next[target.key] = { status: 'skipped', message: why };
        return next;
      });
      if (result.failure === 'rejected' || result.failure === 'locked') {
        clearPassword();
        passwordInput.current?.focus();
      }
    }
    if (single && passed === 1) go('review');
  }

  function stopTesting() { work.current?.abort(); }

  async function testListedCamera(input: DirectTest, channel: number) {
    const controller = new AbortController();
    work.current = controller;
    const checked = await testConnection(input, controller.signal);
    if (controller.signal.aborted) { cancelTicket(checked.ticket); return; }
    if (!checked.channels.some(entry => entry.index === channel)) {
      cancelTicket(checked.ticket);
      throw new Error('This device did not report the selected channel. Check the address.');
    }
    const key = 'account-camera';
    setTargets([{ key, address: input.host, brand: input.brand, mode: input.mode, name: input.name, model: checked.model }]);
    const item: Item = { status: 'tested', tested: checked, testedAt: Date.now(), include: !checked.duplicate };
    tickets.current.set(key, checked.ticket);
    setItems({ [key]: item });
    setChannelChoice({ [key]: channel });
    go('review');
    if (!probeRefusal(checked) && checked.rtsp !== 'UnsupportedAuth') void showPreview(key, channel, item);
  }

  async function showPreview(key: string, index: number, item = items[key]) {
    previewWork.current?.abort();
    if (previewUrl.current) URL.revokeObjectURL(previewUrl.current);
    previewUrl.current = '';
    const ticket = tickets.current.get(key);
    if (!ticket || !item?.testedAt || Date.now() - item.testedAt >= TICKET_LIFETIME) { expireStale(key); return; }
    const controller = new AbortController();
    previewWork.current = controller;
    setItems(previous => ({ ...previous, [key]: { ...previous[key], viewed: undefined, inventoryOnly: false } }));
    setPreview({ key, index });
    try {
      const blob = await previewChannel(ticket, index, controller.signal);
      if (controller.signal.aborted) return;
      previewUrl.current = URL.createObjectURL(blob);
      setPreview({ key, index, url: previewUrl.current });
    } catch (error) {
      if (controller.signal.aborted) return;
      const failure = classify(error, true);
      if (failure === 'expired') { expireStale(key); return; }
      if (failure === 'rejected' || failure === 'locked') {
        release(key);
        clearPassword();
        setItems(previous => ({ ...previous, [key]: { status: 'failed', failure, message: describe(error, failure) } }));
        dropPreview();
        setProblem(describe(error, failure) + ' Go back to check the device credentials.');
        return;
      }
      setPreview({ key, index, error: describe(error, failure) });
    }
  }

  async function save() {
    if (busy) return;
    expireStale();
    const chosen = targets.filter(target => {
      const item = items[target.key];
      return item?.status === 'tested' && item.include && !item.tested?.duplicate && tickets.current.has(target.key)
        && !!item.testedAt && Date.now() - item.testedAt < TICKET_LIFETIME;
    });
    if (!chosen.length) return setProblem('Choose at least one checked device to save.');
    if (chosen.some(target => {
      const item = items[target.key];
      return !item.tested || !canSave(item.tested, item.viewed, !!item.inventoryOnly);
    })) return setProblem('Preview a channel or confirm saving without video.');
    previewWork.current?.abort();
    const controller = new AbortController();
    work.current = controller;
    setBusy('saving'); setProblem('');
    const newChannels: string[] = [];
    for (const target of chosen) {
      if (controller.signal.aborted) break;
      const ticket = tickets.current.get(target.key) as string;
      setItems(previous => ({ ...previous, [target.key]: { ...previous[target.key], status: 'saving' } }));
      try {
        const saved = await saveConnection(ticket, {
          signal: controller.signal,
          inventoryOnly: items[target.key].viewed === undefined && items[target.key].inventoryOnly,
        });
        tickets.current.delete(target.key);
        newChannels.push(...saved.channels.map(channel => channel.id));
        setItems(previous => ({ ...previous, [target.key]: { ...previous[target.key], status: 'saved', saved } }));
        if (saved.channels.length && items[target.key].viewed !== undefined) {
          const channel = saved.channels.find(entry => entry.index === items[target.key].viewed);
          if (channel) setLiveChoice(previous => previous || channel.id);
        }
      } catch (error) {
        if (controller.signal.aborted) break;
        const failure = classify(error, true);
        if (failure === 'expired') tickets.current.delete(target.key);
        setItems(previous => ({ ...previous, [target.key]: { ...previous[target.key], status: 'failed', failure, message: describe(error, failure) } }));
      }
    }
    const refreshError = newChannels.length ? await refreshCatalog(newChannels).catch(error => message(error)) : undefined;
    if (work.current === controller) work.current = null;
    setBusy('');
    if (controller.signal.aborted) return;
    dropPreview();
    for (const key of [...tickets.current.keys()]) release(key);
    rememberSite(siteId);
    clearPassword();
    go('done');
    if (refreshError) setProblem(`Saved, but the camera list could not refresh. ${refreshError}`);
  }

  function retryFailed() {
    const failed = targets.filter(target => ['failed', 'skipped'].includes(items[target.key]?.status ?? ''));
    resetChecks();
    setTargets(failed);
    setHistory(['method']);
    setStage('connect');
  }
  function addAnother() {
    resetChecks();
    setTargets([]); setLabel(null); setSelected([]); setBrand(null); clearPassword(); setAdvanced(defaults); setUsername('admin');
    setHistory([]);
    setStage('method');
  }

  const optionFor = (vendor: VendorBrand) => options?.find(option => option.brand === vendor);
  const counts = useMemo(() => {
    const list = targets.map(target => items[target.key]?.status);
    const count = (status: Item['status']) => list.filter(value => value === status).length;
    return { tested: count('tested'), failed: count('failed') + count('skipped'), saved: count('saved'), testing: count('testing') };
  }, [targets, items]);
  const site = sites.find(item => item.id === siteId);
  const phase = stage === 'method' || stage === 'accounts' ? 0 : stage === 'discover' || stage === 'serial' ? 1 : stage === 'connect' ? 2 : 3;
  const title = (text: string) => <h3 ref={heading} tabIndex={-1}>{text}</h3>;

  let body: ReactNode;
  let footer: ReactNode = null;
  if (stage === 'method') {
    body = <>
      {title('How do you want to add it?')}
      <p className="muted">Searching and testing run on the gateway at <strong>{gateway}</strong>.</p>
      <ConnectMethods onPick={next => { setLabel(null); setUseLabelCode(false); setBrand(null); pick(next, null); }} />
      <details className="advanced-setup">
        <summary>Advanced settings</summary>
        <p className="muted">The classic form keeps cloud access tokens, HTTPS certificate checks and every port setting.</p>
        <button type="button" onClick={() => { finish(); openClassic(); }}><Icon name="sliders-horizontal" />Use the classic device form</button>
      </details>
    </>;
  } else if (stage === 'accounts') {
    body = <>
      {offers?.length === 0 && <p className="muted">Vendor sign-in is unavailable on this gateway. Choose a device connection below.</p>}
      {optionsError && <p className="error" role="alert">Couldn’t load what this gateway offers: {optionsError} <button type="button" onClick={() => setOptionsLoad(value => value + 1)}>Retry</button></p>}
      {!options && !optionsError && <p role="status" className="muted">Checking what this gateway offers…</p>}
      <div className="account-grid">{vendorBrands.filter(vendor => offers && !offers.includes(providers[vendor])).map(vendor => {
        const option = optionFor(vendor);
        const p2p = p2pFor(options, vendor), local = localFor(options, vendor);
        return <article key={vendor} className="account-card" aria-labelledby={`account-${vendor}`}>
          <header><BrandMark brand={vendor} /><strong id={`account-${vendor}`}>{accountNames[vendor]}</strong></header>
          <Chip kind="warn">Sign-in not available yet</Chip>
          <p className="muted">{option?.account_reason || accountFallback[vendor]}</p>
          <div className="actions">
            {vendor === 'imou'
              ? <button type="button" onClick={() => shortcut('discover', 'imou')}><Icon name="search" />Find it with ONVIF</button>
              : local && <button type="button" onClick={() => shortcut('discover', vendor)}><Icon name="search" />Search the network</button>}
            {p2p
              ? <button type="button" onClick={() => shortcut('serial', vendor)}><Icon name="camera" />Use the serial number (P2P)</button>
              : <button type="button" onClick={() => shortcut('qr', vendor)}><Icon name="camera" />Scan the device label</button>}
          </div>
        </article>;
      })}</div>
    </>;
    footer = <button type="button" onClick={back}>Back</button>;
  } else if (stage === 'discover') {
    const known = (address: string) => devices.find(device => sameHost(device.host, address));
    const matches = (device: Found) => matchesLabel(device, brand, label);
    const list = [...(found ?? [])].sort((a, b) => {
      const rank = (device: Found) => (matches(device) ? 0 : brand && device.vendor === brand ? 1 : 2);
      return rank(a) - rank(b);
    });
    const atCap = selected.length >= MAX_SELECTED;
    const anyMatch = list.some(matches);
    body = <>
      {title('Search the network')}
      <p className="muted">Searching the network of the gateway at <strong>{gateway}</strong>. No password is sent while searching.</p>
      {label && <p className="notice-inline">Looking for serial <code>{maskSerial(label.serial)}</code>. {found
        ? anyMatch ? 'The matching device is marked.' : 'No device matched this label. Some devices hide the serial. Choose a device or enter its address.'
        : 'Only a device that reports this exact serial is marked.'}</p>}
      {discoverError
        ? <p className="error" role="alert">{discoverError}</p>
        : !found ? <p role="status" className="muted">Searching the gateway’s network…</p>
          : !list.length ? <div className="empty-state" role="status"><strong>No devices answered.</strong>
            <p className="muted">The search reaches devices on the gateway’s own network segment that answer ONVIF or Hikvision SADP. Enter the address of a device on another VLAN or subnet.</p></div>
            : <fieldset className="found-list">
              <legend>{list.length} found · {selected.length} selected{atCap ? ` (up to ${MAX_SELECTED} at a time)` : ''}</legend>
              {list.map(device => {
                const existing = known(device.address);
                const checked = selected.includes(device.address);
                const match = matches(device);
                return <label key={device.address} className={`found-row${checked ? ' selected' : ''}`}>
                  <input type="checkbox" checked={checked} disabled={!!existing || (!checked && atCap)}
                    onChange={() => setSelected(previous => checked ? previous.filter(address => address !== device.address) : [...previous, device.address])} />
                  <span><strong>{device.address}</strong>
                    <small>{[device.vendor ? brands[device.vendor] : 'Brand not recognized', device.model].filter(Boolean).join(' · ')}</small>
                    <span className="chips">
                      {match && <Chip kind="ok">Serial matches the label</Chip>}
                      {existing && <Chip>Already added as {existing.name}</Chip>}
                    </span>
                  </span>
                </label>;
              })}
            </fieldset>}
    </>;
    footer = <>
      <button type="button" onClick={back}>Back</button>
      <button type="button" disabled={!found && !discoverError} onClick={() => setScan(value => value + 1)}><Icon name="refresh-cw" />Search again</button>
      <button type="button" onClick={() => pick(brand === 'imou' ? 'other' : 'address')}>Enter an address</button>
      <button type="button" className="primary" disabled={!selected.length} onClick={chooseFound}>Continue{selected.length ? ` (${selected.length})` : ''}</button>
    </>;
  } else if (stage === 'serial') {
    const vendor = brand && vendorBrands.includes(brand as VendorBrand) ? brand as VendorBrand : null;
    const p2p = vendor ? p2pFor(options, vendor) : null;
    const existing = label && devices.find(device => device.mode === 'serial' && device.brand === vendor && sameSerial(device.host, label.serial));
    body = <>
      {title(label ? 'Device label read' : method === 'qr' ? 'Scan a QR code' : 'Connect by serial number')}
      {!vendor ? <>
        <p className="muted">Choose the brand on the label first.</p>
        <div className="brand-grid">{vendorBrands.map(value => <button type="button" key={value} className="brand-card" onClick={() => setBrand(value)}>
          <span className="brand-card-logo"><BrandMark brand={value} /></span><span className="brand-caption">{brands[value]}</span>
        </button>)}</div>
      </> : !label ? <>
        <p className="actions"><BrandMark brand={vendor} /><button type="button" onClick={() => setBrand(null)}>Change brand</button></p>
        <QrScanner manual={method === 'serial'} key={vendor} brand={vendor} onFound={(value, readFor) => { setSelected([]); setBrand(readFor); setLabel(value); setNotice(''); }} />
      </> : <>
        <dl className="facts">
          <dt>Brand</dt><dd>{brands[vendor]}</dd>
          <dt>Serial</dt><dd><code>{maskSerial(label.serial)}</code></dd>
          {vendor === 'imou' && <><dt>Safety code</dt><dd>{label.code ? 'Read from the label (hidden)' : 'Not on this label'}</dd></>}
        </dl>
        {existing && <p className="notice-inline">A device with this serial is already added as “{existing.name}”.</p>}
        <p className="muted">{vendor === 'hikvision' || vendor === 'ezviz'
          ? `The ${brands[vendor]} label identifies the device. Use a gateway on the camera’s network to connect to it.`
          : p2p ? 'Choose how to reach it. Nothing is sent until you test the connection.'
            : `Connecting by serial number (P2P) isn’t available on this gateway. Add the device from its network through this gateway, or through a gateway at the device’s site.`}</p>
        <div className="choice-list">
          {p2p && <button type="button" className="choice" onClick={choosePeerToPeer}>
            <Icon name="key-round" /><span><strong>Through {brands[vendor]}’s P2P service <Chip kind="warn">Experimental</Chip></strong>
              <small>{p2p}. Needs the {vendor === 'imou' ? 'safety code or device password' : 'device password'}, and depends on the vendor’s service.</small></span></button>}
          <button type="button" className="choice" onClick={() => pick('discover', vendor)}>
            <Icon name="search" /><span><strong>{vendor === 'imou' ? 'Find it on the gateway’s network (ONVIF)' : 'Find it on the gateway’s network'}</strong>
              <small>Marks the device only if it reports this exact serial.</small></span></button>
          <button type="button" className="choice" onClick={() => pick(vendor === 'imou' ? 'other' : 'address', vendor)}>
            <Icon name="server" /><span><strong>{vendor === 'imou' ? 'Enter its address (ONVIF or RTSP)' : 'Enter its IP address'}</strong>
              <small>When you know where it is on the gateway’s network.</small></span></button>
        </div>
      </>}
    </>;
    footer = <>
      <button type="button" onClick={back}>Back</button>
      {label && <button type="button" onClick={() => { setLabel(null); setSelected([]); clearPassword(); }}>Read another label</button>}
    </>;
  } else if (stage === 'connect') {
    const single = targets.length === 1 ? targets[0] : null;
    const manual = !!single && single.key === 'manual';
    const brandsUsed = [...new Set(targets.map(target => target.brand).filter(Boolean))] as Brand[];
    const onlyBrand = brandsUsed.length === 1 ? brandsUsed[0] : null;
    const peer = single?.mode === 'serial';
    const labelCode = single && label?.code && !peer && brand === 'imou'
      && (single.brand === 'onvif' || single.brand === 'generic_rtsp') ? label.code : null;
    const accounts = brandsUsed.filter((value): value is VendorBrand => vendorBrands.includes(value as VendorBrand)).map(value => accountNames[value]);
    const pendingCount = targets.filter(target => !items[target.key] || ['failed', 'skipped'].includes(items[target.key].status)).length;
    const imouPeerFailed = peer && single?.brand === 'imou' && items[single.key]?.status === 'failed'
      && !['rejected', 'locked'].includes(items[single.key]?.failure ?? '');
    body = <form id="connect-form" onSubmit={event => void test(event)} className="connect-form">
      {title(targets.length > 1 ? `Sign in to ${targets.length} devices` : 'Sign in and test')}
      <fieldset disabled={busy !== ''}>
        <label>Site<select value={siteId} required onChange={event => { setSiteId(event.target.value); clearPassword(); resetChecks(); }}>
          {sites.map(item => <option key={item.id} value={item.id}>{item.name}</option>)}
        </select></label>
        {single ? <>
          <label>Name<input value={single.name} required maxLength={120} onChange={event => updateTarget(single.key, { name: event.target.value })} placeholder="For example Front gate NVR" /></label>
          {manual || !single.brand ? <label>Brand<select value={single.brand ?? ''} required onChange={event => updateTarget(single.key, { brand: event.target.value as Brand })}>
            {!single.brand && <option value="" disabled>Choose the brand</option>}
            {(manual ? manualBrands : manualBrands.filter(value => value !== 'generic_rtsp')).map(value => <option key={value} value={value}>{value === 'generic_rtsp' ? 'Generic RTSP' : brands[value]}</option>)}
          </select></label> : <p className="facts-line"><BrandMark brand={single.brand} />{peer ? <Chip kind="warn">P2P through {brands[single.brand]}’s service · Experimental</Chip> : <Chip>Local network</Chip>}</p>}
          {manual && <p className="muted">Imou cameras: choose ONVIF, or Generic RTSP when the model offers RTSP.</p>}
          {peer ? <p className="muted">Serial <code>{maskSerial(single.address)}</code>, reached through the vendor’s service rather than the gateway’s network.</p>
            : manual ? <label>{single.brand === 'generic_rtsp' ? 'Hostname or IP' : 'IP address or hostname'}
              <input value={single.address} required maxLength={253} autoComplete="off" spellCheck={false} inputMode="url"
                onChange={event => updateTarget(single.key, { address: event.target.value })} placeholder="192.168.1.64" /></label>
              : <p className="muted">Address <strong>{single.address}</strong>{single.model ? ` · ${single.model}` : ''}</p>}
          {manual && devices.some(device => sameHost(device.host, single.address)) && <p className="notice-inline">A device at this address is already added.</p>}
          {single.brand === 'generic_rtsp' && <div className="form-row">
            <label>Main RTSP path<input value={advanced.live} required placeholder="/live/main" onChange={event => { setAdvanced({ ...advanced, live: event.target.value }); updateTarget(single.key, {}); }} /></label>
            <label>Sub RTSP path (optional)<input value={advanced.sub} placeholder="/live/sub" onChange={event => { setAdvanced({ ...advanced, sub: event.target.value }); updateTarget(single.key, {}); }} /></label>
          </div>}
          {!peer && single.brand && <details className="advanced-setup" open={draft?.network && !!(draft.network.https || draft.network.http || draft.network.rtsp)}><summary>Ports and HTTPS</summary>
            <div className="form-row">
              {webBrands.includes(single.brand) && <label>Web port<input type="number" min="1" max="65535" value={advanced.http} placeholder={advanced.https ? '443' : '80'}
                onChange={event => changeNetwork({ http: event.target.value })} /></label>}
              <label>RTSP port<input type="number" min="1" max="65535" value={advanced.rtsp} placeholder="554"
                onChange={event => changeNetwork({ rtsp: event.target.value })} /></label>
            </div>
            {webBrands.includes(single.brand) && <label className="check"><input type="checkbox" checked={advanced.https}
              onChange={event => changeNetwork({ https: event.target.checked })} /> Use HTTPS for the device web API</label>}
            {advanced.https && <p className="muted">HTTPS certificates are checked in the classic form. If the test asks to trust a certificate, open the classic form from Advanced settings.</p>}
          </details>}
        </> : <ul className="target-list">{targets.map(target => {
          const item = items[target.key];
          return <li key={target.key}>
            <div className="target-head"><strong>{target.address}</strong>{item && <Chip kind={item.viewed !== undefined ? 'ok' : 'neutral'}>{item.viewed !== undefined ? 'Picture verified' : item.status === 'tested' ? 'Device checked' : statusText[item.status]}</Chip>}</div>
            <div className="form-row">
              <label>Name<input value={target.name} required maxLength={120} onChange={event => updateTarget(target.key, { name: event.target.value })} /></label>
              <label>Brand<select value={target.brand ?? ''} required onChange={event => updateTarget(target.key, { brand: event.target.value as Brand })}>
                {!target.brand && <option value="" disabled>Choose the brand</option>}
                {manualBrands.filter(value => value !== 'generic_rtsp').map(value => <option key={value} value={value}>{brands[value]}</option>)}
              </select></label>
            </div>
            {item?.message && <p className={item.status === 'failed' ? 'error' : 'muted'}>{item.message}</p>}
          </li>;
        })}</ul>}
        <fieldset className="credentials">
          <legend>Device sign-in</legend>
          {onlyBrand !== 'ezviz' && <label>Device username<input value={username} autoComplete="off" spellCheck={false} onChange={event => { editCredentials(); setUsername(event.target.value); }}
            required={onlyBrand !== 'generic_rtsp'} placeholder="admin" /></label>}
          <label>{targets.length > 1 ? counts.tested && pendingCount ? 'Device password (only for the remaining devices)' : 'Device password (used for every selected device)' : passwordLabel(onlyBrand, single?.mode ?? 'local')}
            <input ref={passwordInput} type="password" value={password} autoComplete="new-password" required={onlyBrand !== 'generic_rtsp'}
              onChange={event => { editCredentials(); setPassword(event.target.value); }} /></label>
          {labelCode && <label className="check"><input type="checkbox" checked={useLabelCode}
            onChange={event => { editCredentials(); setUseLabelCode(event.target.checked); setPassword(event.target.checked ? labelCode : ''); }} /> Use the safety code from the label as the password</label>}
          {peer && single?.brand === 'imou' && label?.code && password === label.code && <p className="muted">Filled in from the label’s safety code. Replace it if the camera’s password was changed.</p>}
          <p className="muted">{onlyBrand === 'ezviz' ? 'The verification code is printed on the camera label. It isn’t your EZVIZ account password.'
            : `Use the recorder or camera password${accounts.length ? `, not your ${accounts.join(' or ')} account password` : ''}. A wrong password counts toward the device’s lockout.`}</p>
        </fieldset>
      </fieldset>
      {single && items[single.key]?.message && <p className={items[single.key].status === 'failed' ? 'error' : 'muted'} role="alert">{items[single.key].message}</p>}
      {items[single?.key ?? '']?.failure === 'certificate' && single && <button type="button" onClick={() => { finish(); openClassic({ brand: single.brand ?? undefined, address: single.address }); }}>Check the certificate in the classic form</button>}
      {imouPeerFailed && <div className="notice-inline">
        <strong>If the owner hasn’t allowed other apps yet</strong>
        <p>In Imou Life, open Me › Settings › Account and Security › Third-Party Client Authorization, turn on access for this camera, come back and select Retry. Also check that the camera is online.</p>
      </div>}
      <p className="muted" role="status" aria-live="polite">{busy === 'testing'
        ? `Testing${targets.length > 1 ? ` ${counts.tested + counts.failed + counts.testing} of ${targets.length}` : ''}… ${peer ? 'Connecting through the vendor’s service can take up to a minute.' : ''}`
        : targets.length > 1 && (counts.tested || counts.failed) ? `${counts.tested} ready · ${counts.failed} need attention` : ''}</p>
    </form>;
    footer = <>
      <button type="button" onClick={back} disabled={busy !== ''}>Back</button>
      {busy === 'testing'
        ? <button type="button" onClick={stopTesting}>Stop testing</button>
        : <button type="submit" form="connect-form" className={counts.tested && !pendingCount ? '' : 'primary'} disabled={!pendingCount}>
          {counts.failed && counts.tested ? `Retry failed (${counts.failed})` : counts.failed ? 'Retry' : targets.length > 1 ? `Test ${pendingCount} devices` : 'Test connection'}</button>}
      {counts.tested > 0 && busy === '' && <button type="button" className={pendingCount ? '' : 'primary'} onClick={() => go('review')}>{targets.length > 1 ? `Review ${counts.tested} ready` : 'Review'}</button>}
    </>;
  } else if (stage === 'review') {
    const ready = targets.filter(target => ['tested', 'saving', 'failed'].includes(items[target.key]?.status ?? '') && items[target.key]?.tested);
    const chosen = ready.filter(target => { const item = items[target.key]; return item.status === 'tested' && item.include && !item.tested?.duplicate; });
    body = <>
      {title(ready.length > 1 ? `Check and save ${ready.length} devices` : 'Check and save')}
      {targets.some(target => items[target.key]?.failure === 'expired') &&
        <p className="notice-inline" role="alert">A connection check expired. Go back and test the expired devices again.</p>}
      <p className="muted">Saving to <strong>{site?.name ?? 'the selected site'}</strong>. Preview a channel to see a picture before you save. Only one preview runs at a time.</p>
      <ul className="review-list">{ready.map(target => {
        const item = items[target.key], tested = item.tested as Tested;
        const video = videoCheck(tested.rtsp);
        const choice = channelChoice[target.key] ?? tested.channels[0]?.index;
        const loadingPicture = preview?.key === target.key && !preview.url && !preview.error;
        const channelName = (index?: number) => tested.channels.find(entry => entry.index === index)?.name ?? `Channel ${index}`;
        return <li key={target.key} className="review-card">
          <header>
            {ready.length > 1 && <input type="checkbox" aria-label={`Save ${target.name}`} checked={!!item.include} disabled={busy !== '' || item.status !== 'tested' || !!tested.duplicate}
              onChange={event => setItems(previous => ({ ...previous, [target.key]: { ...previous[target.key], include: event.target.checked } }))} />}
            <div><strong>{target.name}</strong><small>{target.mode === 'serial' ? `Serial ${maskSerial(target.address)} · P2P` : target.address}{tested.model ? ` · ${tested.model}` : ''}</small></div>
            {item.status === 'tested' && item.viewed === undefined
              ? <Chip kind={item.inventoryOnly ? 'warn' : 'neutral'}>{item.inventoryOnly ? 'Inventory only' : 'Video unverified'}</Chip>
              : <Chip kind={tone(item.status)}>{item.status === 'tested' ? 'Picture verified' : statusText[item.status]}</Chip>}
          </header>
          <p>{tested.channels.length === 1 ? '1 channel found' : `${tested.channels.length} channels found`} · <span className={video.tone === 'warn' ? 'warn-text' : undefined}>{item.viewed === undefined ? video.text : 'Picture received from the selected channel.'}</span></p>
          {tested.warnings.map(warning => <p key={warning} className="muted">{warning}</p>)}
          {item.status === 'failed' && item.message && <p className="error" role="alert">{item.message}</p>}
          {tested.duplicate && <p className="notice-inline">Already added as “{tested.duplicate}”. Open Devices to edit its connection.</p>}
          {tested.managementRefused && <p className="notice-inline">The recorder refused a management request. Check account permissions before testing again.</p>}
          {tested.channels.length > 0 && !probeRefusal(tested) && tested.rtsp !== 'UnsupportedAuth' && <div className="preview-controls">
            {tested.channels.length > 1 && <label>Channel<select value={choice} disabled={busy !== ''} onChange={event => {
              setChannelChoice(previous => ({ ...previous, [target.key]: Number(event.target.value) }));
              setItems(previous => ({ ...previous, [target.key]: { ...previous[target.key], viewed: undefined, inventoryOnly: false } }));
              if (preview?.key === target.key) dropPreview();
            }}>{tested.channels.map(entry => <option key={entry.index} value={entry.index}>{entry.name}</option>)}</select></label>}
            <button type="button" disabled={busy !== '' || loadingPicture || item.status !== 'tested'} onClick={() => void showPreview(target.key, choice)}><Icon name="eye" />{loadingPicture ? 'Getting a picture…' : 'Show preview'}</button>
          </div>}
          {preview?.key === target.key && <div className="preview-frame" aria-live="polite">
            {preview.url ? <img src={preview.url}
                onLoad={() => {
                  if (preview.url === previewUrl.current) setItems(previous => ({ ...previous, [target.key]: { ...previous[target.key], viewed: preview.index } }));
                }}
                onError={() => setPreview({ key: target.key, index: preview.index, error: 'This browser couldn’t display the picture.' })}
                alt={`Preview of ${channelName(preview.index)} on ${target.name}`} />
              : preview.error ? <p className="error" role="alert">No picture from {channelName(preview.index)}. {preview.error} Choose another channel or check the video settings.</p>
                : <p role="status" className="muted">Getting a picture from {channelName(preview.index)}…</p>}
          </div>}
          {!tested.duplicate && item.include && item.viewed === undefined && <label className="check">
            <input type="checkbox" checked={!!item.inventoryOnly} disabled={busy !== '' || loadingPicture} onChange={event => {
              const inventoryOnly = event.target.checked;
              setItems(previous => ({ ...previous, [target.key]: { ...previous[target.key], inventoryOnly } }));
            }} /> Save the device without a picture. Video is unverified.
          </label>}
        </li>;
      })}</ul>
      {problem && <p className="error" role="alert">{problem}</p>}
      <p className="muted" role="status" aria-live="polite">{busy === 'saving' ? 'Saving…' : ''}</p>
    </>;
    footer = <>
      <button type="button" onClick={back} disabled={busy !== ''}>Back</button>
      <button type="button" className="primary" disabled={busy !== '' || !chosen.length || chosen.some(target => {
        const item = items[target.key];
        return !item.tested || !canSave(item.tested, item.viewed, !!item.inventoryOnly);
      })} onClick={() => void save()}>
        {busy === 'saving' ? 'Saving…' : chosen.length > 1 ? `Save ${chosen.length} devices` : 'Save device'}</button>
    </>;
  } else {
    const savedChannels = targets.flatMap(target => {
      const item = items[target.key];
      return item?.saved && item.viewed !== undefined && (!item.tested || !probeRefusal(item.tested)) ? item.saved.channels.map(channel => ({
        id: channel.id, label: `${target.name} · ${channel.name ?? item.tested?.channels.find(entry => entry.index === channel.index)?.name ?? `Channel ${channel.index}`}`,
      })) : [];
    });
    const duplicates = targets.filter(target => items[target.key]?.status === 'tested' && items[target.key]?.tested?.duplicate).length;
    const unsaved = targets.filter(target => items[target.key]?.status === 'tested').length - duplicates;
    body = <>
      {title(counts.saved ? 'Saved' : 'Nothing was saved')}
      <p role="status">{[`${targets.length} selected`, `${counts.saved} saved`, duplicates && `${duplicates} already added`, unsaved && `${unsaved} not saved`, counts.failed && `${counts.failed} failed`].filter(Boolean).join(' · ')}</p>
      <ul className="target-list">{targets.map(target => {
        const item = items[target.key];
        const status = !item ? 'Not tested' : item.status === 'tested' ? 'Not saved'
          : item.status === 'saved' && item.viewed === undefined ? 'Saved · video unverified' : statusText[item.status];
        const kind = item?.status === 'tested' ? 'neutral' : item?.status === 'saved' && item.viewed === undefined ? 'warn' : tone(item?.status);
        return <li key={target.key}><div className="target-head"><strong>{target.name || target.address}</strong><Chip kind={kind}>{status}</Chip></div>
          {item?.status === 'failed' && item.message && <p className="error">{item.message}</p>}</li>;
      })}</ul>
      {savedChannels.length > 0 && <label>Camera to open in live view<select value={liveChoice} onChange={event => setLiveChoice(event.target.value)}>
        {savedChannels.map(channel => <option key={channel.id} value={channel.id}>{channel.label}</option>)}
      </select></label>}
    </>;
    footer = <>
      {counts.failed > 0 && <button type="button" onClick={retryFailed}>Retry failed ({counts.failed})</button>}
      <button type="button" onClick={addAnother}>Add another</button>
      {savedChannels.length > 0
        ? <button type="button" className="primary" onClick={() => { clearDraft(); openLive(liveChoice || savedChannels[0].id); }}><Icon name="video" />Open live view</button>
        : <button type="button" className="primary" onClick={finish}>Done</button>}
    </>;
  }

  return <Modal title="Add connection" onClose={finish} className="connect-dialog">
    <div className="connect-wizard">
      <div className="connect-scroll" ref={scroll}>
        <ol className="wizard-steps connect-steps">{['Method', 'Find', 'Sign in', 'Save'].map((label, index) =>
          <li key={label} className={index === phase ? 'active' : ''} aria-current={index === phase ? 'step' : undefined}><span className="step-number">{index + 1}</span>{label}</li>)}</ol>
        {notice && <p className="notice-inline" role="status">{notice}</p>}
        {stage === 'accounts' && title('Connect an existing account')}
        {site && (stage === 'accounts' || (stage === 'review' && history.at(-1) === 'accounts')) &&
          <section hidden={stage !== 'accounts'}>
            <AccountPanel site={site} sites={sites} onOffers={setOffers} onSiteChange={setSiteId} resume={picks} onPicks={setPicks}
              onDirectTest={testListedCamera} onImported={ids => void refreshCatalog(ids).catch(error => setProblem(message(error)))} />
          </section>}
        {body}
        {problem && stage !== 'review' && <p className="error" role="alert">{problem}</p>}
      </div>
      {footer && <div className="wizard-footer">{footer}</div>}
    </div>
  </Modal>;
}
