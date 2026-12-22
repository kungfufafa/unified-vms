import { useEffect, useRef, useState, type FormEvent, type ReactNode } from 'react';
import { brands, message, type Site } from './api';
import { Icon } from './Chrome';
import type { CameraPicks } from './connections';
import {
  accountRequest, byDevice, cancelLink, carrySelection, clock, covered, devicePasswordLabel, directTest, maskSerial, matchingCameras, needsUsername, panelEmpty,
  providerNames, relaysVideo, retryable, routeMissing, savedChannels, secondsLeft, selectable, syncedText, tally,
  type AccountPanel as Panel, type AccountProvider, type AccountRequest, type AccountSummary, type CameraChoice,
  type CodeChallenge, type Destination, type DirectTest, type ImportResult, type Offer, type OutcomeKind, type Trial,
} from './vendorAccounts';
import './AccountPanel.css';

type SiteRef = Pick<Site, 'id' | 'name'>;
export type AccountPanelProps = {
  /** Where new accounts are linked and chosen cameras are saved. */
  site: SiteRef;
  /** Names for accounts linked for other sites. */
  sites: SiteRef[];
  /** The vendor the person already picked, signed in to first when nothing is linked. */
  provider?: AccountProvider;
  /** Starts the separate device test after the person confirmed the destination and typed the device's own password. */
  onDirectTest?: (test: DirectTest, channel: number) => Promise<void>;
  /** Vendors with a sign-in on this gateway, a trial that is off included. */
  onOffers?: (providers: AccountProvider[]) => void;
  onSiteChange?: (id: string) => void;
  resume?: CameraPicks;
  onPicks?: (picks: CameraPicks | undefined) => void;
  /** Catalog channel ids of cameras an import saved. */
  onImported?: (channels: string[]) => void;
};

type DirectCamera = CameraChoice & { direct: Destination };
type View =
  | { kind: 'accounts' }
  | { kind: 'sign_in'; provider: AccountProvider; again: AccountSummary | null }
  | { kind: 'import' }
  | { kind: 'unlink' }
  | { kind: 'direct'; camera: DirectCamera };

const sentence = (text: string) => {
  const trimmed = text.trim();
  const capital = trimmed.charAt(0).toUpperCase() + trimmed.slice(1);
  return /[.!?]$/.test(capital) ? capital : `${capital}.`;
};
const plural = (count: number, one: string, many = `${one}s`) => `${count} ${count === 1 ? one : many}`;

function startView(panel: Panel, provider?: AccountProvider): View {
  if (panel.accounts.length || panel.trials.length || !panel.offers.length) return { kind: 'accounts' };
  const offer = panel.offers.find(item => item.provider === provider) ?? panel.offers[0];
  return { kind: 'sign_in', provider: offer.provider, again: null };
}

