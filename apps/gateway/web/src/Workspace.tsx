import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { api, brands, message, type Brand, type Channel, type Device, type Permissions, type Quality, type Site, type User } from './api';
import { DeviceForm, Management, Modal, SiteForm } from './Catalog';
import { FocusVideo, PlaybackVideo, Wall } from './Video';
import { CameraTools, ExportsPanel, type PlaybackRange } from './Parity';
import { Alarms } from './Alarms';
import type { TransportPreference } from './fmp4';
import { BrandCard, Icon, nativeBrands, StatusBar, ThemeButton } from './Chrome';
import { Users } from './Users';
import { AuditTrail, Diagnostics, FindDevices, SetupImport } from './GatewayTools';
import { SiteMap } from './SiteMap';
import { DeviceHealthSettings } from './DeviceHealthSettings';
import { ConnectMethods, ConnectWizard, type WizardStart } from './ConnectWizard';
import { classicSetup, readDraft, readOffWall, rememberOffWall, setClassicSetup, type Method } from './connections';

type Layout = 1 | 2 | 3 | 4;
const grids = { 1: 'One', 2: 'Four', 3: 'Nine', 4: 'Sixteen' } as const;
type SavedLayout = { id: string; name: string; owner: string | null; site_id: string | null; grid: typeof grids[Layout]; slots: (string | null)[] };
const sameLayout = (a: SavedLayout, b: SavedLayout) =>
  a.id === b.id && a.name === b.name && a.owner === b.owner && a.site_id === b.site_id &&
  a.grid === b.grid && a.slots.length === b.slots.length && a.slots.every((slot, index) => slot === b.slots[index]);
type View = 'live' | 'map' | 'alarms' | 'exports' | 'manage' | 'users' | 'audit' | 'settings';
type Prefill = { initialBrand?: Brand; initialAddress?: string };
type CatalogModal = ({ kind: 'site'; site?: Site; needsSite?: boolean; start?: WizardStart } | { kind: 'device'; device?: Device }) & Prefill
  | { kind: 'find' } | { kind: 'import' } | { kind: 'connect'; start?: WizardStart };
const views: Record<View, [string, string, string]> = {
  live: ['Live wall', 'video', ''], alarms: ['Events & Live Alarms', 'bell', 'Motion and alarm clips across sites'],
  map: ['Map', 'map-pin', 'Explore camera locations across Indonesia'],
  manage: ['Fleet & Devices', 'activity', 'Recorder health, locks, and batch diagnostics'],
  exports: ['Exports', 'download', 'Exported clips from your cameras'], settings: ['System Settings', 'settings-2', 'Appearance and session'],
  users: ['Users', 'users', 'Accounts, roles, and camera access'],
  audit: ['Audit Trail', 'shield-check', 'Tamper-evident SHA-256 log and CSV export'],
};

