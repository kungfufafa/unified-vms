import { useEffect, useRef, useState, type FormEvent, type ReactNode } from 'react';
import { api, brands, message, type Brand, type Device, type Site } from './api';

export function Modal({ title, onClose, children }: { title: string; onClose: () => void; children: ReactNode }) {
  const ref = useRef<HTMLDialogElement>(null);
  useEffect(() => { ref.current?.showModal(); }, []);
  return <dialog ref={ref} aria-label={title} onCancel={onClose}>
    <h2>{title}</h2>{children}
  </dialog>;
}

export function SiteForm({ close, saved, needsSite }: { close: () => void; saved: () => void; needsSite: boolean }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const data = Object.fromEntries(new FormData(event.currentTarget));
    setBusy(true);
    setError('');
    try { await api('/sites', { data }); saved(); }
    catch (err) { setError(message(err)); }
    finally { setBusy(false); }
  }
  return <Modal title="Add site" onClose={close}>
    {needsSite && <p className="muted">Create a site before adding a device.</p>}
    <form onSubmit={submit}>
      <label>Name<input name="name" required maxLength={120} /></label>
      <label>Time zone<input name="timezone" defaultValue="Asia/Jakarta" required /></label>
      {error && <p className="error" role="alert">{error}</p>}
      <div className="actions"><button className="primary" disabled={busy}>Save site</button><button type="button" onClick={close}>Cancel</button></div>
    </form>
  </Modal>;
}

export function DeviceForm({ sites, close, saved }: { sites: Site[]; close: () => void; saved: () => void }) {
  const [brand, setBrand] = useState<Brand>('dahua');
  const [mode, setMode] = useState('local');
  const [https, setHttps] = useState(false);
  const [busy, setBusy] = useState(false);
  const [feedback, setFeedback] = useState({ error: false, text: '' });
  const serial = mode === 'serial';
  const generic = brand === 'generic_rtsp';
  const web = !serial && (brand === 'hikvision' || brand === 'dahua');
  const cloud = serial && (brand === 'hikvision' || brand === 'ezviz');
  function changeBrand(next: Brand) {
    setBrand(next);
    if (next === 'imou') setMode('serial');
    if (next === 'generic_rtsp') setMode('local');
  }
  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const test = (event.nativeEvent as SubmitEvent).submitter?.getAttribute('value') === 'test';
    const fields = new FormData(event.currentTarget);
    const data: Record<string, unknown> = Object.fromEntries(fields);
    for (const port of ['http_port', 'rtsp_port']) data[port] = fields.get(port) ? Number(fields.get(port)) : undefined;
    data.https = web && https;
    setBusy(true);
    setFeedback({ error: false, text: test ? 'Testing connection…' : 'Checking and saving…' });
    try {
      const result = await api<{ channels: unknown[]; rtsp?: string }>(test ? '/devices/test' : '/devices', { data });
      if (test) setFeedback({ error: false, text: `Found ${result.channels.length} channel(s). Video: ${result.rtsp ?? 'not checked'}.` });
      else saved();
    } catch (err) { setFeedback({ error: true, text: message(err) }); }
    finally { setBusy(false); }
  }
  return <Modal title="Add device" onClose={close}>
    <form onSubmit={submit}>
      <label>Name<input name="name" required maxLength={120} /></label>
      <div className="form-row">
        <label>Site<select name="site_id" required>{sites.map(site => <option key={site.id} value={site.id}>{site.name}</option>)}</select></label>
        <label>Brand<select name="brand" value={brand} onChange={event => changeBrand(event.target.value as Brand)}>
          {Object.entries(brands).map(([value, name]) => <option key={value} value={value}>{name}</option>)}
        </select></label>
      </div>
      <label>Connection<select name="mode" value={mode} onChange={event => setMode(event.target.value)}>
        {brand !== 'imou' && <option value="local">Local IP</option>}
        {!generic && <option value="serial">Serial number / P2P</option>}
      </select></label>
      <label>{serial ? 'Serial number' : 'Hostname or IP'}<input name="host" required /></label>
      {!serial && <div className="form-row">
        {web && <label>Web port<input name="http_port" type="number" min="1" max="65535" placeholder={https ? '443' : '80'} /></label>}
        <label>RTSP port<input name="rtsp_port" type="number" min="1" max="65535" placeholder="554" /></label>
      </div>}
      {web && <label className="check"><input type="checkbox" checked={https} onChange={event => setHttps(event.target.checked)} /> Use HTTPS for the device web API</label>}
      <label>{cloud ? 'Regional API domain' : 'Device username'}<input name="username" autoComplete="off"
        placeholder={cloud ? (brand === 'hikvision' ? 'isgp-team.hikcentralconnect.com' : 'isgpopen.ezvizlife.com') : generic ? '' : 'admin'} /></label>
      <label>{cloud ? 'Cloud access token' : brand === 'imou' ? 'Safety code or device password' : brand === 'ezviz' ? 'Verification code' : generic ? 'Device password (optional)' : 'Device password'}
        <input name="password" type="password" autoComplete="new-password" required={!generic} /></label>
      {generic && <div className="form-row"><label>Main RTSP path<input name="live_path" placeholder="/live/main" required /></label>
        <label>Sub RTSP path (optional)<input name="sub_path" placeholder="/live/sub" /></label></div>}
      <p className="muted">{cloud ? 'Use a vendor-issued access token.' : brand === 'imou' ? 'For compatible Imou LAN streams, choose RTSP.' : generic ? 'Use a path starting with /, without a hostname or credentials.' : serial ? 'The device must be online with P2P enabled.' : 'The gateway must be able to reach the device on your network.'}</p>
      {feedback.text && <p className={feedback.error ? 'error' : 'muted'} role={feedback.error ? 'alert' : 'status'}>{feedback.text}</p>}
      <div className="actions">
        <button type="submit" value="test" disabled={busy}>Test connection</button>
        <button type="submit" value="save" className="primary" disabled={busy}>Save device</button>
        <button type="button" onClick={close}>Cancel</button>
      </div>
    </form>
  </Modal>;
}

export function Management({ sites, devices, addSite, addDevice, onRemove }: {
  sites: Site[]; devices: Device[]; addSite: () => void; addDevice: () => void; onRemove: (id: string) => Promise<void>;
}) {
  const [removing, setRemoving] = useState<string | null>(null);
  const [error, setError] = useState('');
  async function remove(device: Device) {
    if (!window.confirm(`Remove ${device.name} and its channels?`)) return;
    setRemoving(device.id);
    setError('');
    try { await onRemove(device.id); }
    catch (err) { setError(message(err)); }
    finally { setRemoving(null); }
  }
  return <div className="management">
    <section className="panel">
      <header className="section-head"><h2>Sites</h2><button onClick={addSite}>Add site</button></header>
      {!sites.length && <p className="muted">No sites yet.</p>}
      <ul className="items">{sites.map(site => <li key={site.id}><strong>{site.name}</strong><span>{site.timezone}</span></li>)}</ul>
    </section>
    <section className="panel">
      <header className="section-head"><h2>Devices</h2><button className="primary" onClick={addDevice}>Add device</button></header>
      {error && <p className="error" role="alert">{error}</p>}
      {!devices.length && <p className="muted">No devices yet.</p>}
      <ul className="items">{devices.map(device => <li key={device.id}><div><strong>{device.name}</strong>
        <small>{[brands[device.brand], device.host, sites.find(site => site.id === device.site_id)?.name].filter(Boolean).join(' · ')}</small></div>
        <button className="danger" disabled={removing !== null} onClick={() => void remove(device)}>Remove</button></li>)}</ul>
    </section>
  </div>;
}