/** Links existing vendor accounts, imports chosen cameras and manages linked accounts. Renders nothing when no vendor is offered or can be tried and nothing is linked. */
export function AccountPanel({ site, sites, provider, onDirectTest, onImported, onOffers, onSiteChange, resume, onPicks }: AccountPanelProps) {
  const [panel, setPanel] = useState<Panel | null>(null);
  const [loadError, setLoadError] = useState('');
  const [unsupported, setUnsupported] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const [view, setView] = useState<View>({ kind: 'accounts' });
  const [selection, setSelection] = useState<ReadonlySet<string>>(new Set());
  const [username, setUsername] = useState('');
  const [busy, setBusy] = useState('');
  const [error, setError] = useState('');
  const [, setTick] = useState(0);
  const lifetime = useRef<AbortController | null>(null);
  const pending = useRef<CodeChallenge | null>(null);
  const initialPicks = useRef(resume);
  const feedback = useRef<HTMLDivElement>(null);
  const challenge = panel?.challenge ?? null;

  useEffect(() => {
    const controller = new AbortController();
    lifetime.current = controller;
    return () => {
      controller.abort();
      if (pending.current) cancelLink(pending.current.link);
    };
  }, []);
  useEffect(() => { pending.current = challenge; }, [challenge]);
  useEffect(() => {
    if (!challenge) return;
    const timer = window.setInterval(() => setTick(value => value + 1), 1000);
    return () => window.clearInterval(timer);
  }, [challenge]);
  useEffect(() => { if (error) feedback.current?.scrollIntoView({ block: 'nearest' }); }, [error]);
  useEffect(() => {
    const controller = new AbortController();
    setLoadError('');
    accountRequest({ action: 'list' }, controller.signal).then(async next => {
      if (controller.signal.aborted) return;
      const picks = initialPicks.current;
      const account = next.accounts.find(item => item.id === picks?.account);
      if (account && picks) {
        try {
          next = await accountRequest({ action: 'open', account: account.id }, controller.signal);
          if (controller.signal.aborted) return;
          setSelection(carrySelection(new Set(picks.cameras), account.id, next));
        } catch (failure) {
          if (!controller.signal.aborted) setError(sentence(message(failure)));
        }
      }
      if (controller.signal.aborted) return;
      setPanel(next);
      setView(startView(next, provider));
      onOffers?.(covered(next));
    }).catch(failure => {
      if (controller.signal.aborted) return;
      if (routeMissing(failure)) { setUnsupported(true); onOffers?.([]); }
      else setLoadError(sentence(message(failure)));
    });
    return () => controller.abort();
  }, [attempt]);
  useEffect(() => {
    if (panel) onPicks?.(panel.selected ? { account: panel.selected, cameras: [...selection] } : undefined);
  }, [panel, selection, onPicks]);

  async function send(body: AccountRequest, doing: string): Promise<Panel | null> {
    const signal = lifetime.current?.signal;
    const shown = panel?.selected ?? null;
    setBusy(doing); setError('');
    try {
      const next = await accountRequest(body, signal);
      if (signal?.aborted) return null;
      setSelection(chosen => carrySelection(chosen, shown, next));
      setPanel(next);
      return next;
    } catch (failure) {
      if (!signal?.aborted) setError(sentence(message(failure)));
      return null;
    } finally {
      if (!signal?.aborted) setBusy('');
    }
  }

  const dropChallenge = () => setPanel(current => current && { ...current, challenge: null });

  if (unsupported || (panel && panelEmpty(panel))) return null;
  if (!panel) {
    return <section className="account-panel" aria-label="Vendor accounts" aria-busy={!loadError}>
      {loadError
        ? <><p className="error" role="alert">{loadError}</p><button type="button" onClick={() => setAttempt(value => value + 1)}>Retry</button></>
        : <p className="muted" role="status">Loading linked accounts…</p>}
    </section>;
  }

  const current = panel;
  const selected = current.accounts.find(account => account.id === current.selected) ?? null;
  const offered = (name: AccountProvider) => current.offers.some(offer => offer.provider === name);
  const firstOffer = (current.offers.find(offer => offer.provider === provider) ?? current.offers[0])?.provider;

  function linked(next: Panel | null) {
    if (!next || next.challenge) return;
    setUsername('');
    setView({ kind: 'accounts' });
  }
  async function signIn(vendor: AccountProvider, again: AccountSummary | null, { region, password }: Credentials) {
    linked(await send({ action: 'begin', provider: vendor, site: again?.site_id ?? site.id, region, username: username.trim(), password }, 'Signing in…'));
  }
  async function verify(link: CodeChallenge['link'], code: string) {
    const next = await send({ action: 'verify', link, code }, 'Checking the code…');
    if (next) {
      linked(next);
      return;
    }
    // A code works once: whatever went wrong, this sign-in is over.
    cancelLink(link);
    dropChallenge();
    setError(text => text && `${text} Sign in again to get a new code.`);
  }
  async function cancelCode(link: CodeChallenge['link'], restart: boolean) {
    if (!await send({ action: 'cancel', link }, 'Cancelling the sign-in…')) dropChallenge();
    if (!restart) setView({ kind: 'accounts' });
  }
  async function importCameras(cameras: string[]) {
    if (!selected) return;
    const next = await send({ action: 'import', account: selected.id, site: site.id, cameras, save_without_video_check: true }, 'Importing cameras…');
    if (!next) return;
    setView({ kind: 'accounts' });
    setSelection(new Set());
    const channels = savedChannels(next.results);
    if (channels.length) onImported?.(channels);
  }
  async function unlink(account: AccountSummary) {
    if (await send({ action: 'unlink', account: account.id }, 'Unlinking the account…')) setView({ kind: 'accounts' });
  }

  let body: ReactNode;
  if (challenge) {
    body = <CodeForm key={challenge.link + challenge.prompt.kind} challenge={challenge} provider={view.kind === 'sign_in' ? view.provider : null} now={Date.now()} busy={!!busy}
      onVerify={code => void verify(challenge.link, code)} onCancel={restart => void cancelCode(challenge.link, restart)} />;
  } else if (view.kind === 'sign_in') {
    body = <SignInForm key={view.provider} offers={current.offers} provider={view.provider} again={view.again} busy={!!busy}
      username={username} onUsername={setUsername}
      onProvider={next => setView({ kind: 'sign_in', provider: next, again: null })}
      onSubmit={credentials => void signIn(view.provider, view.again, credentials)}
      onCancel={() => setView({ kind: 'accounts' })} />;
  } else if (view.kind === 'import' && selected) {
    body = <ImportConfirm count={selection.size} site={site} relayed={relaysVideo(selected.provider)} busy={!!busy}
      onConfirm={() => void importCameras([...selection])} onCancel={() => setView({ kind: 'accounts' })} />;
  } else if (view.kind === 'unlink' && selected) {
    body = <UnlinkConfirm account={selected} busy={!!busy} onConfirm={() => void unlink(selected)} onCancel={() => setView({ kind: 'accounts' })} />;
  } else if (view.kind === 'direct' && selected && onDirectTest) {
    const camera = view.camera;
    body = <DirectTestForm camera={camera} provider={selected.provider} onCancel={() => setView({ kind: 'accounts' })}
      busy={!!busy} onSubmit={async credentials => {
        if (busy) return;
        setBusy('Testing the device…'); setError('');
        try {
          await onDirectTest(directTest(site.id, camera, credentials), camera.channel);
          setView({ kind: 'accounts' });
        } catch (error) {
          if (!lifetime.current?.signal.aborted) setError(sentence(message(error)));
        } finally {
          setBusy('');
        }
      }} />;
  } else {
    body = <>
      <AccountList accounts={current.accounts} selected={current.selected} sites={sites} now={Date.now()} busy={!!busy}
        onOpen={account => void send({ action: 'open', account: account.id }, 'Opening the account…')}
        onAdd={firstOffer ? () => setView({ kind: 'sign_in', provider: firstOffer, again: null }) : undefined} />
      {selected && <AccountDetail account={selected} offered={offered(selected.provider)} syncError={current.sync_error} busy={!!busy}
        onSync={() => void send({ action: 'sync', account: selected.id }, 'Syncing the camera list…')}
        onSignInAgain={() => setView({ kind: 'sign_in', provider: selected.provider, again: selected })}
        onUnlink={() => setView({ kind: 'unlink' })} />}
      {selected && current.results.length > 0 && <ImportSummary results={current.results} cameras={current.cameras}
        busy={!!busy || selected.status !== 'active'} onRetry={ids => void importCameras(ids)} />}
      {selected && <CameraPicker key={selected.id} cameras={current.cameras} provider={selected.provider} selection={selection} onSelection={setSelection}
        busy={!!busy} importable={selected.status === 'active' && offered(selected.provider)}
        onImport={() => setView({ kind: 'import' })}
        onDirect={onDirectTest ? camera => setView({ kind: 'direct', camera }) : undefined} />}
      {current.trials.length > 0 && <TrialList trials={current.trials} busy={!!busy}
        onToggle={(vendor, enabled) => void send({ action: 'trial', provider: vendor, enabled }, 'Saving…')} />}
    </>;
  }

  return <section className="account-panel" aria-label="Vendor accounts" aria-busy={!!busy}>
    {onSiteChange && sites.length > 1 && !challenge && (view.kind === 'accounts' || (view.kind === 'sign_in' && !view.again)) &&
      <label>Destination site<select disabled={!!busy} value={site.id} onChange={event => onSiteChange(event.target.value)}>
        {sites.map(item => <option key={item.id} value={item.id}>{item.name}</option>)}
      </select></label>}
    <div ref={feedback} className="account-feedback">
      {busy && <p className="muted" role="status"><Icon name="loader-circle" />{busy}</p>}
      {error && <p className="error" role="alert">{error}</p>}
    </div>
    {body}
  </section>;
}

