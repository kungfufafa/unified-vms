import { useCallback, useEffect, useMemo, useState } from 'react';
import { api, brands, message, type Brand, type Channel, type Device, type Permissions, type Quality, type Site, type User } from './api';
import { DeviceForm, Management, Modal, SiteForm } from './Catalog';
import { FocusVideo, Wall } from './Video';
import { CameraTools, ExportsPanel, AlarmsPanel } from './Parity';
import { BrandCard, Icon, nativeBrands, StatusBar, ThemeButton } from './Chrome';
import { Users } from './Users';

type Layout = 1 | 2 | 3 | 4;
type View = 'live' | 'alarms' | 'exports' | 'manage' | 'users' | 'settings';
type CatalogModal = { kind: 'site'; site?: Site; needsSite?: boolean; initialBrand?: Brand } | { kind: 'device'; device?: Device; initialBrand?: Brand };
const views: Record<View, [string, string, string]> = {
  live: ['Live wall', 'video', ''], alarms: ['Events & Live Alarms', 'bell', 'Motion and alarm clips across sites'],
  manage: ['Fleet & Devices', 'activity', 'Recorder health, locks, and batch diagnostics'],
  exports: ['Exports', 'download', 'Exported clips from your cameras'], settings: ['System Settings', 'settings-2', 'Appearance and session'],
  users: ['Users', 'users', 'Accounts, roles, and camera access'],
};

