import { useCallback, useEffect, useMemo, useState, type FormEvent } from 'react';
import { createRoot } from 'react-dom/client';
import { api, brands, message, onSessionExpired, type Brand, type Channel, type Device, type Health, type Permissions, type Quality, type Site, type User } from './api';
import { DeviceForm, Management, SiteForm } from './Catalog';
import { Users } from './Users';
import { FocusVideo, Wall } from './Video';
import { CameraTools, ExportsPanel, AlarmsPanel } from './Parity';
import './style.css';

type Layout = 1 | 2 | 3;
type Theme = 'dark' | 'light';
type View = 'live' | 'alarms' | 'exports' | 'manage' | 'users';
type AuthResult = { user: User; permissions: Permissions };
const views: Record<View, string> = { live: 'Live wall', alarms: 'Alarms', exports: 'Exports', manage: 'Devices & sites', users: 'Users' };
type CatalogModal = { kind: 'site'; site?: Site; needsSite?: boolean } | { kind: 'device'; device?: Device };

function ThemeButton({ theme, toggle }: { theme: Theme; toggle: () => void }) {
  return <button onClick={toggle} aria-label={theme === 'dark' ? 'Switch to light theme' : 'Switch to dark theme'}>{theme === 'dark' ? '☼ Light' : '☾ Dark'}</button>;
}

function Auth({ health, notice, signedIn }: { health: Health | null; notice: string; signedIn: (result: AuthResult) => void }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const setup = health?.needs_bootstrap;
  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const data = Object.fromEntries(new FormData(event.currentTarget));
    setBusy(true);
    setError('');
    try { signedIn(await api<AuthResult>(setup ? '/bootstrap' : '/auth/login', { data, auth: false })); }
    catch (err) { setError(message(err)); }
    finally { setBusy(false); }
  }
  return <main className="login panel">
    <h1>{!health ? 'Connecting to gateway' : setup ? 'Create administrator' : 'Sign in'}</h1>
    <p className="muted">{setup ? 'Set up the first account from the gateway machine.' : 'Access your cameras from one place.'}</p>
    {health && <form onSubmit={submit}>
      <label>Username<input name="username" autoComplete="username" required /></label>
      {setup && <label>Display name<input name="display_name" autoComplete="name" required /></label>}
      <label>Password<input name="password" type="password" autoComplete={setup ? 'new-password' : 'current-password'} required /></label>
      <button className="primary" disabled={busy}>{setup ? 'Create and sign in' : 'Sign in'}</button>
    </form>}
    {(error || notice) && <p className="error" role="alert">{error || notice}</p>}
  </main>;
}