function StatusPill({ status }: { status: AccountSummary['status'] }) {
  const [tone, label] = status === 'active' ? ['', 'Signed in'] : status === 'needs_sign_in' ? ['warn', 'Needs sign-in'] : ['warn', 'Access turned off'];
  return <span className={`status-pill ${tone}`}>{label}</span>;
}

export function AccountList({ accounts, selected, sites, now, busy, onOpen, onAdd }: {
  accounts: AccountSummary[]; selected: string | null; sites: SiteRef[]; now: number; busy: boolean;
  onOpen: (account: AccountSummary) => void; onAdd?: () => void;
}) {
  const siteName = (id: string) => sites.find(item => item.id === id)?.name ?? 'Another site';
  return <section className="account-list" aria-labelledby="account-list-title">
    <header className="section-head">
      <h2 id="account-list-title">Linked accounts</h2>
      {onAdd && <button type="button" onClick={onAdd} disabled={busy}><Icon name="plus" />{accounts.length ? 'Add another account' : 'Connect an account'}</button>}
    </header>
    {accounts.length
      ? <ul>{accounts.map(account => <li key={account.id}>
        <button type="button" aria-pressed={account.id === selected} disabled={busy} onClick={() => onOpen(account)}>
          <span className="account-name"><strong>{providerNames[account.provider]}</strong><span>{account.label}</span></span>
          <span className="meta">{siteName(account.site_id)} · {account.region} · {syncedText(account.last_sync_at, now)}</span>
          <StatusPill status={account.status} />
        </button>
      </li>)}</ul>
      : <p className="muted">No account is linked yet.</p>}
  </section>;
}

