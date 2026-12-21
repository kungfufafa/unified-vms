import { useEffect, useState, type FormEvent } from 'react';
import { api, message } from './api';
import { Icon } from './Chrome';

type Settings = {
  enabled: boolean;
  offline_after_seconds: number;
  check_interval_seconds: number;
  cooldown_seconds: number;
};

const path = '/alarms/device-health';
const fields = [
  ['offline_after_seconds', 'Offline threshold (seconds)', 1, 86400],
  ['check_interval_seconds', 'Check interval (seconds)', 1, 3600],
  ['cooldown_seconds', 'Alert cooldown (seconds)', 0, 86400],
] as const;

export function DeviceHealthSettings() {
  const [settings, setSettings] = useState<Settings>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [saved, setSaved] = useState(false);
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    const controller = new AbortController();
    void api<Settings>(path, { signal: controller.signal })
      .then(result => { if (!controller.signal.aborted) setSettings(result); })
      .catch(error => { if (!controller.signal.aborted) setError(message(error)); });
    return () => controller.abort();
  }, [attempt]);

  async function save(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!settings || busy) return;
    const data = new FormData(event.currentTarget);
    const enabled = data.has('enabled');
    const values = Object.fromEntries(fields.map(([name]) => [name, Number(data.get(name))]));
    setBusy(true); setError(''); setSaved(false);
    try {
      setSettings(await api<Settings>(path, { method: 'PUT', data: { enabled, ...values } }));
      setSaved(true);
    } catch (error) { setError(message(error)); }
    finally { setBusy(false); }
  }

  return <section className="panel" aria-labelledby="device-health-title">
    <header className="section-head"><div><h2 id="device-health-title"><Icon name="bell" /> Device health alerts</h2>
      <p className="muted">Automatically alert when a local camera or recorder goes offline or recovers.</p></div></header>
    {settings ? <form className="device-health-fields" onSubmit={save} onChange={() => setSaved(false)}>
      <label className="device-health-toggle"><input type="checkbox" name="enabled" defaultChecked={settings.enabled} disabled={busy} /> Enable device health alerts</label>
      {fields.map(([name, label, min, max]) => <label key={name}>{label}
        <input type="number" name={name} required min={min} max={max} step="1" defaultValue={settings[name]} disabled={busy} />
      </label>)}
      <div className="actions"><button type="submit" disabled={busy}>Save settings</button></div>
    </form> : error ? <button onClick={() => { setError(''); setAttempt(value => value + 1); }}>Retry</button> : <p role="status" className="muted">Loading settings…</p>}
    {error && <p role="alert" className="error">{error}</p>}
    {saved && <p role="status" className="muted">Device health settings saved.</p>}
  </section>;
}
