import { useEffect, useRef, useState, type FormEvent, type ReactNode } from 'react';
import { api, brands, message, type Brand, type Device, type Site } from './api';
import { BrandCard, BrandMark, Icon, nativeBrands } from './Chrome';

export function Modal({ title, onClose, children }: { title: string; onClose: () => void; children: ReactNode }) {
  const ref = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const dialog = ref.current;
    dialog?.showModal();
    // React's autoFocus runs before showModal; opening the dialog otherwise focuses Close.
    dialog?.querySelector<HTMLElement>('[autofocus], input:not([type="hidden"]), select')?.focus();
  }, []);
  return <dialog ref={ref} aria-label={title} onCancel={onClose}>
    <header className="dialog-header"><h2>{title}</h2><button type="button" className="icon-button" aria-label={`Close ${title}`} onClick={onClose}><Icon name="x" /></button></header><div className="dialog-body">{children}</div>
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

export function DeviceForm({ sites, close, saved, initialBrand }: { sites: Site[]; close: () => void; saved: () => void; initialBrand?: Brand }) {
  const [brand, setBrand] = useState<Brand>(initialBrand ?? 'hikvision');
  const [mode, setMode] = useState(initialBrand === 'imou' ? 'serial' : 'local');
  const [step, setStep] = useState<'brand' | 'connect' | 'review'>(initialBrand ? 'connect' : 'brand');
  const [review, setReview] = useState<{ data: Record<string, unknown>; channels: { name?: string }[] } | null>(null);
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
    const fields = new FormData(event.currentTarget);
    const data: Record<string, unknown> = Object.fromEntries(fields);
    for (const port of ['http_port', 'rtsp_port']) data[port] = fields.get(port) ? Number(fields.get(port)) : undefined;
    data.https = web && https;
    setBusy(true);
    setFeedback({ error: false, text: 'Testing connection…' });
    try {
      const result = await api<{ channels: { name?: string }[]; rtsp?: string }>('/devices/test', { data });
      setReview({ data, channels: result.channels });
      setFeedback({ error: false, text: `Found ${result.channels.length} channel(s). Video: ${result.rtsp ?? 'not checked'}.` });
      setStep('review');
    } catch (err) { setFeedback({ error: true, text: message(err) }); }
    finally { setBusy(false); }
  }
  async function save() {
    if (!review || busy) return;
    setBusy(true); setFeedback({ error: false, text: 'Checking and saving…' });
    try { await api('/devices', { data: review.data }); saved(); }
    catch (err) { setFeedback({ error: true, text: message(err) }); }
    finally { setBusy(false); }
  }
  return <Modal title="Add device" onClose={close}>
    <div className="wizard-steps">{(['brand', 'connect', 'review'] as const).map((value, index) => <span key={value} className={step === value ? 'active' : ''}><span className="step-number">{index + 1}</span>{value[0].toUpperCase() + value.slice(1)}</span>)}</div>
    {step === 'brand' && <><p className="muted">Choose the brand of your recorder or camera.</p><div className="brand-grid">{nativeBrands.map(value => <BrandCard key={value} brand={value} onClick={() => { changeBrand(value); setStep('connect'); }} />)}</div><div className="actions"><button onClick={() => { changeBrand('generic_rtsp'); setStep('connect'); }}>Generic RTSP</button><button onClick={close}>Cancel</button></div></>}
    <form onSubmit={submit} hidden={step !== 'connect'}>
      <fieldset disabled={busy}>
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
      </fieldset>
      <p className="muted">{cloud ? 'Use a vendor-issued access token.' : brand === 'imou' ? 'For compatible Imou LAN streams, choose RTSP.' : generic ? 'Use a path starting with /, without a hostname or credentials.' : serial ? 'The device must be online with P2P enabled.' : 'The gateway must be able to reach the device on your network.'}</p>
      {feedback.text && <p className={feedback.error ? 'error' : 'muted'} role={feedback.error ? 'alert' : 'status'}>{feedback.text}</p>}
      <div className="actions">
        <button type="button" disabled={busy} onClick={() => setStep('brand')}>Back</button>
        <button type="submit" className="primary" disabled={busy}>{busy ? 'Testing connection…' : 'Test connection & review'}</button>
        <button type="button" onClick={close}>Cancel</button>
      </div>
    </form>
    {step === 'review' && review && <section className="review"><BrandMark brand={brand} /><h2>Review device</h2><dl><dt>Name</dt><dd>{String(review.data.name)}</dd><dt>Address</dt><dd>{String(review.data.host)}</dd><dt>Channels</dt><dd>{review.channels.length}</dd></dl><p className={feedback.error ? 'error' : 'muted'} role={feedback.error ? 'alert' : 'status'}>{feedback.text}</p><div className="actions"><button disabled={busy} onClick={() => setStep('connect')}>Back</button><button className="primary" disabled={busy} onClick={() => void save()}>{busy ? 'Saving device…' : 'Add device'}</button><button onClick={close}>Cancel</button></div></section>}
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