/** Sign-ins no real account has proven yet, each with its switch. */
export function TrialList({ trials, busy, onToggle }: {
  trials: Trial[]; busy: boolean; onToggle: (provider: AccountProvider, enabled: boolean) => void;
}) {
  return <section className="account-trials" aria-labelledby="account-trials-title">
    <h3 id="account-trials-title">Experimental sign-in</h3>
    <p className="muted">Built from public documentation and open-source projects, and tested only against a simulator. No real account has confirmed it yet, and the vendor can change or refuse it. Check the vendor’s terms before you turn it on, and use only accounts you may use.</p>
    <ul>{trials.map(({ provider, on }) => <li key={provider}>
      <div>
        <strong>{providerNames[provider]}</strong>
        <p className="muted">{on ? 'Trial on. Turning it off stops its sync and the video of cameras imported through it.'
          : 'Trial off. Nothing is sent to the vendor until you turn it on and sign in.'}</p>
      </div>
      <button type="button" disabled={busy} onClick={() => onToggle(provider, !on)}>
        {on ? `Turn off the ${providerNames[provider]} trial` : `Try ${providerNames[provider]} sign-in`}
      </button>
    </li>)}</ul>
  </section>;
}

function PermissionHelp({ provider }: { provider: AccountProvider }) {
  if (provider !== 'imou_life') return <p className="muted">Ask the camera’s owner to share it with this account, then retry.</p>;
  return <div className="notice account-help">
    <Icon name="info" />
    <div>
      <strong>Allow this app in Imou Life</strong>
      <ol>
        <li>Open Imou Life on a phone or PC with the account that owns the cameras.</li>
        <li>Go to Me → Settings → Account and Security → Third-Party Client Authorization.</li>
        <li>Turn on the cameras you chose, then come back and retry.</li>
      </ol>
    </div>
  </div>;
}

export function AccountDetail({ account, offered, syncError, busy, onSync, onSignInAgain, onUnlink }: {
  account: AccountSummary; offered: boolean; syncError: string | null; busy: boolean;
  onSync: () => void; onSignInAgain: () => void; onUnlink: () => void;
}) {
  const name = providerNames[account.provider];
  const active = account.status === 'active';
  return <section className="account-detail" aria-labelledby="account-detail-title">
    <header className="section-head">
      <div>
        <h3 id="account-detail-title">{name} · {account.label}</h3>
        <p className="muted">{plural(account.cameras, 'camera')} listed · {account.imported} imported</p>
      </div>
      <div className="actions">
        {offered && active && <button type="button" onClick={onSync} disabled={busy}><Icon name="refresh-cw" />Sync</button>}
        {offered && !active && <button type="button" className="primary" onClick={onSignInAgain} disabled={busy}><Icon name="key-round" />Sign in again</button>}
        <button type="button" className="danger" onClick={onUnlink} disabled={busy}><Icon name="trash-2" />Unlink</button>
      </div>
    </header>
    {!offered && <p className="notice"><Icon name="info" />Linking {name} accounts is turned off on this gateway. You can still unlink this one. {relaysVideo(account.provider)
      ? 'Cameras imported through it show no video until it is on again.' : 'Cameras imported from it stay.'}</p>}
    {offered && account.status === 'needs_sign_in' && <p className="notice"><Icon name="key-round" />The {name} session ended. Sign in again to sync or import.</p>}
    {offered && account.status === 'access_revoked' && <>
      <p className="notice"><Icon name="lock" />The account owner turned off access for this app. Allow it again, then sign in again.</p>
      <PermissionHelp provider={account.provider} />
    </>}
    {syncError && <div className="notice">
      <Icon name="triangle-alert" />
      <div><strong>The camera list couldn’t be synced</strong><p>{sentence(syncError)} The list below is from the last sync.</p></div>
      {offered && active && <button type="button" onClick={onSync} disabled={busy}>Sync again</button>}
    </div>}
  </section>;
}

