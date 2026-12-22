import { useCallback, useEffect, useMemo, useRef, useState, type FormEvent, type ReactNode } from 'react';
import { api, ApiError, brands, message, type Brand, type Certificate, type CertificatePin, type Device, type Site } from './api';
import { BrandCard, BrandMark, Icon, nativeBrands } from './Chrome';
import { SitePicker } from './SiteMap';

export function Modal({ title, onClose, children, className }: { title: string; onClose: () => void; children: ReactNode; className?: string }) {
  const ref = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const dialog = ref.current;
    dialog?.showModal();
    // React's autoFocus runs before showModal; opening the dialog otherwise focuses Close.
    dialog?.querySelector<HTMLElement>('[autofocus], input:not([type="hidden"]), select')?.focus();
  }, []);
  return <dialog ref={ref} className={className} aria-label={title} onCancel={event => { event.preventDefault(); onClose(); }}>
    <header className="dialog-header"><h2>{title}</h2><button type="button" className="icon-button" aria-label={`Close ${title}`} onClick={onClose}><Icon name="x" /></button></header><div className="dialog-body">{children}</div>
  </dialog>;
}

export function SiteForm({ site, close, saved, needsSite }: { site?: Site; close: () => void; saved: () => void; needsSite: boolean }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [latitude, setLatitude] = useState(site?.latitude?.toString() ?? '');
  const [longitude, setLongitude] = useState(site?.longitude?.toString() ?? '');
  const [showPicker, setShowPicker] = useState(false);
  const point = useMemo((): [number, number] | null => {
    const lat = Number(latitude), lng = Number(longitude);
    return latitude !== '' && longitude !== '' && lat >= -90 && lat <= 90 && lng >= -180 && lng <= 180 ? [lat, lng] : null;
  }, [latitude, longitude]);
  const pick = useCallback(([lat, lng]: [number, number]) => {
    setLatitude(String(lat)); setLongitude(String(lng));
  }, []);
  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if ((latitude || longitude) && !point) {
      setError('Enter both latitude and longitude, or leave both blank.');
      return;
    }
    const data = { ...Object.fromEntries(new FormData(event.currentTarget)), latitude: point?.[0] ?? null, longitude: point?.[1] ?? null };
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
      <div className="form-row">
        <label>Latitude (optional)<input type="number" min="-90" max="90" step="any" value={latitude} onChange={event => setLatitude(event.target.value)} /></label>
        <label>Longitude (optional)<input type="number" min="-180" max="180" step="any" value={longitude} onChange={event => setLongitude(event.target.value)} /></label>
      </div>
      <div className="actions">
        <button type="button" aria-expanded={showPicker} onClick={() => setShowPicker(!showPicker)}><Icon name="map-pin" />{showPicker ? 'Hide map' : 'Pick on map'}</button>
        {(latitude || longitude) && <button type="button" onClick={() => { setLatitude(''); setLongitude(''); }}>Clear coordinates</button>}
      </div>
      {showPicker && <div className="site-picker"><p className="muted">Click or tap the map to set the site’s coordinates.</p><SitePicker point={point} pick={pick} /></div>}
      {error && <p className="error" role="alert">{error}</p>}
      <div className="actions"><button className="primary" disabled={busy}>Save site</button><button type="button" onClick={close}>Cancel</button></div>
    </form>
  </Modal>;
}

