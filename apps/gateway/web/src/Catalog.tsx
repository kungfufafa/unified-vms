import { useEffect, useRef, useState, type FormEvent, type ReactNode } from 'react';
import { api, brands, message, type Brand, type Device, type Site } from './api';

export function Modal({ title, onClose, children }: { title: string; onClose: () => void; children: ReactNode }) {
  const ref = useRef<HTMLDialogElement>(null);
  useEffect(() => { ref.current?.showModal(); }, []);
  return <dialog ref={ref} aria-label={title} onCancel={onClose}>
    <h2>{title}</h2>{children}
  </dialog>;
}

export function SiteForm({ site, close, saved, needsSite }: { site?: Site; close: () => void; saved: () => void; needsSite: boolean }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const data = Object.fromEntries(new FormData(event.currentTarget));
    setBusy(true);
    setError('');
    try {
      await api(site ? '/sites/' + encodeURIComponent(site.id) : '/sites', { method: site ? 'PUT' : 'POST', data });
      saved();
    }
    catch (err) { setError(message(err)); }
    finally { setBusy(false); }
  }
  return <Modal title={site ? 'Edit site' : 'Add site'} onClose={close}>
    {needsSite && <p className="muted">Create a site before adding a device.</p>}
    <form onSubmit={submit}>
      <label>Name<input name="name" defaultValue={site?.name} required maxLength={120} /></label>
      <label>Time zone<input name="timezone" defaultValue={site?.timezone ?? 'Asia/Jakarta'} required /></label>
      {error && <p className="error" role="alert">{error}</p>}
      <div className="actions"><button className="primary" disabled={busy}>Save site</button><button type="button" onClick={close}>Cancel</button></div>
    </form>
  </Modal>;
}

export function DeviceForm({ device, sites, close, saved }: { device?: Device; sites: Site[]; close: () => void; saved: () => void }) {
  const [brand, setBrand] = useState<Brand>(device?.brand ?? 'dahua');
  const [mode, setMode] = useState(device?.mode ?? 'local');
  const [https, setHttps] = useState(device?.https ?? false);
  const [clearCredential, setClearCredential] = useState(false);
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
    if (device && generic && data.rtsp_port !== device.rtsp_port) data.http_port = data.rtsp_port;
    data.https = device ? https : web && https;
    if (device) data.clear_credential = clearCredential;
    setBusy(true);
    setFeedback({ error: false, text: test ? 'Testing connection…' : device ? 'Saving…' : 'Checking and saving…' });
    try {
      const target = device ? '/devices/' + encodeURIComponent(device.id) : test ? '/devices/test' : '/devices';
      const result = await api<{ channels: unknown[]; rtsp?: string }>(target, { method: device ? 'PUT' : 'POST', data });
      if (test) setFeedback({ error: false, text: `Found ${result.channels.length} channel(s). Video: ${result.rtsp ?? 'not checked'}.` });
      else saved();
    } catch (err) { setFeedback({ error: true, text: message(err) }); }
    finally { setBusy(false); }
  }
  return <Modal title={device ? 'Edit device' : 'Add device'} onClose={close}>
    <form onSubmit={submit}>
      <label>Name<input name="name" defaultValue={device?.name} required maxLength={120} /></label>
      <div className="form-row">
        <label>Site<select name="site_id" defaultValue={device?.site_id} required>{sites.map(site => <option key={site.id} value={site.id}>{site.name}</option>)}</select></label>
        <label>Brand<select name="brand" value={brand} disabled={!!device} onChange={event => changeBrand(event.target.value as Brand)}>
          {Object.entries(brands).map(([value, name]) => <option key={value} value={value}>{name}</option>)}
        </select></label>
      </div>
      <label>Connection<select name="mode" value={mode} disabled={!!device} onChange={event => setMode(event.target.value as Device['mode'])}>
        {brand !== 'imou' && <option value="local">Local IP</option>}
        {!generic && <option value="serial">Serial number / P2P</option>}
      </select></label>
      <label>{serial ? 'Serial number' : 'Hostname or IP'}<input name="host" defaultValue={device?.host} required /></label>
      {!serial && <div className="form-row">
        {web && <label>Web port<input name="http_port" type="number" min="1" max="65535" defaultValue={device?.http_port} placeholder={https ? '443' : '80'} /></label>}
        <label>RTSP port<input name="rtsp_port" type="number" min="1" max="65535" defaultValue={device?.rtsp_port} placeholder="554" /></label>
      </div>}
      {web && <label className="check"><input type="checkbox" checked={https} onChange={event => setHttps(event.target.checked)} /> Use HTTPS for the device web API</label>}
      <label>{cloud ? 'Regional API domain' : 'Device username'}<input name="username" autoComplete="off" disabled={clearCredential}
        placeholder={cloud ? (brand === 'hikvision' ? 'isgp-team.hikcentralconnect.com' : 'isgpopen.ezvizlife.com') : generic ? '' : 'admin'} /></label>
      <label>{cloud ? 'Cloud access token' : brand === 'imou' ? 'Safety code or device password' : brand === 'ezviz' ? 'Verification code' : generic ? 'Device password (optional)' : 'Device password'}
        <input name="password" type="password" autoComplete="new-password" disabled={clearCredential}
          required={!device && !generic} placeholder={device ? 'Leave blank to keep current password' : undefined} /></label>
      {device && <label className="check"><input type="checkbox" checked={clearCredential}
        onChange={event => setClearCredential(event.target.checked)} /> Clear saved credentials</label>}
      {generic && !device && <div className="form-row"><label>Main RTSP path<input name="live_path" placeholder="/live/main" required /></label>
        <label>Sub RTSP path (optional)<input name="sub_path" placeholder="/live/sub" /></label></div>}
      {!device && <p className="muted">{cloud ? 'Use a vendor-issued access token.' : brand === 'imou' ? 'For compatible Imou LAN streams, choose RTSP.' : generic ? 'Use a path starting with /, without a hostname or credentials.' : serial ? 'The device must be online with P2P enabled.' : 'The gateway must be able to reach the device on your network.'}</p>}
      {feedback.text && <p className={feedback.error ? 'error' : 'muted'} role={feedback.error ? 'alert' : 'status'}>{feedback.text}</p>}
      <div className="actions">
        {!device && <button type="submit" value="test" disabled={busy}>Test connection</button>}
        <button type="submit" value="save" className="primary" disabled={busy}>Save device</button>
        <button type="button" onClick={close}>Cancel</button>
      </div>
    </form>
  </Modal>;
}