function cameraNote(camera: CameraChoice): string | null {
  if (camera.added) return 'Already added';
  if (camera.missing) return 'No longer listed';
  if (camera.access === 'needs_permission') return 'Needs the owner’s permission';
  if (!camera.importable) return 'Can’t be imported';
  return null;
}

export function CameraPicker({ cameras, provider, selection, onSelection, busy, importable, onImport, onDirect }: {
  cameras: CameraChoice[]; provider: AccountProvider; selection: ReadonlySet<string>; onSelection: (selection: ReadonlySet<string>) => void;
  busy: boolean; importable: boolean; onImport: () => void; onDirect?: (camera: DirectCamera) => void;
}) {
  const [search, setSearch] = useState('');
  const visible = matchingCameras(cameras, search);
  const choosable = importable ? visible.filter(selectable).map(camera => camera.id) : [];
  const canChoose = new Set(choosable);
  const allChosen = choosable.length > 0 && choosable.every(id => selection.has(id));
  const toggle = (ids: string[], on: boolean) => {
    const next = new Set(selection);
    for (const id of ids) if (on) next.add(id); else next.delete(id);
    onSelection(next);
  };
  const waiting = visible.some(camera => camera.access === 'needs_permission' && !camera.missing);
  return <section className="account-cameras" aria-labelledby="account-cameras-title">
    <header className="section-head">
      <h3 id="account-cameras-title">{importable ? 'Choose cameras' : 'Cameras'}</h3>
      {choosable.length > 1 && <button type="button" disabled={busy} onClick={() => toggle(choosable, !allChosen)}>
        {search.trim() ? (allChosen ? 'Clear matches' : `Select importable matches (${choosable.length})`)
          : (allChosen ? 'Clear selection' : `Select all importable (${choosable.length})`)}
      </button>}
    </header>
    {!cameras.length && <p className="muted">This account lists no cameras. Sync again after adding cameras in the vendor’s app.</p>}
    {cameras.length > 0 && <label>Search cameras<input type="search" autoComplete="off" value={search}
      onChange={event => setSearch(event.currentTarget.value)} placeholder="Recorder, camera or channel number" /></label>}
    {search.trim() && <span role="status">{visible.length} of {cameras.length} cameras shown</span>}
    {byDevice(visible).map(group => {
      const ids = group.cameras.filter(camera => canChoose.has(camera.id)).map(camera => camera.id);
      const groupChosen = ids.length > 0 && ids.every(id => selection.has(id));
      return <div key={group.key} className="camera-group" role="group" aria-label={group.device}>
        <header>
          <strong>{group.device}</strong>
          <span className="meta">{plural(group.cameras.length, 'camera')}</span>
          {ids.length > 1 && <button type="button" disabled={busy} onClick={() => toggle(ids, !groupChosen)}>
            {groupChosen ? 'Clear' : `Select ${ids.length}`}
          </button>}
        </header>
        <ul>{group.cameras.map(camera => {
          const note = cameraNote(camera);
          const direct = camera.direct;
          return <li key={camera.id}>
            <label className="camera-choice">
              <input type="checkbox" checked={selection.has(camera.id)} disabled={busy || !canChoose.has(camera.id)}
                onChange={event => toggle([camera.id], event.target.checked)} />
              <span>
                <strong>{camera.name}</strong>
                <span className="meta">
                  Channel {camera.channel}
                  {camera.ownership !== 'unknown' && ` · ${camera.ownership === 'own' ? 'Own' : 'Shared'}`}
                  {camera.online !== null && <> · <span className={`dot ${camera.online ? 'ok' : ''}`} /> {camera.online ? 'Online' : 'Offline'}</>}
                </span>
                {note && <span className="camera-note">{note}</span>}
              </span>
            </label>
            {direct && onDirect && !camera.missing && camera.access === 'allowed' && <button type="button" disabled={busy} onClick={() => onDirect({ ...camera, direct })}>
              <Icon name="video" />Check video
            </button>}
          </li>;
        })}</ul>
      </div>;
    })}
    {waiting && importable && <PermissionHelp provider={provider} />}
    {importable && (choosable.length > 0 || selection.size > 0) && <footer className="account-import-bar">
      <span>{selection.size} selected</span>
      <button type="button" className="primary" disabled={busy || !selection.size} onClick={onImport}>
        <Icon name="download" />Import {plural(selection.size, 'camera')}
      </button>
    </footer>}
  </section>;
}