export function DeviceForm({ device, sites, close, saved, initialBrand, initialAddress }: { device?: Device; sites: Site[]; close: () => void; saved: () => void; initialBrand?: Brand; initialAddress?: string }) {
  const [brand, setBrand] = useState<Brand>(device?.brand ?? initialBrand ?? 'hikvision');
  const [mode, setMode] = useState<Device['mode']>(device?.mode ?? (initialBrand === 'imou' ? 'serial' : 'local'));
  const [step, setStep] = useState<'brand' | 'connect' | 'review'>(device || initialBrand ? 'connect' : 'brand');
  const [review, setReview] = useState<{ data: Record<string, unknown>; channels: { name?: string }[] } | null>(null);
  const [https, setHttps] = useState(device?.https ?? false);
  const [clearCredential, setClearCredential] = useState(false);
  const [busy, setBusy] = useState(false);
  const [feedback, setFeedback] = useState({ error: false, text: '' });
  const [certificate, setCertificate] = useState<(Certificate & { expected?: string }) | null>(null);
  const password = useRef<HTMLInputElement>(null);
  const serial = mode === 'serial', account = mode === 'account';
  const generic = brand === 'generic_rtsp';
  const web = mode === 'local' && (brand === 'hikvision' || brand === 'dahua' || brand === 'onvif');
  const cloud = serial && (brand === 'hikvision' || brand === 'ezviz');
  function changeBrand(next: Brand) {
    setBrand(next);
    if (next === 'imou') setMode('serial');
    if (next === 'generic_rtsp' || next === 'onvif') setMode('local');
  }
  async function certificateOperation(operation: 'inspect' | 'trust' | 'reset', form: HTMLFormElement) {
    const fields = new FormData(form);
    const host = String(fields.get('host') ?? '').trim();
    if (!host) { setFeedback({ error: true, text: 'Enter the device hostname or IP.' }); return; }
    if (operation === 'reset' && !window.confirm('Reset the pin for every device using this HTTPS address and port?')) return;
    const fingerprint = operation === 'trust' ? certificate?.fingerprint : undefined;
    setBusy(true);
    setFeedback({ error: false, text: '' });
    try {
      const data = {
        operation, fingerprint, existing: device?.id,
        device: {
          id: device?.id ?? fields.get('site_id'), site_id: fields.get('site_id'),
          name: String(fields.get('name') || 'Device'), vendor: brand, kind: 'unknown', host,
          https: true, http_port: Number(fields.get('http_port') || 443), rtsp_port: Number(fields.get('rtsp_port') || 554),
        },
      };
      const result = await api<Certificate>('/devices/certificate', { data });
      if (operation === 'inspect') setCertificate(result);
      if (operation === 'trust') setCertificate({ trusted: true, fingerprint });
      if (operation === 'reset') {
        setCertificate(null);
        setFeedback({ error: false, text: 'Certificate pin reset. Inspect the new certificate before trusting it.' });
      }
    } catch (err) {
      const pin = err instanceof ApiError ? err.certificate : undefined;
      setCertificate(pin?.expected ? { fingerprint: pin.presented, expected: pin.expected, trusted: false } : null);
      setFeedback({ error: true, text: message(err) });
    } finally { setBusy(false); }
  }
  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const fields = new FormData(event.currentTarget);
    const data: Record<string, unknown> = Object.fromEntries(fields);
    for (const port of ['http_port', 'rtsp_port']) data[port] = fields.get(port) ? Number(fields.get(port)) : undefined;
    if (device && generic && data.rtsp_port !== device.rtsp_port) data.http_port = data.rtsp_port;
    data.https = web && https;
    if (device) data.clear_credential = clearCredential;
    setBusy(true);
    setFeedback({ error: false, text: device ? 'Saving…' : 'Testing connection…' });
    try {
      if (device) {
        await api('/devices/' + encodeURIComponent(device.id), { method: 'PUT', data });
        saved();
      } else {
        const result = await api<{ channels: { name?: string }[]; rtsp?: string }>('/devices/test', { data });
        setReview({ data, channels: result.channels });
        setFeedback({ error: false, text: `Found ${result.channels.length} channel(s). Video: ${result.rtsp ?? 'not checked'}.` });
        setStep('review');
      }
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
  return <Modal title={device ? 'Edit device' : 'Add device'} onClose={close}>
    {!device && <div className="wizard-steps">{(['brand', 'connect', 'review'] as const).map((value, index) => <span key={value} className={step === value ? 'active' : ''}><span className="step-number">{index + 1}</span>{value[0].toUpperCase() + value.slice(1)}</span>)}</div>}
    {step === 'brand' && <><p className="muted">Choose the brand of your recorder or camera.</p><div className="brand-grid">{nativeBrands.map(value => <BrandCard key={value} brand={value} onClick={() => { changeBrand(value); setStep('connect'); }} />)}</div><div className="actions"><button onClick={() => { changeBrand('onvif'); setStep('connect'); }}>ONVIF</button><button onClick={() => { changeBrand('generic_rtsp'); setStep('connect'); }}>Generic RTSP</button><button onClick={close}>Cancel</button></div></>}
    <form onSubmit={submit} hidden={step !== 'connect'} onChange={event => {
      setCertificate(null);
      setReview(null);
      const field = event.target.getAttribute('name') ?? '';
      if (password.current && (['brand', 'mode', 'host', 'http_port', 'rtsp_port', 'https'].includes(field) || (cloud && field === 'username'))) {
        password.current.value = '';
      }
    }}>
      <fieldset disabled={busy}>
      <label>Name<input name="name" defaultValue={device?.name} required maxLength={120} /></label>
      <div className="form-row">
        <label>Site<select name="site_id" defaultValue={device?.site_id} required>{sites.map(site => <option key={site.id} value={site.id}>{site.name}</option>)}</select></label>
        <label>Brand<select name="brand" value={brand} disabled={!!device} onChange={event => changeBrand(event.target.value as Brand)}>
          {Object.entries(brands).map(([value, name]) => <option key={value} value={value}>{name}</option>)}
        </select></label>
      </div>
      <label>Connection<select name="mode" value={mode} disabled={!!device} onChange={event => setMode(event.target.value as Device['mode'])}>
        {brand !== 'imou' && <option value="local">Local IP</option>}
        {!generic && brand !== 'onvif' && <option value="serial">Serial number / P2P</option>}
        {account && <option value="account">Through the linked account</option>}
      </select></label>
      <label>{serial || account ? 'Serial number' : 'Hostname or IP'}<input name="host" defaultValue={device?.host ?? initialAddress} readOnly={account} required /></label>
      {mode === 'local' && <div className="form-row">
        {web && <label>Web port<input name="http_port" type="number" min="1" max="65535" defaultValue={device?.http_port} placeholder={https ? '443' : '80'} /></label>}
        <label>RTSP port<input name="rtsp_port" type="number" min="1" max="65535" defaultValue={device?.rtsp_port} placeholder="554" /></label>
      </div>}
      {web && <label className="check"><input type="checkbox" name="https" checked={https} onChange={event => setHttps(event.target.checked)} /> Use HTTPS for the device web API</label>}
      {web && https && <section aria-label="HTTPS certificate">
        <div className="actions">
          <button type="button" onClick={event => { if (event.currentTarget.form) void certificateOperation('inspect', event.currentTarget.form); }}>Inspect HTTPS certificate</button>
          {certificate?.fingerprint && !certificate.trusted && !certificate.expected && <button type="button" onClick={event => { if (event.currentTarget.form) void certificateOperation('trust', event.currentTarget.form); }}>Trust fingerprint</button>}
          {(certificate?.expected || (certificate?.trusted && certificate.fingerprint)) && <button type="button" onClick={event => { if (event.currentTarget.form) void certificateOperation('reset', event.currentTarget.form); }}>Reset certificate pin</button>}
        </div>
        {certificate && <p className="muted" style={{ overflowWrap: 'anywhere' }} role="status">
          {certificate.expected ? `Certificate changed. Pinned SHA-256: ${certificate.expected}. Presented SHA-256: ${certificate.fingerprint}.`
            : certificate.fingerprint ? `${certificate.trusted ? 'Pinned' : 'Verify this fingerprint with the device before trusting it.'} SHA-256: ${certificate.fingerprint}`
              : 'Certificate trusted by the system.'}
          {certificate.reason && ` System verification: ${certificate.reason}`}
        </p>}
      </section>}
      {!account && <label>{cloud ? 'Regional API domain' : 'Device username'}<input name="username" autoComplete="off" disabled={clearCredential}
        placeholder={cloud ? (brand === 'hikvision' ? 'isgp-team.hikcentralconnect.com' : 'isgpopen.ezvizlife.com') : generic ? '' : 'admin'} /></label>}
      <label>{account ? 'Verification code (only for encrypted video)' : cloud ? 'Cloud access token' : brand === 'imou' ? 'Safety code or device password' : brand === 'ezviz' ? 'Verification code' : generic ? 'Device password (optional)' : 'Device password'}
        <input ref={password} name="password" type="password" autoComplete="new-password" disabled={clearCredential}
          required={!device && !generic} placeholder={account ? 'Leave blank to keep it as it is' : device ? 'Leave blank to keep current password' : undefined} /></label>
      {account && <p className="muted">Use the 6 capital letters on the camera’s label, or the video encryption password if you changed it in the vendor’s app. It is never the account’s password.</p>}
      {device && <label className="check"><input type="checkbox" checked={clearCredential}
        onChange={event => setClearCredential(event.target.checked)} /> Clear saved credentials</label>}
      {generic && <div className="form-row"><label>Main RTSP path<input name="live_path" defaultValue={device?.live_path ?? ''} placeholder="/live/main" required /></label>
        <label>Sub RTSP path (optional)<input name="sub_path" defaultValue={device?.sub_path ?? ''} placeholder="/live/sub" /></label></div>}
      </fieldset>
      {!device && <p className="muted">{cloud ? 'Use a vendor-issued access token.' : brand === 'imou' ? 'For compatible Imou LAN streams, choose RTSP.' : generic ? 'Use a path starting with /, without a hostname or credentials.' : serial ? 'The device must be online with P2P enabled.' : 'The gateway must be able to reach the device on your network.'}</p>}
      {feedback.text && <p className={feedback.error ? 'error' : 'muted'} role={feedback.error ? 'alert' : 'status'}>{feedback.text}</p>}
      <div className="actions">
        {!device && <button type="button" disabled={busy} onClick={() => {
          setReview(null);
          if (password.current) password.current.value = '';
          setStep('brand');
        }}>Back</button>}
        <button type="submit" className="primary" disabled={busy}>{device ? 'Save device' : busy ? 'Testing connection…' : 'Test connection & review'}</button>
        <button type="button" onClick={close}>Cancel</button>
      </div>
    </form>
    {step === 'review' && review && <section className="review"><BrandMark brand={brand} /><h2>Review device</h2><dl><dt>Name</dt><dd>{String(review.data.name)}</dd><dt>Address</dt><dd>{String(review.data.host)}</dd><dt>Channels</dt><dd>{review.channels.length}</dd></dl><p className={feedback.error ? 'error' : 'muted'} role={feedback.error ? 'alert' : 'status'}>{feedback.text}</p><div className="actions"><button disabled={busy} onClick={() => setStep('connect')}>Back</button><button className="primary" disabled={busy} onClick={() => void save()}>{busy ? 'Saving device…' : 'Add device'}</button><button onClick={close}>Cancel</button></div></section>}
  </Modal>;
}

export function Management({ sites, devices, canManageDevices, addSite, addDevice, findDevices, importSetup, editSite, editDevice, onRemoveSite, onRemove }: {
  sites: Site[]; devices: Device[]; canManageDevices: boolean; addSite: () => void; addDevice: () => void;
  findDevices?: () => void; importSetup?: () => void;
  editSite: (site: Site) => void; editDevice: (device: Device) => void;
  onRemoveSite: (id: string) => Promise<void>; onRemove: (id: string) => Promise<void>;
}) {
  const [target, setTarget] = useState<{ kind: 'site' | 'device'; id: string; name: string } | null>(null);
  const [orphanPins, setOrphanPins] = useState<CertificatePin[] | null>(null);
  const [pinError, setPinError] = useState('');
  const [pinsBusy, setPinsBusy] = useState(false);
  async function reviewPins(retire?: CertificatePin) {
    setPinsBusy(true); setPinError('');
    try {
      if (retire) await api('/devices/certificate/orphans', { data: retire });
      setOrphanPins(await api<CertificatePin[]>('/devices/certificate/orphans'));
    } catch (err) { setPinError(message(err)); }
    finally { setPinsBusy(false); }
  }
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
    {canManageDevices && <section className="panel">
      <header className="section-head"><h2>Unused HTTPS certificate pins</h2><button disabled={pinsBusy} onClick={() => void reviewPins()}>Review pins</button></header>
      {pinError && <p role="alert" className="error">{pinError}</p>}
      {orphanPins?.length === 0 && <p className="muted">No unused pins.</p>}
      <ul className="items">{orphanPins?.map(pin => <li key={JSON.stringify([pin.host, pin.port])}><div style={{ overflowWrap: 'anywhere' }}>
        <strong>{pin.host} · port {pin.port}</strong><small>SHA-256: {pin.fingerprint}</small></div>
        <button disabled={pinsBusy} className="danger" onClick={() => { if (window.confirm('Retire this unused HTTPS certificate pin?')) void reviewPins(pin); }}>Retire pin</button></li>)}</ul>
    </section>}
    <section className="panel">
      <header className="section-head"><h2>Devices</h2><div className="actions">
        {findDevices && <button onClick={findDevices}><Icon name="search" />Find devices</button>}
        {importSetup && <button onClick={importSetup}>Setup file</button>}
        {canManageDevices && <button className="primary" onClick={addDevice}>Add device</button>}
      </div></header>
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
