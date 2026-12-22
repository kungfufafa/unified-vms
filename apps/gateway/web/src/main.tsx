import { useEffect, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { api, ApiError, message, onSessionExpired, type Health } from './api';
import { Auth } from './Auth';
import { Workspace } from './Workspace';
import { initBrowserTelemetry, reportReactError, reportUncaughtReactError } from './telemetry';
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
    // Asked again until the gateway answers: a phone may open the app before its network is
    // up, and an installed app has no reload button.
    let stopped = false, timer = 0, attempt = new AbortController();
    const connect = () => {
      attempt = new AbortController();
      timer = window.setTimeout(() => attempt.abort(), 10_000);
      api<Health>('/health', { signal: attempt.signal }).then(found => {
        clearTimeout(timer);
        if (stopped) return;
        setHealth(found);
        setNotice('');
      }, err => {
        clearTimeout(timer);
        if (stopped) return;
        setNotice(`${err instanceof ApiError ? message(err) : 'The gateway doesn’t answer.'} Trying again…`);
        timer = window.setTimeout(connect, 3_000);
      });
    };
    connect();
    return () => { stopped = true; clearTimeout(timer); attempt.abort(); };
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
createRoot(document.getElementById('root')!, {
  onUncaughtError: reportUncaughtReactError,
  onCaughtError: reportReactError,
  onRecoverableError: reportReactError,
}).render(<App />);
void initBrowserTelemetry();