export function Workspace({ user, permissions, signOut, theme, toggleTheme, version }: {
  user: User; permissions?: Permissions; signOut: () => void; theme: 'dark' | 'light'; toggleTheme: () => void; version?: string;
}) {
  const canManageDevices = permissions?.manage_devices ?? false;
  const canManageUsers = permissions?.manage_users ?? false;
  const canViewAudit = permissions?.view_audit ?? false;
  const canManageShared = permissions?.manage_shared_layouts ?? false;
  const [catalog, setCatalog] = useState<{ sites: Site[]; devices: Device[]; channels: Channel[] }>({ sites: [], devices: [], channels: [] });
  const [view, setView] = useState<View>('live');
  const [layout, setLayout] = useState<Layout>(2);
  const [layouts, setLayouts] = useState<SavedLayout[]>([]);
  const [active, setActive] = useState<SavedLayout>();
  const savedActive = useRef<SavedLayout>(undefined);
  const [editing, setEditing] = useState(false);
  const [selectedTile, setSelectedTile] = useState(0);
  const [layoutName, setLayoutName] = useState('');
  const [shared, setShared] = useState(false);
  const [layoutBusy, setLayoutBusy] = useState(false);
  const [quality, setQuality] = useState<Quality>('sub');
  const [transportMode, setTransportMode] = useState<TransportPreference>('auto');
  const [playbackRange, setPlaybackRange] = useState<PlaybackRange | null>(null);
  const [page, setPage] = useState(0);
  const [focusId, setFocus] = useState<string | null>(null);
  const [brand, setBrand] = useState<Brand | 'all'>('all');
  const [siteId, setSite] = useState('');
  const [search, setSearch] = useState('');
  const [drawer, setDrawer] = useState(() => window.innerWidth >= 768);
  const [account, setAccount] = useState(false);
  const [jump, setJump] = useState(false);
  const [jumpSearch, setJumpSearch] = useState('');
  const [shortcuts, setShortcuts] = useState(false);
  const [modal, setModal] = useState<CatalogModal | null>(null);
  const [classic, setClassic] = useState(classicSetup);
  const [offWall, setOffWall] = useState(() => readOffWall(user.id));
  useEffect(() => rememberOffWall(user.id, offWall), [user.id, offWall]);
  const resumed = useRef(false);
  const [retry, setRetry] = useState(0);
  const [error, setError] = useState('');
  const [catalogRequest, setCatalogRequest] = useState(0);
  const [catalogLoading, setCatalogLoading] = useState(true);
  const [catalogError, setCatalogError] = useState('');
  const [devicesLoading, setDevicesLoading] = useState(true);
  const refreshLayouts = useCallback(async (signal?: AbortSignal) => {
    const result = await api<SavedLayout[]>('/layouts', { signal });
    if (!signal?.aborted) setLayouts(result);
    return result;
  }, []);
  const fetchLocations = useCallback(async (signal?: AbortSignal) => {
    const [sites, channels] = await Promise.all([api<Site[]>('/sites', { signal }), api<Channel[]>('/channels', { signal })]);
    return { sites, channels };
  }, []);
  const refresh = useCallback(async () => {
    const [locations, devices] = await Promise.all([fetchLocations(), api<Device[]>('/devices')]);
    setCatalog({ ...locations, devices });
  }, [fetchLocations]);
  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    const failed = (err: unknown) => { if (!signal.aborted) setError(message(err)); };
    void api<Device[]>('/devices', { signal }).then(devices => {
      if (!signal.aborted) setCatalog(catalog => ({ ...catalog, devices }));
    }).catch(failed).finally(() => { if (!signal.aborted) setDevicesLoading(false); });
    void refreshLayouts(signal).catch(failed);
    return () => controller.abort();
  }, [refreshLayouts]);
  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    const timeout = window.setTimeout(() => {
      controller.abort();
      setCatalogError('The request timed out.');
      setCatalogLoading(false);
    }, 15_000);
    setCatalogLoading(true);
    setCatalogError('');
    void fetchLocations(signal).then(locations => {
      if (!signal.aborted) setCatalog(catalog => ({ ...catalog, ...locations }));
    }).catch(err => {
      if (!signal.aborted) setCatalogError(message(err));
    }).finally(() => {
      window.clearTimeout(timeout);
      if (!signal.aborted) setCatalogLoading(false);
    });
    return () => { window.clearTimeout(timeout); controller.abort(); };
  }, [catalogRequest, fetchLocations]);
  useEffect(() => {
    const key = (event: KeyboardEvent) => {
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'k') { event.preventDefault(); setJump(value => !value); }
      if (event.key === 'Escape') { setAccount(false); if (window.innerWidth < 768) setDrawer(false); }
      if (event.key === '?' && !(event.target instanceof HTMLInputElement) && !(event.target instanceof HTMLTextAreaElement)) setShortcuts(true);
    };
    window.addEventListener('keydown', key); return () => window.removeEventListener('keydown', key);
  }, []);
  const { sites, devices, channels } = catalog;
  const query = search.toLocaleLowerCase().trim();
  const filtered = useMemo(() => channels.filter(channel => (brand === 'all' || channel.brand === brand) && (!siteId || channel.site_id === siteId) && (!query || `${channel.name} ${channel.device_name} ${channel.site_name ?? ''}`.toLocaleLowerCase().includes(query))), [channels, brand, siteId, query]);
  const onWall = useMemo(() => offWall.size ? filtered.filter(channel => !offWall.has(channel.id)) : filtered, [filtered, offWall]);
  const pageSize = layout * layout;
  const pageCount = Math.max(1, Math.ceil(onWall.length / pageSize));
  const current = Math.min(page, pageCount - 1);
  const visible = useMemo(() => onWall.slice(current * pageSize, (current + 1) * pageSize), [onWall, current, pageSize]);
  const wallChannels = useMemo(() => active
    ? active.slots.map(id => channels.find(channel => channel.id === id) ?? null)
    : visible, [active, channels, visible]);
  const focus = channels.find(channel => channel.id === focusId);
  const openCamera = (id: string, range?: PlaybackRange) => {
    if (!range && offWall.has(id)) setOffWall(previous => { const next = new Set(previous); next.delete(id); return next; });
    setFocus(id); setPlaybackRange(range ?? null); setView('live'); setJump(false);
    if (window.innerWidth < 768) setDrawer(false);
  };
  useEffect(() => {
    if (catalogLoading || catalogError) return;
    const url = new URL(window.location.href);
    if (url.searchParams.get('view') === 'alarms') {
      setView('alarms');
      url.searchParams.delete('view');
      window.history.replaceState(null, '', url);
      return;
    }
    const id = url.searchParams.get('alarm');
    if (!id) return;
    if (channels.some(channel => channel.id === id && channel.enabled && channel.capabilities.live)) {
      setFocus(id);
      setPlaybackRange(null);
      setView('live');
    }
    url.searchParams.delete('alarm');
    window.history.replaceState(null, '', url);
  }, [channels, catalogLoading, catalogError]);
  const retryLocations = () => setCatalogRequest(request => request + 1);
  const selectView = (next: View) => {
    if (next === 'map') retryLocations();
    setView(next); setAccount(false); setJump(false); if (window.innerWidth < 768) setDrawer(false);
  };
  const resetWall = useCallback(() => { savedActive.current = undefined; setActive(undefined); setEditing(false); setSelectedTile(0); setPage(0); setFocus(null); setPlaybackRange(null); setView('live'); }, []);
  const openSite = useCallback((site: Site) => {
    resetWall();
    setBrand('all'); setSearch(''); setSite(site.id); setPlaybackRange(null);
  }, [resetWall]);
  const resetFilteredWall = () => { if (!active) resetWall(); };
  const saved = async () => {
    await refresh();
    setModal(current => {
      if (current !== modal) return current;
      if (modal?.kind !== 'site' || !modal.needsSite) return null;
      return classic ? { kind: 'device', initialBrand: modal.initialBrand, initialAddress: modal.initialAddress } : { kind: 'connect', start: modal.start };
    });
  };
  const addDevice = (initialBrand?: Brand, initialAddress?: string, method?: Method) => {
    const start: WizardStart | undefined = classic ? undefined : { method, brand: initialBrand };
    if (!sites.length) setModal({ kind: 'site', needsSite: true, initialBrand, initialAddress, start });
    else setModal(classic ? { kind: 'device', initialBrand, initialAddress } : { kind: 'connect', start });
  };
  async function refreshAfterConnection(ids: string[]) {
    setOffWall(previous => new Set([...previous, ...ids]));
    await refresh();
  }
  async function openLive(id: string) {
    setModal(null);
    await refresh().catch(err => setError(message(err)));
    openCamera(id);
  }
  useEffect(() => {
    // A phone that left for a vendor app or a label photo may come back to a reloaded page.
    if (resumed.current || catalogLoading || devicesLoading) return;
    resumed.current = true;
    const draft = canManageDevices && !classic ? readDraft(user.id) : null;
    if (draft && sites.length) setModal(current => current ?? { kind: 'connect', start: { draft } });
  }, [catalogLoading, devicesLoading, canManageDevices, classic, sites.length, user.id]);
  async function removeSite(id: string) {
    await api('/sites/' + encodeURIComponent(id), { method: 'DELETE' });
    if (siteId === id) setSite('');
    await refresh();
  }
  const initials = user.display_name.trim().split(/\s+/).map(word => word[0]).slice(0, 2).join('').toUpperCase();
  const changeGrid = (size: Layout) => {
    if (active && !editing) return;
    if (active) {
      setActive({ ...active, grid: grids[size], slots: Array.from({ length: size * size }, (_, index) => active.slots[index] ?? null) });
      setSelectedTile(index => Math.min(index, size * size - 1));
    } else setPage(Math.floor(current * pageSize / (size * size)));
    setLayout(size); setFocus(null); setQuality(size === 1 ? 'main' : 'sub');
  };
  const layoutPath = (id: string) => '/layouts/' + encodeURIComponent(id);
  const canEditLayout = (saved: SavedLayout) => saved.owner === user.id || (!saved.owner && canManageShared);
  function showLayout(saved: SavedLayout) {
    const size = ([1, 2, 3, 4] as const).find(value => grids[value] === saved.grid) ?? 2;
    savedActive.current = saved;
    setActive(saved); setLayout(size); setQuality(size === 1 ? 'main' : 'sub'); setSelectedTile(0);
    setEditing(false); setFocus(null);
  }
  async function openLayout(id: string) {
    setLayoutBusy(true); setError('');
    try {
      const saved = await api<SavedLayout>(layoutPath(id));
      showLayout(saved); setView('live');
    } catch (err) { setError(message(err)); }
    finally { setLayoutBusy(false); }
  }
  async function saveLayout(update: boolean) {
    if (layoutBusy || (update ? !active : !layoutName.trim())) return;
    setLayoutBusy(true); setError('');
    try {
      if (update && active) {
        const saved = await api<SavedLayout>(layoutPath(active.id), { method: 'PUT', data: active });
        savedActive.current = saved; setActive(saved);
        setEditing(false);
      } else {
        await api('/layouts', { data: {
          name: layoutName.trim(), site_id: null, grid: grids[layout],
          owner: shared && canManageShared ? null : user.id,
          slots: Array.from({ length: pageSize }, (_, index) => wallChannels[index]?.id ?? null),
        } });
        setLayoutName('');
      }
      await refreshLayouts();
    } catch (err) { setError(message(err)); }
    finally { setLayoutBusy(false); }
  }
  async function removeLayout(saved: SavedLayout) {
    setLayoutBusy(true); setError('');
    try {
      await api(layoutPath(saved.id), { method: 'DELETE' });
      if (active?.id === saved.id) resetWall();
      await refreshLayouts();
    } catch (err) { setError(message(err)); }
    finally { setLayoutBusy(false); }
  }
  function assignSlot(id: string | null) {
    if (active && editing) setActive({ ...active, slots: active.slots.map((slot, index) => index === selectedTile ? id : slot) });
  }
  function drawerCamera(channel: Channel) {
    if (editing && active) {
      if (!layoutBusy && channel.capabilities.live) assignSlot(channel.id);
    } else openCamera(channel.id);
  }
  const importSetup = permissions?.import_setup ? () => setModal({ kind: 'import' }) : undefined;
  const dirtyLayout = active && savedActive.current && !sameLayout(active, savedActive.current) ? active.name : undefined;
  async function refreshAfterImport() {
    const previous = savedActive.current;
    setLayoutBusy(true);
    const catalog = refresh().catch(err => setError(message(err)));
    try {
      const savedLayouts = await refreshLayouts();
      if (previous && savedActive.current === previous) {
        const saved = savedLayouts.find(item => item.id === previous.id);
        if (!saved) {
          savedActive.current = undefined; setActive(undefined); setEditing(false);
        } else if (!sameLayout(previous, saved)) showLayout(saved);
      }
      setLayoutBusy(false);
    } catch (err) { setError(message(err)); }
    await catalog;
  }
  const findDevices = permissions?.discover_devices ? () => { if (classic) setModal({ kind: 'find' }); else addDevice(undefined, undefined, 'discover'); } : undefined;
  const showNew = onWall.length < filtered.length && <button onClick={() => {
    const shown = new Set(filtered.map(channel => channel.id));
    setOffWall(previous => new Set([...previous].filter(id => !shown.has(id))));
  }}>Show new cameras</button>;
  return <div className="workspace">
    <nav className="rail" aria-label="Workspace">
      <div className="rail-logo"><img src="/brand/logo.png" alt="Unified VMS" /></div>
      {(['live', 'map', 'alarms', 'manage', 'exports', ...(canManageUsers ? ['users'] : []), ...(canViewAudit ? ['audit'] : [])] as View[]).map(value => <button key={value} className="rail-button" title={views[value][0]} aria-label={views[value][0]} aria-current={view === value ? 'page' : undefined} onClick={() => selectView(value)}><Icon name={views[value][1]} /></button>)}
      <div className="rail-spacer" />
      <button className="rail-button" title="Keyboard shortcuts (?)" aria-label="Keyboard shortcuts" onClick={() => setShortcuts(true)}><Icon name="keyboard" /></button>
      <button className="rail-button" title="System settings" aria-label="System settings" aria-current={view === 'settings' ? 'page' : undefined} onClick={() => selectView('settings')}><Icon name="settings-2" /></button>
    </nav>
    <header className={`topbar${view === 'live' && focus ? ' has-focus' : ''}`}>
      <div className="topbar-start">{view === 'live' ? <>
        <button className="icon-button drawer-toggle" aria-expanded={drawer} aria-controls="sidebar" aria-label={drawer ? 'Hide camera drawer' : 'Show camera drawer'} title={drawer ? 'Hide camera drawer' : 'Show camera drawer'} onClick={() => setDrawer(!drawer)}><Icon name={drawer ? 'panel-left-close' : 'panel-left-open'} /></button><span className="vrule" />
        <button className="view-tab" aria-pressed={!focus && !siteId && !active} onClick={() => { setSite(''); resetWall(); }}>Free view</button>
        {!focus && !active && siteId && <span className="wall-site" title={sites.find(site => site.id === siteId)?.name}>{sites.find(site => site.id === siteId)?.name}</span>}
        {active && <button className="view-tab" aria-pressed={!focus} onClick={() => setFocus(null)}>{active.name}</button>}
        {focus && <button className="view-tab" aria-pressed="true" onClick={() => setFocus(null)}><Icon name="arrow-left" />{focus.name}</button>}
        {canManageDevices && <button className="location-button" onClick={() => setModal({ kind: 'site' })}><Icon name="plus" /><span>Location</span></button>}
      </> : <><h1>{views[view][0]}</h1><span className="vrule" /><span className="page-subtitle muted">{views[view][2]}</span></>}</div>
      <div className="topbar-controls">
        <button className="fleet-pulse" onClick={() => selectView('manage')} title="Open Fleet & devices"><i className={`dot${devices.length ? '' : ' ok'}`} /><span>{channels.length} cams · {devices.length ? `${devices.length} devices` : '0/0 OK'}</span></button>
        <button className="alarm-button" onClick={() => selectView('alarms')}><Icon name="bell" /><span>Alarms</span></button>
        {view === 'live' && (devices.length > 0 || active) && <div className="segmented grid-selector" aria-label="Grid layout">{([1, 2, 3, 4] as const).map(size => <button key={size} className="icon-button" title={`${size}×${size} (${size * size} cameras)`} aria-label={`${size}×${size}`} aria-pressed={!focus && layout === size} disabled={!!active && (!editing || layoutBusy)} onClick={() => changeGrid(size)}><Icon name={size === 1 ? 'square' : size === 2 ? 'grid-2x2' : size === 3 ? 'grid-3x3' : 'grid-4x4'} /></button>)}</div>}
        <button className="quick-jump" aria-label="Quick jump" title="Quick jump (Ctrl+K / ⌘K)" onClick={() => setJump(true)}><Icon name="command" /><span>⌘K</span></button>
        <ThemeButton theme={theme} toggle={toggleTheme} /><button className="avatar" title={user.display_name} aria-label="Account menu" aria-expanded={account} onClick={() => setAccount(!account)}>{initials}</button>
      </div>
    </header>
    <div className="workspace-body">
      {view === 'live' && drawer && <><button className="drawer-backdrop" aria-label="Close camera drawer" onClick={() => setDrawer(false)} /><aside id="sidebar" className="sidebar">
        <header className="drawer-header"><div className="section-head"><span className="eyebrow">CAMERA DRAWER</span>{canManageDevices && <button className="icon-button" aria-label="Add device" title="Add device" onClick={() => addDevice()}><Icon name="plus" /></button>}</div>
          {channels.length > 0 && <label className="search-field"><Icon name="search" /><input aria-label="Search cameras" placeholder="Search cameras, devices, sites…" value={search} onChange={event => { setSearch(event.target.value); setPage(0); }} /></label>}
          <div className="drawer-tabs"><span className="active">Sites</span><button title="Manage sites and devices" onClick={() => selectView('manage')}>Manage</button></div>
        </header>
        <div className="sources">
          {channels.length > 0 && <div className="source-filters"><select aria-label="Filter by site" value={siteId} onChange={event => { setSite(event.target.value); resetFilteredWall(); }}><option value="">All sites</option>{sites.map(site => <option key={site.id} value={site.id}>{site.name}</option>)}</select><select aria-label="Filter by brand" value={brand} onChange={event => { setBrand(event.target.value as Brand | 'all'); resetFilteredWall(); }}><option value="all">All brands</option>{Object.entries(brands).map(([value, label]) => <option key={value} value={value}>{label}</option>)}</select></div>}
          {sites.filter(site => !siteId || site.id === siteId).map(site => <details open key={site.id} className="source-site"><summary><Icon name="chevron-down" /><span>{site.name}</span><span className="meta">{devices.filter(device => device.site_id === site.id).length}</span></summary>{devices.filter(device => device.site_id === site.id && (brand === 'all' || device.brand === brand)).map(device => {
            const deviceChannels = filtered.filter(channel => channel.device_id === device.id);
            if (query && !deviceChannels.length) return null;
            return <details className="source-device" open key={device.id}><summary><Icon name="server" /><span>{device.name}</span><span className="meta">{deviceChannels.length}</span></summary>{deviceChannels.map(channel => <button key={channel.id} aria-pressed={focusId === channel.id} onClick={() => drawerCamera(channel)}><Icon name="camera" /><span>{channel.name}</span></button>)}</details>;
          })}</details>)}
          {!devices.length && <p className="drawer-empty muted">No devices yet</p>}{query && !filtered.length && <p className="muted">No cameras match</p>}
        </div>
        <section className="saved-layouts"><h2>Saved layouts</h2>
          {layouts.map(saved => <div className="layout-row" key={saved.id}>
            <button title={saved.name} aria-pressed={active?.id === saved.id} disabled={layoutBusy} onClick={() => void openLayout(saved.id)}>{saved.name}{!saved.owner && <small>Shared</small>}</button>
            {canEditLayout(saved) && <button className="icon-button" aria-label={`Delete layout ${saved.name}`} disabled={layoutBusy} onClick={() => void removeLayout(saved)}><Icon name="x" /></button>}
          </div>)}
          <form className="layout-save" onSubmit={event => { event.preventDefault(); void saveLayout(false); }}>
            <input aria-label="Layout name" placeholder="Layout name" value={layoutName} onChange={event => setLayoutName(event.target.value)} required maxLength={120} />
            {canManageShared && <label className="check"><input type="checkbox" checked={shared} onChange={event => setShared(event.target.checked)} />Shared</label>}
            <button type="submit" disabled={layoutBusy || !layoutName.trim()}>Save layout</button>
          </form>
        </section>
        <footer className="drawer-footer">{canManageDevices && <button onClick={() => addDevice()}><Icon name="plus" />Add device</button>}<button className="icon-button" title="Manage sites" aria-label="Manage sites" onClick={() => selectView('manage')}><Icon name="settings-2" /></button></footer>
      </aside></>}
      <main className={view === 'live' ? 'content live-content' : 'content page-content'}>
        {error && <div className="error banner" role="alert">{error}<button onClick={() => { setError(''); void refreshAfterImport(); }}>Retry</button></div>}
        {catalogError && <div className="error banner" role="alert">Could not load sites and cameras: {catalogError}<button onClick={retryLocations}>Retry locations</button></div>}
        {view === 'live' && (catalogLoading || devicesLoading ? <div className="wall-message muted">Loading cameras…</div> : focus ? <div className="focus" key={focus.id}>
          <div className="focus-stage">
            {playbackRange
              ? <PlaybackVideo key={`pb:${playbackRange.start}:${playbackRange.end}:${transportMode}:${retry}`} channel={focus} range={playbackRange} mode={transportMode} onClose={() => setPlaybackRange(null)} />
              : <FocusVideo key={`${quality}:${transportMode}:${retry}`} channel={focus} quality={quality} mode={transportMode} />}
            <div className="video-toolbar">
              <button onClick={() => { setPlaybackRange(null); setFocus(null); }}><Icon name="arrow-left" />Back to wall</button>
              {!playbackRange && <div className="segmented" aria-label="Video quality">{(['sub', 'main'] as const).map(value => <button key={value} aria-pressed={quality === value} onClick={() => setQuality(value)}>{value === 'sub' ? 'Sub' : 'Main'}</button>)}</div>}
              <div className="segmented" aria-label="Stream transport">{([['auto', 'H.264'], ['mjpeg', 'MJPEG']] as const).map(([value, label]) => <button key={value} aria-pressed={transportMode === value} onClick={() => setTransportMode(value)}>{label}</button>)}</div>
              <button onClick={() => setRetry(value => value + 1)}><Icon name="refresh-cw" />Retry video</button>
            </div>
          </div>
          <CameraTools channel={focus} quality={quality} onPlay={setPlaybackRange} activePlayback={playbackRange} />
        </div> : !active && !siteId && !devices.length && canManageDevices ? <div className="onboarding-stage"><section className="onboarding">{classic ? <><header><h2>Connect your first recorder or camera</h2><p className="muted">Choose a brand below to connect your device.</p></header><div className="brand-grid">{nativeBrands.map(value => <BrandCard key={value} brand={value} onClick={() => addDevice(value)} />)}</div><div className="actions"><button className="primary" onClick={() => addDevice()}><Icon name="plus" />Add device</button><button onClick={() => addDevice('generic_rtsp')}><Icon name="video" />RTSP camera</button>{findDevices && <button onClick={findDevices}>Scan local network</button>}{importSetup && <button onClick={importSetup}>Import .uvms</button>}</div></>
            : <><header><h2>Connect your first recorder or camera</h2><p className="muted">Choose how to find it. Devices are reached from this gateway’s network.</p></header><ConnectMethods onPick={method => addDevice(undefined, undefined, method)} />{importSetup && <div className="actions"><button onClick={importSetup}>Import .uvms</button></div>}</>}</section></div>
          : active || visible.length ? <>{!active && showNew && <div className="banner">New cameras are off the live wall.{showNew}</div>}
          {active && <div className="layout-toolbar actions">
            <strong>{active.name}</strong>{canEditLayout(active) && (editing ? <>
              <button disabled={layoutBusy} onClick={() => assignSlot(null)}>Clear tile</button>
              <button disabled={layoutBusy} onClick={() => void openLayout(active.id)}>Cancel edit</button>
              <button className="primary" disabled={layoutBusy} onClick={() => void saveLayout(true)}>Update layout</button>
            </> : <button disabled={layoutBusy} onClick={() => setEditing(true)}>Edit layout</button>)}
          </div>}<Wall key={`${layout}:${quality}:${retry}:${active?.id ?? `${current}:${brand}:${siteId}`}`} channels={wallChannels} columns={layout} quality={quality} onFocus={openCamera}
            selected={selectedTile} onSelect={editing && !layoutBusy ? setSelectedTile : undefined} />{!active && pageCount > 1 && <div className="wall-pagination pagination"><button className="icon-button" aria-label="Previous page" disabled={current === 0} onClick={() => setPage(current - 1)}><Icon name="chevron-left" /></button><span>{current + 1} / {pageCount}</span><button className="icon-button" aria-label="Next page" disabled={current + 1 >= pageCount} onClick={() => setPage(current + 1)}><Icon name="chevron-right" /></button></div>}</>
          : showNew ? <div className="wall-message"><h2>Cameras saved</h2><p className="muted">Choose one from the camera drawer or start live view here.</p>{showNew}</div>
          : <div className="wall-message"><h2>No cameras match this view</h2><p className="muted">Change the filters or add a device to start monitoring.</p><button onClick={() => { setSearch(''); setBrand('all'); setSite(''); }}>Clear filters</button></div>)}
        {view === 'audit' && canViewAudit && <AuditTrail />}
        {view === 'map' && (catalogLoading ? <p className="muted" role="status">Loading locations…</p> : !catalogError && <SiteMap sites={sites} channels={channels} open={openSite} />)}
        <Alarms visible={view === 'alarms'} sites={sites} channels={channels} canManageDevices={canManageDevices} open={openCamera} />{view === 'exports' && <ExportsPanel />}
        {view === 'manage' && <Management sites={sites} devices={devices} canManageDevices={canManageDevices}
          addSite={() => setModal({ kind: 'site' })} addDevice={() => addDevice()} findDevices={findDevices} importSetup={importSetup}
          editSite={site => setModal({ kind: 'site', site })} editDevice={device => setModal({ kind: 'device', device })}
          onRemoveSite={removeSite} onRemove={async id => { await api('/devices/' + encodeURIComponent(id), { method: 'DELETE' }); await refresh(); }} />}
        {view === 'users' && canManageUsers && <Users actor={user} sites={sites} channels={channels} />}
        {view === 'settings' && <div className="management">
          <section className="panel"><header className="section-head"><div><h2>Appearance</h2><p className="muted">Light and dark chrome. Video stays dark in both themes.</p></div><button onClick={toggleTheme}><Icon name={theme === 'dark' ? 'sun' : 'moon'} />{theme === 'dark' ? 'Light theme' : 'Dark theme'}</button></header></section>
          {canManageDevices && <section className="panel"><header className="section-head"><div><h2>Device setup</h2><p className="muted">{classic
            ? 'Add device opens the classic form with every connection setting, including cloud access tokens.'
            : 'Add device opens guided setup: network search, label scan, a connection test and a preview before saving.'}</p></div>
            <button role="switch" aria-checked={classic} onClick={() => { setClassicSetup(!classic); setClassic(!classic); }}><Icon name="sliders-horizontal" />Use the classic form</button></header></section>}
          {canManageDevices && <DeviceHealthSettings />}
          {importSetup && <section className="panel"><header className="section-head"><div><h2>Import setup file</h2><p className="muted">Preview collisions and changes before importing a .uvms file.</p></div><button onClick={importSetup}>Import…</button></header></section>}
          {permissions?.export_diagnostics && <Diagnostics />}
          <section className="panel"><h2>Session</h2><p className="muted">Signed in as {user.display_name}. Sessions unlock controls for 12 hours.</p><button onClick={signOut}><Icon name="log-out" />Sign out</button></section>
        </div>}
      </main>
    </div>
    <StatusBar status={`Signed in as ${user.display_name}${user.role ? ` (${({system_owner: 'IT / System owner', administrator: 'Administrator', supervisor: 'Supervisor', operator: 'Operator'} as Record<string, string>)[user.role] ?? user.role})` : ''}`} version={version} />
    {account && <><button className="menu-dismiss" aria-label="Close account menu" onClick={() => setAccount(false)} /><div className="account-menu"><strong>{user.display_name}</strong><span className="muted">{user.role?.replace(/_/g, ' ')}</span><button onClick={() => selectView('settings')}><Icon name="settings-2" />System settings</button><button onClick={signOut}><Icon name="log-out" />Sign out</button></div></>}
    {canManageDevices && modal?.kind === 'site' && <SiteForm site={modal.site} close={() => setModal(null)} saved={() => void saved().catch(err => setError(message(err)))} needsSite={!!modal.needsSite} />}
    {canManageDevices && modal?.kind === 'device' && <DeviceForm device={modal.device} initialBrand={modal.initialBrand} initialAddress={modal.initialAddress} sites={sites} close={() => setModal(null)} saved={() => void saved().catch(err => setError(message(err)))} />}
    {canManageDevices && modal?.kind === 'connect' && <ConnectWizard user={user} sites={sites} devices={devices} start={modal.start}
      close={() => setModal(null)} refreshCatalog={refreshAfterConnection} openLive={id => void openLive(id)}
      openClassic={prefill => setModal({ kind: 'device', initialBrand: prefill?.brand, initialAddress: prefill?.address })} />}
    {findDevices && modal?.kind === 'find' && <FindDevices close={() => setModal(null)} known={devices.map(device => device.host)} choose={device => { if (device.vendor) addDevice(device.vendor, device.address); }} />}
    {importSetup && modal?.kind === 'import' && <SetupImport close={() => setModal(null)} canImportUsers={canManageUsers} dirtyLayout={dirtyLayout} imported={() => void refreshAfterImport()} checked={() => void refresh().catch(err => setError(message(err)))} />}
    {shortcuts && <Modal title="Keyboard shortcuts" onClose={() => setShortcuts(false)}><dl className="shortcut-list"><dt>Quick jump</dt><dd>Ctrl / ⌘ + K</dd><dt>Keyboard shortcuts</dt><dd>?</dd><dt>Close overlay</dt><dd>Escape</dd></dl><button onClick={() => setShortcuts(false)}>Close</button></Modal>}
    {jump && <Modal title="Quick jump" onClose={() => { setJump(false); setJumpSearch(''); }}><input autoFocus aria-label="Search pages and cameras" placeholder="Jump to a camera or page…" value={jumpSearch} onChange={event => setJumpSearch(event.target.value)} /><div className="jump-results">{(Object.entries(views) as [View, [string, string, string]][]).filter(([value, [label]]) => (value !== 'users' || canManageUsers) && (value !== 'audit' || canViewAudit) && label.toLowerCase().includes(jumpSearch.toLowerCase())).map(([value, [label, icon]]) => <button key={value} onClick={() => selectView(value)}><Icon name={icon} />{label}</button>)}{channels.filter(channel => channel.name.toLowerCase().includes(jumpSearch.toLowerCase())).map(channel => <button key={channel.id} onClick={() => drawerCamera(channel)}><Icon name="camera" />{channel.name}</button>)}</div></Modal>}
  </div>;
}