export function ImportConfirm({ count, site, relayed, busy, onConfirm, onCancel }: {
  count: number; site: SiteRef; relayed: boolean; busy: boolean; onConfirm: () => void; onCancel: () => void;
}) {
  const [agreed, setAgreed] = useState(false);
  return <form className="account-confirm" onSubmit={event => { event.preventDefault(); if (agreed) onConfirm(); }}>
    <h3>Import {plural(count, 'camera')} to {site.name}</h3>
    <ul>
      <li>Only the camera list is saved. No password is saved, and no video is checked.</li>
      <li>{relayed
        ? 'Video comes through the account. A camera with encrypted video also needs the verification code on its label, added later under Edit device.'
        : 'Video may still need the camera’s local network, a gateway there, the owner’s permission or the device password.'}</li>
      <li>Cameras already in the catalog aren’t added twice.</li>
    </ul>
    <label className="check"><input type="checkbox" checked={agreed} onChange={event => setAgreed(event.target.checked)} required />
      Save these cameras without a video check</label>
    <div className="actions account-actions">
      <button type="submit" className="primary" disabled={busy || !agreed}>Import {plural(count, 'camera')}</button>
      <button type="button" onClick={onCancel} disabled={busy}>Back</button>
    </div>
  </form>;
}

const outcomeCounts: [OutcomeKind, (count: number) => string][] = [
  ['saved', count => `${count} saved`],
  ['already_added', count => `${count} already added`],
  ['needs_permission', count => `${count} ${count === 1 ? 'needs' : 'need'} permission`],
  ['needs_camera_access', count => `${count} ${count === 1 ? 'needs' : 'need'} local access`],
  ['needs_review', count => `${count} to check by hand`],
  ['not_listed', count => `${count} no longer listed`],
  ['failed', count => `${count} failed`],
];
const outcomeReasons: Partial<Record<OutcomeKind, string>> = {
  needs_permission: 'The owner has to allow this camera first.',
  needs_camera_access: 'Only its listing is known. Reach it on its local network or through a gateway there.',
  needs_review: 'Its device is already in the catalog elsewhere, or another device uses its address. Check it by hand.',
  not_listed: 'The account no longer lists it.',
  failed: 'It couldn’t be saved. Retrying may work.',
};

export function ImportSummary({ results, cameras, busy, onRetry }: {
  results: ImportResult[]; cameras: CameraChoice[]; busy: boolean; onRetry: (ids: string[]) => void;
}) {
  const counts = tally(results);
  const retry = retryable(results);
  const names = new Map(cameras.map(camera => [camera.id, `${camera.device_name} · ${camera.name}`]));
  const open = results.filter(result => outcomeReasons[result.outcome]);
  return <section className="import-summary" aria-labelledby="import-summary-title">
    <h3 id="import-summary-title">Import summary</h3>
    <p><strong>{results.length} selected</strong> → {outcomeCounts.filter(([kind]) => counts[kind]).map(([kind, text]) => text(counts[kind])).join(', ')}</p>
    {open.length > 0 && <ul className="items">{open.map(result => <li key={result.id}>
      <div><strong>{names.get(result.id) ?? 'Camera'}</strong><p className="muted">{outcomeReasons[result.outcome]}</p></div>
    </li>)}</ul>}
    {(counts.saved > 0 || counts.already_added > 0) && <p className="muted">Saved cameras haven’t shown video here yet. Check one from the camera list to see a picture.</p>}
    {retry.length > 0 && <button type="button" onClick={() => onRetry(retry)} disabled={busy}><Icon name="refresh-cw" />Retry {plural(retry.length, 'camera')}</button>}
  </section>;
}

export function UnlinkConfirm({ account, busy, onConfirm, onCancel }: {
  account: AccountSummary; busy: boolean; onConfirm: () => void; onCancel: () => void;
}) {
  const name = providerNames[account.provider];
  return <section className="account-confirm" aria-labelledby="unlink-title">
    <h3 id="unlink-title">Unlink {name} · {account.label}?</h3>
    <ul>
      <li>The gateway ends its {name} session and forgets the account’s camera list.</li>
      <li>{plural(account.imported, 'camera')} imported from it and every device added directly stay in the catalog.</li>
      {relaysVideo(account.provider) && <li>Cameras watched through the account show no video until it is linked again.</li>}
      <li>Nothing changes in the {name} app.</li>
    </ul>
    <div className="actions account-actions">
      <button type="button" className="danger" onClick={onConfirm} disabled={busy}><Icon name="trash-2" />Unlink account</button>
      <button type="button" onClick={onCancel} disabled={busy}>Keep account</button>
    </div>
  </section>;
}