export function Management({ sites, devices, canManageDevices, addSite, addDevice, editSite, editDevice, onRemoveSite, onRemove }: {
  sites: Site[]; devices: Device[]; canManageDevices: boolean; addSite: () => void; addDevice: () => void;
  editSite: (site: Site) => void; editDevice: (device: Device) => void;
  onRemoveSite: (id: string) => Promise<void>; onRemove: (id: string) => Promise<void>;
}) {
  const [target, setTarget] = useState<{ kind: 'site' | 'device'; id: string; name: string } | null>(null);
  const [removing, setRemoving] = useState(false);
  const [error, setError] = useState('');
  function confirm(kind: 'site' | 'device', { id, name }: Site | Device) {
    setError('');
    setTarget({ kind, id, name });
  }
  async function remove() {
    if (!target) return;
    setRemoving(true);
    setError('');
    try {
      await (target.kind === 'site' ? onRemoveSite(target.id) : onRemove(target.id));
      setTarget(null);
    }
    catch (err) { setError(message(err)); }
    finally { setRemoving(false); }
  }
  return <div className="management">
    <section className="panel">
      <header className="section-head"><h2>Sites</h2>{canManageDevices && <button onClick={addSite}>Add site</button>}</header>
      {!sites.length && <p className="muted">No sites yet.</p>}
      <ul className="items">{sites.map(site => <li key={site.id}><div><strong>{site.name}</strong><small>{site.timezone}</small></div>
        {canManageDevices && <div className="actions"><button onClick={() => editSite(site)}>Edit</button>
          <button className="danger" onClick={() => confirm('site', site)}>Remove</button></div>}</li>)}</ul>
    </section>
    <section className="panel">
      <header className="section-head"><h2>Devices</h2>{canManageDevices && <button className="primary" onClick={addDevice}>Add device</button>}</header>
      {!devices.length && <p className="muted">No devices yet.</p>}
      <ul className="items">{devices.map(device => <li key={device.id}><div><strong>{device.name}</strong>
        <small>{[brands[device.brand], device.host, sites.find(site => site.id === device.site_id)?.name].filter(Boolean).join(' · ')}</small></div>
        {canManageDevices && <div className="actions"><button onClick={() => editDevice(device)}>Edit</button>
          <button className="danger" onClick={() => confirm('device', device)}>Remove</button></div>}</li>)}</ul>
    </section>
    {canManageDevices && target && <Modal title={`Remove ${target.kind}`} onClose={() => setTarget(null)}>
      <p>Remove <strong>{target.name}</strong>{target.kind === 'device' ? ' and its channels' : ''}?</p>
      {target.kind === 'site' && <p className="muted">Remove or move its devices before removing the site.</p>}
      {error && <p className="error" role="alert">{error}</p>}
      <div className="actions"><button disabled={removing} onClick={() => setTarget(null)}>Cancel</button>
        <button className="danger" disabled={removing} onClick={() => void remove()}>Remove {target.kind}</button></div>
    </Modal>}
  </div>;
}
