import { useEffect, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { api, message, onSessionExpired, type Health } from './api';
import { Auth } from './Auth';
import { Workspace } from './Workspace';
import { initBrowserTelemetry, reportReactError } from './telemetry';
import './style.css';

type Theme = 'dark' | 'light';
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
    setHealth(previous => ({ ...previous, authenticated: false, needs_bootstrap: false, user: null }));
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
    setHealth(previous => ({ ...previous, authenticated: false, needs_bootstrap: false, user: null }));
    setNotice('');
  }
  if (health?.authenticated && health.user) return <>
    {notice && <p className="error banner" role="alert">{notice}</p>}
    <Workspace key={health.user.id} user={health.user} permissions={health.permissions} signOut={() => void signOut()} theme={theme} toggleTheme={toggleTheme} version={health.version} />
  </>;
  return <Auth health={health} notice={notice} signedIn={result => { setHealth(previous => ({ version: previous?.version, authenticated: true, needs_bootstrap: false, ...result })); setNotice(''); }} theme={theme} toggleTheme={toggleTheme} />;
}
void initBrowserTelemetry().then(enabled => {
  createRoot(document.getElementById('root')!, enabled ? {
    onUncaughtError: reportReactError,
    onCaughtError: reportReactError,
    onRecoverableError: reportReactError,
  } : undefined).render(<App />);
});