type Credentials = { region: string | null; password: string };

function PasswordInput({ name, label, maxLength }: { name: string; label: string; maxLength: number }) {
  const [shown, setShown] = useState(false);
  return <label>{label}<span className="password-field">
    <input name={name} type={shown ? 'text' : 'password'} autoComplete="off" autoCapitalize="none" spellCheck={false} required maxLength={maxLength} />
    <button type="button" className="icon-button" aria-label={shown ? 'Hide password' : 'Show password'} onClick={() => setShown(!shown)}>
      <Icon name={shown ? 'eye-off' : 'eye'} />
    </button>
  </span></label>;
}

/** Reads a secret field and empties it, so it lives only in the request it is sent with. */
function takeField(form: HTMLFormElement, name: string): string {
  const field = form.elements.namedItem(name);
  if (!(field instanceof HTMLInputElement)) return '';
  const value = field.value;
  field.value = '';
  return value;
}

export function SignInForm({ offers, provider, again, username, onUsername, onProvider, busy, onSubmit, onCancel }: {
  offers: Offer[]; provider: AccountProvider; again: AccountSummary | null; username: string; onUsername: (value: string) => void;
  onProvider: (provider: AccountProvider) => void; busy: boolean; onSubmit: (credentials: Credentials) => void; onCancel: () => void;
}) {
  const offer = offers.find(item => item.provider === provider);
  const name = providerNames[provider];
  if (!offer) return <div className="account-confirm">
    <p className="notice"><Icon name="info" />Linking {name} accounts isn’t available on this gateway.</p>
    <div className="actions"><button type="button" onClick={onCancel}>Back</button></div>
  </div>;
  const regions = offer.regions.kind === 'choose' ? offer.regions.regions : null;
  const startRegion = again && regions?.includes(again.region) ? again.region : regions?.length === 1 ? regions[0] : '';
  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const form = event.currentTarget;
    const region = new FormData(form).get('region');
    const password = takeField(form, 'password');
    if (busy || !password) return;
    onSubmit({ region: typeof region === 'string' && region ? region : null, password });
  }
  return <form className="account-sign-in" onSubmit={submit}>
    <h3>{again ? `Sign in to ${again.label} again` : `Connect your ${name} account`}</h3>
    {!again && offers.length > 1 && <div className="account-providers" role="group" aria-label="Vendor">
      {offers.map(item => <button type="button" key={item.provider} aria-pressed={item.provider === provider} disabled={busy}
        onClick={() => onProvider(item.provider)}>{providerNames[item.provider]}</button>)}
    </div>}
    {regions && <label>Account region
      <select name="region" required defaultValue={startRegion} disabled={busy}>
        <option value="" disabled>Choose the account’s region</option>
        {regions.map(region => <option key={region} value={region}>{region}</option>)}
      </select>
    </label>}
    <label>{name} email, phone number or username
      <input name="username" value={username} onChange={event => onUsername(event.target.value)} autoComplete="off" autoCapitalize="none"
        spellCheck={false} required maxLength={254} disabled={busy} />
    </label>
    <PasswordInput name="password" label={`${name} password`} maxLength={256} />
    {offer.trial && <p className="notice"><Icon name="triangle-alert" />This sign-in is experimental: no real account has confirmed it yet. It uses the {name} account’s own username and password, not Google, Facebook or Apple sign-in, and takes one of the account’s device slots.</p>}
    <p className="muted">Sent once to {name} through this gateway to sign in, then forgotten. The gateway keeps only the account’s session{offer.persistent_sessions ? '' : ', until it restarts'}.</p>
    <p className="muted">Next, choose cameras to import. {relaysVideo(provider) ? 'Their video comes through the account.'
      : 'Their video may still need the local network, the owner’s permission or the device password.'}</p>
    <div className="actions account-actions">
      <button type="submit" className="primary" disabled={busy}><Icon name="key-round" />Sign in</button>
      <button type="button" onClick={onCancel} disabled={busy}>Cancel</button>
    </div>
  </form>;
}