export function Workspace({ user, permissions, signOut, theme, toggleTheme, version }: {
  user: User; permissions?: Permissions; signOut: () => void; theme: 'dark' | 'light'; toggleTheme: () => void; version?: string;
}) {
  const canManageDevices = permissions?.manage_devices ?? false;
  const canManageUsers = permissions?.manage_users ?? false;
  const [catalog, setCatalog] = useState<{ sites: Site[]; devices: Device[]; channels: Channel[] }>({ sites: [], devices: [], channels: [] });
  const [view, setView] = useState<View>('live');
  const [layout, setLayout] = useState<Layout>(2);
  const [quality, setQuality] = useState<Quality>('sub');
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
  const [retry, setRetry] = useState(0);
  const [error, setError] = useState('');
  const [loading, setLoading] = useState(true);
  const refresh = useCallback(async (signal?: AbortSignal) => {
    const [sites, devices, channels] = await Promise.all([api<Site[]>('/sites', { signal }), api<Device[]>('/devices', { signal }), api<Channel[]>('/channels', { signal })]);
    if (!signal?.aborted) setCatalog({ sites, devices, channels });
  }, []);
  useEffect(() => {
    const controller = new AbortController();
    refresh(controller.signal).catch(err => { if (!controller.signal.aborted) setError(message(err)); }).finally(() => { if (!controller.signal.aborted) setLoading(false); });
    return () => controller.abort();
  }, [refresh]);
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
  const pageSize = layout * layout;
  const pageCount = Math.max(1, Math.ceil(filtered.length / pageSize));
  const current = Math.min(page, pageCount - 1);
  const visible = useMemo(() => filtered.slice(current * pageSize, (current + 1) * pageSize), [filtered, current, pageSize]);
  const focus = channels.find(channel => channel.id === focusId);
  const openCamera = (id: string) => { setFocus(id); setView('live'); setJump(false); if (window.innerWidth < 768) setDrawer(false); };
  const selectView = (next: View) => { setView(next); setAccount(false); setJump(false); if (window.innerWidth < 768) setDrawer(false); };
  const resetWall = () => { setPage(0); setFocus(null); setView('live'); };
  const saved = async () => {
    await refresh();
    setModal(current => {
      if (current !== modal) return current;
      return modal?.kind === 'site' && modal.needsSite ? { kind: 'device', initialBrand: modal.initialBrand } : null;
    });
  };
  const addDevice = (initialBrand?: Brand) => setModal(sites.length ? { kind: 'device', initialBrand } : { kind: 'site', needsSite: true, initialBrand });
  async function removeSite(id: string) {
    await api('/sites/' + encodeURIComponent(id), { method: 'DELETE' });
    if (siteId === id) setSite('');
    await refresh();
  }
  const initials = user.display_name.trim().split(/\s+/).map(word => word[0]).slice(0, 2).join('').toUpperCase();
  const changeGrid = (size: Layout) => { setPage(Math.floor(current * pageSize / (size * size))); setLayout(size); setFocus(null); setQuality(size === 1 ? 'main' : 'sub'); };
  return <div className="workspace">
    <nav className="rail" aria-label="Workspace">
      <div className="rail-logo"><img src="/brand/logo.png" alt="Unified VMS" /></div>
      {(['live', 'alarms', 'manage', 'exports', ...(canManageUsers ? ['users'] : [])] as View[]).map(value => <button key={value} className="rail-button" title={views[value][0]} aria-label={views[value][0]} aria-current={view === value ? 'page' : undefined} onClick={() => selectView(value)}><Icon name={views[value][1]} /></button>)}
      <div className="rail-spacer" />
      <button className="rail-button" title="Keyboard shortcuts (?)" aria-label="Keyboard shortcuts" onClick={() => setShortcuts(true)}><Icon name="keyboard" /></button>
      <button className="rail-button" title="System settings" aria-label="System settings" aria-current={view === 'settings' ? 'page' : undefined} onClick={() => selectView('settings')}><Icon name="settings-2" /></button>
    </nav>
    <header className="topbar">
      <div className="topbar-start">{view === 'live' ? <>
        <button className="icon-button drawer-toggle" aria-expanded={drawer} aria-controls="sidebar" aria-label={drawer ? 'Hide camera drawer' : 'Show camera drawer'} title={drawer ? 'Hide camera drawer' : 'Show camera drawer'} onClick={() => setDrawer(!drawer)}><Icon name={drawer ? 'panel-left-close' : 'panel-left-open'} /></button><span className="vrule" />
        <button className="view-tab" aria-pressed={!focus && !siteId} onClick={() => { setSite(''); resetWall(); }}>Free view</button>
        {focus && <button className="view-tab" aria-pressed="true" onClick={() => setFocus(null)}><Icon name="arrow-left" />{focus.name}</button>}
        {canManageDevices && <button className="location-button" onClick={() => setModal({ kind: 'site' })}><Icon name="plus" /><span>Location</span></button>}
      </> : <><h1>{views[view][0]}</h1><span className="vrule" /><span className="page-subtitle muted">{views[view][2]}</span></>}</div>
      <div className="topbar-controls">
        <button className="fleet-pulse" onClick={() => selectView('manage')} title="Open Fleet & devices"><i className={`dot${devices.length ? '' : ' ok'}`} /><span>{channels.length} cams · {devices.length ? `${devices.length} devices` : '0/0 OK'}</span></button>
        <button className="alarm-button" onClick={() => selectView('alarms')}><Icon name="bell" /><span>Alarms</span></button>
        {view === 'live' && devices.length > 0 && <div className="segmented grid-selector" aria-label="Grid layout">{([1, 2, 3, 4] as const).map(size => <button key={size} className="icon-button" title={`${size}×${size} (${size * size} cameras)`} aria-label={`${size}×${size}`} aria-pressed={!focus && layout === size} onClick={() => changeGrid(size)}><Icon name={size === 1 ? 'square' : size === 2 ? 'grid-2x2' : size === 3 ? 'grid-3x3' : 'grid-4x4'} /></button>)}</div>}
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
          {channels.length > 0 && <div className="source-filters"><select aria-label="Filter by site" value={siteId} onChange={event => { setSite(event.target.value); resetWall(); }}><option value="">All sites</option>{sites.map(site => <option key={site.id} value={site.id}>{site.name}</option>)}</select><select aria-label="Filter by brand" value={brand} onChange={event => { setBrand(event.target.value as Brand | 'all'); resetWall(); }}><option value="all">All brands</option>{Object.entries(brands).map(([value, label]) => <option key={value} value={value}>{label}</option>)}</select></div>}
          {sites.filter(site => !siteId || site.id === siteId).map(site => <details open key={site.id} className="source-site"><summary><Icon name="chevron-down" /><span>{site.name}</span><span className="meta">{devices.filter(device => device.site_id === site.id).length}</span></summary>{devices.filter(device => device.site_id === site.id && (brand === 'all' || device.brand === brand)).map(device => {
            const deviceChannels = filtered.filter(channel => channel.device_id === device.id);
            if (query && !deviceChannels.length) return null;
            return <details className="source-device" open key={device.id}><summary><Icon name="server" /><span>{device.name}</span><span className="meta">{deviceChannels.length}</span></summary>{deviceChannels.map(channel => <button key={channel.id} aria-pressed={focusId === channel.id} onClick={() => openCamera(channel.id)}><Icon name="camera" /><span>{channel.name}</span></button>)}</details>;
          })}</details>)}
          {!devices.length && <p className="drawer-empty muted">No devices yet</p>}{query && !filtered.length && <p className="muted">No cameras match</p>}
        </div>
        <footer className="drawer-footer">{canManageDevices && <button onClick={() => addDevice()}><Icon name="plus" />Add device</button>}<button className="icon-button" title="Manage sites" aria-label="Manage sites" onClick={() => selectView('manage')}><Icon name="settings-2" /></button></footer>
      </aside></>}
      <main className={view === 'live' ? 'content live-content' : 'content page-content'}>
        {error && <div className="error banner" role="alert">{error}<button onClick={() => { setError(''); void refresh().catch(err => setError(message(err))); }}>Retry</button></div>}
        {view === 'live' && (loading ? <div className="wall-message muted">Loading cameras…</div> : focus ? <div className="focus" key={focus.id}>
          <div className="focus-stage"><FocusVideo key={`${quality}:${retry}`} channel={focus} quality={quality} /><div className="video-toolbar"><button onClick={() => setFocus(null)}><Icon name="arrow-left" />Back to wall</button><div className="segmented" aria-label="Video quality">{(['sub', 'main'] as const).map(value => <button key={value} aria-pressed={quality === value} onClick={() => setQuality(value)}>{value === 'sub' ? 'Sub' : 'Main'}</button>)}</div><button onClick={() => setRetry(value => value + 1)}><Icon name="refresh-cw" />Retry video</button></div></div><CameraTools channel={focus} quality={quality} />
        </div> : !devices.length && canManageDevices ? <div className="onboarding-stage"><section className="onboarding"><header><h2>Connect your first recorder or camera</h2><p className="muted">Choose a brand below to connect your device.</p></header><div className="brand-grid">{nativeBrands.map(value => <BrandCard key={value} brand={value} onClick={() => addDevice(value)} />)}</div><div className="actions"><button className="primary" onClick={() => addDevice()}><Icon name="plus" />Add device</button><button onClick={() => addDevice('generic_rtsp')}><Icon name="video" />RTSP camera</button></div></section></div>
          : visible.length ? <><Wall key={`${layout}:${current}:${quality}:${retry}:${brand}:${siteId}`} channels={visible} columns={layout} quality={quality} onFocus={openCamera} />{pageCount > 1 && <div className="wall-pagination pagination"><button className="icon-button" aria-label="Previous page" disabled={current === 0} onClick={() => setPage(current - 1)}><Icon name="chevron-left" /></button><span>{current + 1} / {pageCount}</span><button className="icon-button" aria-label="Next page" disabled={current + 1 >= pageCount} onClick={() => setPage(current + 1)}><Icon name="chevron-right" /></button></div>}</>
          : <div className="wall-message"><h2>No cameras match this view</h2><p className="muted">Change the filters or add a device to start monitoring.</p><button onClick={() => { setSearch(''); setBrand('all'); setSite(''); }}>Clear filters</button></div>)}
        {view === 'alarms' && <AlarmsPanel />}{view === 'exports' && <ExportsPanel />}
        {view === 'manage' && <Management sites={sites} devices={devices} canManageDevices={canManageDevices}
          addSite={() => setModal({ kind: 'site' })} addDevice={() => addDevice()}
          editSite={site => setModal({ kind: 'site', site })} editDevice={device => setModal({ kind: 'device', device })}
          onRemoveSite={removeSite} onRemove={async id => { await api('/devices/' + encodeURIComponent(id), { method: 'DELETE' }); await refresh(); }} />}
        {view === 'users' && canManageUsers && <Users actor={user} sites={sites} channels={channels} />}
        {view === 'settings' && <div className="management"><section className="panel"><header className="section-head"><div><h2>Appearance</h2><p className="muted">Light and dark chrome. Video stays dark in both themes.</p></div><button onClick={toggleTheme}><Icon name={theme === 'dark' ? 'sun' : 'moon'} />{theme === 'dark' ? 'Light theme' : 'Dark theme'}</button></header></section><section className="panel"><h2>Session</h2><p className="muted">Signed in as {user.display_name}. Sessions unlock controls for 12 hours.</p><button onClick={signOut}><Icon name="log-out" />Sign out</button></section></div>}
      </main>
    </div>
    <StatusBar status={`Signed in as ${user.display_name}${user.role ? ` (${({system_owner: 'IT / System owner', administrator: 'Administrator', supervisor: 'Supervisor', operator: 'Operator'} as Record<string, string>)[user.role] ?? user.role})` : ''}`} version={version} />
    {account && <><button className="menu-dismiss" aria-label="Close account menu" onClick={() => setAccount(false)} /><div className="account-menu"><strong>{user.display_name}</strong><span className="muted">{user.role?.replace(/_/g, ' ')}</span><button onClick={() => selectView('settings')}><Icon name="settings-2" />System settings</button><button onClick={signOut}><Icon name="log-out" />Sign out</button></div></>}
    {canManageDevices && modal?.kind === 'site' && <SiteForm site={modal.site} close={() => setModal(null)} saved={() => void saved().catch(err => setError(message(err)))} needsSite={!!modal.needsSite} />}
    {canManageDevices && modal?.kind === 'device' && <DeviceForm device={modal.device} initialBrand={modal.initialBrand} sites={sites} close={() => setModal(null)} saved={() => void saved().catch(err => setError(message(err)))} />}
    {shortcuts && <Modal title="Keyboard shortcuts" onClose={() => setShortcuts(false)}><dl className="shortcut-list"><dt>Quick jump</dt><dd>Ctrl / ⌘ + K</dd><dt>Keyboard shortcuts</dt><dd>?</dd><dt>Close overlay</dt><dd>Escape</dd></dl><button onClick={() => setShortcuts(false)}>Close</button></Modal>}
    {jump && <Modal title="Quick jump" onClose={() => { setJump(false); setJumpSearch(''); }}><input autoFocus aria-label="Search pages and cameras" placeholder="Jump to a camera or page…" value={jumpSearch} onChange={event => setJumpSearch(event.target.value)} /><div className="jump-results">{(Object.entries(views) as [View, [string, string, string]][]).filter(([value, [label]]) => (value !== 'users' || canManageUsers) && label.toLowerCase().includes(jumpSearch.toLowerCase())).map(([value, [label, icon]]) => <button key={value} onClick={() => selectView(value)}><Icon name={icon} />{label}</button>)}{channels.filter(channel => channel.name.toLowerCase().includes(jumpSearch.toLowerCase())).map(channel => <button key={channel.id} onClick={() => openCamera(channel.id)}><Icon name="camera" />{channel.name}</button>)}</div></Modal>}
  </div>;
}