function Workspace({ user, permissions, signOut, theme, toggleTheme }: {
  user: User; permissions?: Permissions; signOut: () => void; theme: Theme; toggleTheme: () => void;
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
  const [drawer, setDrawer] = useState(false);
  const [modal, setModal] = useState<CatalogModal | null>(null);
  const [retry, setRetry] = useState(0);
  const [error, setError] = useState('');
  const [loading, setLoading] = useState(true);
  const refresh = useCallback(async (signal?: AbortSignal) => {
    const [sites, devices, channels] = await Promise.all([
      api<Site[]>('/sites', { signal }), api<Device[]>('/devices', { signal }), api<Channel[]>('/channels', { signal }),
    ]);
    if (!signal?.aborted) setCatalog({ sites, devices, channels });
  }, []);
  useEffect(() => {
    const controller = new AbortController();
    refresh(controller.signal).catch(err => {
      if (!controller.signal.aborted) setError(message(err));
    }).finally(() => { if (!controller.signal.aborted) setLoading(false); });
    return () => controller.abort();
  }, [refresh]);

  const { sites, devices, channels } = catalog;
  const filtered = useMemo(() => channels.filter(channel => (brand === 'all' || channel.brand === brand) && (!siteId || channel.site_id === siteId)), [channels, brand, siteId]);
  const pageSize = layout * layout;
  const pageCount = Math.max(1, Math.ceil(filtered.length / pageSize));
  const current = Math.min(page, pageCount - 1);
  const visible = useMemo(() => filtered.slice(current * pageSize, (current + 1) * pageSize), [filtered, current, pageSize]);
  const focus = channels.find(channel => channel.id === focusId);
  const openCamera = (id: string) => { setFocus(id); setView('live'); setDrawer(false); };
  const selectView = (next: View) => { setView(next); setDrawer(false); if (next === 'live') setFocus(null); };
  const resetWall = () => { setPage(0); setFocus(null); setView('live'); };
  const saved = () => { setModal(null); void refresh().catch(err => setError(message(err))); };
  const addDevice = () => setModal(sites.length ? { kind: 'device' } : { kind: 'site', needsSite: true });
  async function removeSite(id: string) {
    await api('/sites/' + encodeURIComponent(id), { method: 'DELETE' });
    if (siteId === id) setSite('');
    await refresh();
  }

  return <div className="workspace">
    <header className="topbar">
      <div className="topbar-title">
        <button className="drawer-toggle" aria-expanded={drawer} aria-controls="sidebar" onClick={() => setDrawer(!drawer)}>☰ <span>Menu</span></button>
        <span className="wordmark"><img src="/icon.svg" alt="" />Unified VMS</span>
      </div>
      {view === 'live' && <div className="toolbar" aria-label="Live wall controls">
        {!focus && <>
          <div className="segmented" aria-label="Grid layout">
            {([1, 2, 3] as const).map(size => <button key={size} aria-pressed={layout === size} onClick={() => {
              setPage(Math.floor(current * pageSize / (size * size)));
              setLayout(size);
            }}>{size}×{size}</button>)}
          </div>
          <div className="pagination" aria-label="Pages">
            <button aria-label="Previous page" title="Previous" disabled={current === 0} onClick={() => setPage(current - 1)}>‹</button>
            <span aria-live="polite">{current + 1} / {pageCount}</span>
            <button aria-label="Next page" title="Next" disabled={current + 1 >= pageCount} onClick={() => setPage(current + 1)}>›</button>
          </div>
        </>}
        <div className="segmented" aria-label="Video quality">
          <button aria-pressed={quality === 'sub'} onClick={() => setQuality('sub')}>Sub</button>
          <button aria-pressed={quality === 'main'} onClick={() => setQuality('main')}>Main</button>
        </div>
        <button onClick={() => setRetry(value => value + 1)}>Retry video</button>
      </div>}
      <div className="account"><ThemeButton theme={theme} toggle={toggleTheme} /><button onClick={signOut}>Sign out</button></div>
    </header>
    {drawer && <button className="drawer-backdrop" aria-label="Close menu" onClick={() => setDrawer(false)} />}
    <aside id="sidebar" className={drawer ? 'sidebar open' : 'sidebar'} onKeyDown={event => { if (event.key === 'Escape') setDrawer(false); }}>
      <div className="sidebar-label">Workspace</div>
      <nav aria-label="Workspace">
        {(Object.entries(views) as [View, string][]).filter(([value]) => value !== 'users' || canManageUsers)
          .map(([value, label]) => <button key={value} aria-current={view === value ? 'page' : undefined} onClick={() => selectView(value)}>{label}</button>)}
      </nav>
      <div className="sidebar-label">Camera sources</div>
      <label className="site-filter">Site<select aria-label="Filter by site" value={siteId} onChange={event => { setSite(event.target.value); resetWall(); }}>
        <option value="">All sites</option>{sites.map(site => <option key={site.id} value={site.id}>{site.name}</option>)}
      </select></label>
      <div className="pills" aria-label="Filter by brand">
        <button aria-pressed={brand === 'all'} onClick={() => { setBrand('all'); resetWall(); }}>All</button>
        {Object.entries(brands).map(([value, name]) => <button key={value} aria-pressed={brand === value} onClick={() => { setBrand(value as Brand); resetWall(); }}>{name}</button>)}
      </div>
      <div className="sources">
        {sites.filter(site => !siteId || site.id === siteId).map(site => {
          const sourceDevices = devices.filter(device => device.site_id === site.id && (brand === 'all' || device.brand === brand));
          return <details open key={site.id}><summary>{site.name}</summary>
            {sourceDevices.map(device => <div className="source-device" key={device.id}><span>{device.name}</span>
              {filtered.filter(channel => channel.device_id === device.id).map(channel => <button key={channel.id}
                aria-pressed={focusId === channel.id} onClick={() => openCamera(channel.id)}>{channel.name}</button>)}
            </div>)}
          </details>;
        })}
        {!sites.length && <p className="muted">No sites configured.</p>}
      </div>
      {canManageDevices && <button className="primary sidebar-add" onClick={() => { setDrawer(false); addDevice(); }}>+ Add device</button>}
    </aside>
    <main className="content">
      <div className="section-head view-heading">
        <div><p className="eyebrow">{view === 'live' ? 'Monitoring' : 'Workspace'}</p><h1>{view === 'live' && focus ? focus.name : views[view]}</h1></div>
        {view === 'live' && focus
          ? <button onClick={() => setFocus(null)}>← Back to wall</button>
          : <small className="muted">{view === 'live' && !loading ? `${filtered.length} channels · ` : ''}{user.display_name}</small>}
      </div>
      {error && <p className="error" role="alert">{error}</p>}
      {view === 'live' && (focus ? <div className="focus" key={focus.id}>
        <FocusVideo key={`${quality}:${retry}`} channel={focus} quality={quality} />
        <CameraTools channel={focus} quality={quality} />
      </div> : visible.length ? <Wall key={`${layout}:${current}:${quality}:${retry}:${brand}:${siteId}`}
        channels={visible} columns={layout} quality={quality} onFocus={openCamera} />
        : <div className="panel empty"><h2>{loading ? 'Loading cameras…' : 'No cameras match this view'}</h2>
          {!loading && <p className="muted">{canManageDevices ? 'Change the filters or add a device to start monitoring.' : 'Change the filters to find available cameras.'}</p>}</div>)}
      {view === 'alarms' && <AlarmsPanel />}
      {view === 'exports' && <ExportsPanel />}
      {view === 'manage' && <Management sites={sites} devices={devices} canManageDevices={canManageDevices}
        addSite={() => setModal({ kind: 'site' })} addDevice={addDevice}
        editSite={site => setModal({ kind: 'site', site })} editDevice={device => setModal({ kind: 'device', device })}
        onRemoveSite={removeSite}
        onRemove={async id => { await api('/devices/' + encodeURIComponent(id), { method: 'DELETE' }); await refresh(); }} />}
      {view === 'users' && canManageUsers && <Users actor={user} sites={sites} channels={channels} />}
    </main>
    {canManageDevices && modal?.kind === 'site' && <SiteForm site={modal.site} close={() => setModal(null)} saved={saved} needsSite={!!modal.needsSite} />}
    {canManageDevices && modal?.kind === 'device' && <DeviceForm device={modal.device} sites={sites} close={() => setModal(null)} saved={saved} />}
  </div>;
}

function readTheme(): Theme {
  try { return localStorage.getItem('uvms-theme') === 'light' ? 'light' : 'dark'; }
  catch { return 'dark'; }
}

function App() {
  const [theme, setTheme] = useState<Theme>(readTheme);
  const [health, setHealth] = useState<Health | null>(null);
  const [notice, setNotice] = useState('');
  useEffect(() => {
    document.documentElement.dataset.theme = theme;
    try { localStorage.setItem('uvms-theme', theme); } catch { /* Storage can be unavailable. */ }
  }, [theme]);
  useEffect(() => onSessionExpired(() => {
    setHealth({ authenticated: false, needs_bootstrap: false, user: null });
    setNotice('Your session expired. Please sign in again.');
  }), []);
  useEffect(() => {
    const controller = new AbortController();
    api<Health>('/health', { signal: controller.signal }).then(setHealth).catch(err => {
      if (!controller.signal.aborted) setNotice(message(err));
    });
    return () => controller.abort();
  }, []);
  const toggleTheme = () => setTheme(previous => previous === 'dark' ? 'light' : 'dark');
  async function signOut() {
    try { await api('/auth/logout', { method: 'POST' }); }
    catch (err) { setNotice(message(err)); return; }
    setHealth({ authenticated: false, needs_bootstrap: false, user: null });
    setNotice('');
  }
  if (health?.authenticated && health.user) return <>
    {notice && <p className="error banner" role="alert">{notice}</p>}
    <Workspace user={health.user} permissions={health.permissions} signOut={() => void signOut()} theme={theme} toggleTheme={toggleTheme} />
  </>;
  return <div className="auth-shell">
    <header className="topbar"><span className="wordmark"><img src="/icon.svg" alt="" />Unified VMS</span><ThemeButton theme={theme} toggle={toggleTheme} /></header>
    <Auth health={health} notice={notice} signedIn={result => { setHealth({ authenticated: true, needs_bootstrap: false, ...result }); setNotice(''); }} />
  </div>;
}

createRoot(document.getElementById('root')!).render(<App />);