export function CodeForm({ challenge, provider, now, busy, onVerify, onCancel }: {
  challenge: CodeChallenge; provider: AccountProvider | null; now: number; busy: boolean;
  onVerify: (code: string) => void; onCancel: (restart: boolean) => void;
}) {
  const [problem, setProblem] = useState('');
  const left = secondsLeft(challenge.expires_at, now);
  const expired = left === 0;
  const vendor = provider ? providerNames[provider] : 'The vendor';
  const { prompt } = challenge;
  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const code = takeField(event.currentTarget, 'code').replace(/\s+/g, '');
    if (busy || expired || !code) return;
    if (code.length > 32 || /[\p{Cc}]/u.test(code)) { setProblem('Enter the code exactly as it was sent.'); return; }
    setProblem('');
    onVerify(code);
  }
  return <form className="account-code" onSubmit={submit}>
    {prompt.kind === 'sent' ? <>
      <h3>Enter the verification code</h3>
      <p className="muted">{vendor} sent a code{prompt.to ? ` to ${prompt.to}` : ''}. You can switch apps to read it, then come back here.</p>
    </> : <>
      <h3>Enter the characters in the picture</h3>
      <p className="muted">{vendor} asks this to make sure a person signs in. Start again to get another picture.</p>
      {prompt.url ? <img className="account-picture" src={prompt.url} alt="Characters to read" />
        : <p className="error" role="alert">The picture can’t be shown. Start again to get another one.</p>}
    </>}
    {challenge.wrong && <p className="error" role="alert">That wasn’t right. Check it and enter it again. Too many wrong tries block the account for a while.</p>}
    <label>{prompt.kind === 'sent' ? 'Verification code' : 'Characters'}
      <input name="code" autoComplete={prompt.kind === 'sent' ? 'one-time-code' : 'off'} autoCapitalize="none" autoCorrect="off" spellCheck={false} enterKeyHint="done"
        maxLength={40} required autoFocus disabled={busy || expired} />
    </label>
    {expired
      ? <p className="error" role="alert">This code expired. Start again to get a new one.</p>
      : <p className="meta">Expires in {clock(left)}</p>}
    {problem && <p className="error" role="alert">{problem}</p>}
    <div className="actions account-actions">
      {expired
        ? <button type="button" className="primary" onClick={() => onCancel(true)} disabled={busy}>Start again</button>
        : <button type="submit" className="primary" disabled={busy}><Icon name="check" />Verify</button>}
      {!expired && prompt.kind === 'image' && <button type="button" onClick={() => onCancel(true)} disabled={busy}>Start again</button>}
      <button type="button" onClick={() => onCancel(false)} disabled={busy}>Cancel</button>
    </div>
  </form>;
}

export function DirectTestForm({ busy, camera, provider, onSubmit, onCancel }: {
  busy?: boolean; camera: DirectCamera; provider: AccountProvider; onSubmit: (credentials: { username?: string; password: string }) => void; onCancel: () => void;
}) {
  const { brand, mode, host } = camera.direct;
  const withUsername = needsUsername(brand);
  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const form = event.currentTarget;
    const username = String(new FormData(form).get('username') ?? '').trim();
    const password = takeField(form, 'password');
    if (!password || (withUsername && !username)) return;
    onSubmit(withUsername ? { username, password } : { password });
  }
  return <form className="account-direct" onSubmit={submit}>
    <h3>Check video from {camera.device_name}</h3>
    <dl>
      <dt>Destination</dt>
      <dd>{brands[brand]} · {mode === 'local' ? `Local network · ${host}` : `P2P through the vendor’s service · SN ${maskSerial(host)}`}</dd>
      <dt>Camera</dt>
      <dd>{camera.name} · channel {camera.channel}</dd>
    </dl>
    <label className="check"><input type="checkbox" name="confirm" required />
      {mode === 'local' ? `This is my ${brands[brand]} device at ${host}.` : `This is my ${brands[brand]} device with serial number ending ${host.slice(-4)}.`}</label>
    {withUsername && <label>Device username
      <input name="username" defaultValue="admin" autoComplete="off" autoCapitalize="none" spellCheck={false} required maxLength={64} />
    </label>}
    <PasswordInput name="password" label={devicePasswordLabel[brand] ?? 'Device password'} maxLength={128} />
    <p className="muted">Use the device’s own password, not your {providerNames[provider]} password. It goes only to this device test.</p>
    <div className="actions account-actions">
      <button type="submit" disabled={busy} className="primary"><Icon name="video" />Test connection</button>
      <button type="button" disabled={busy} onClick={onCancel}>Back</button>
    </div>
  </form>;
}
