import { useEffect, useRef, useState, type FormEvent } from 'react';
import { api, brands, message, request, type Brand } from './api';
import { Modal } from './Catalog';
import { Icon } from './Chrome';

export function Diagnostics() {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');

  async function download() {
    setBusy(true);
    setError('');
    try {
      const response = await request('/diagnostics/export', { method: 'POST' });
      const url = URL.createObjectURL(await response.blob());
      const link = document.createElement('a');
      link.href = url;
      link.download = 'unified-vms-diagnostics.json';
      document.body.appendChild(link);
      link.click();
      link.remove();
      window.setTimeout(() => URL.revokeObjectURL(url), 0);
    } catch (err) {
      setError(message(err));
    } finally {
      setBusy(false);
    }
  }

  return <section className="panel">
    <header className="section-head">
      <div><h2>Diagnostics</h2><p className="muted">Sanitized logs, system information, and device counts for support.</p></div>
      <button disabled={busy} onClick={() => void download()}><Icon name="download" />{busy ? 'Preparing…' : 'Download diagnostics'}</button>
    </header>
    {error && <p className="error" role="alert">{error}</p>}
  </section>;
}

const categories = { all: 'All', sign_in: 'Sign-ins', device: 'Devices', video: 'Video', users: 'Users' } as const;
type AuditRow = { seq: number; at: string; username: string | null; action: string; target: string; outcome: string; detail: string; hash: string };
const success = (row: AuditRow) => row.outcome === 'ok' || row.outcome === 'success';

export function AuditTrail() {
  const [category, setCategory] = useState<keyof typeof categories>('all');
  const [search, setSearch] = useState('');
  const [failed, setFailed] = useState(false);
  const [utc, setUtc] = useState(false);
  const [rows, setRows] = useState<AuditRow[]>([]);
  const [selected, setSelected] = useState<number>();
  const [error, setError] = useState('');
  const [checking, setChecking] = useState(false);
  const [chain, setChain] = useState<{ text: string; error?: boolean }>();
  const [revision, setRevision] = useState(0);
  const query = '?' + new URLSearchParams({ category, q: search, failed_only: String(failed) });
  const selectedRow = rows.find(row => row.seq === selected);
  useEffect(() => {
    const controller = new AbortController();
    setError('');
    api<AuditRow[]>('/audit' + query, { signal: controller.signal }).then(setRows).catch(err => {
      if (!controller.signal.aborted) setError(message(err));
    });
    return () => controller.abort();
  }, [query, revision]);
  async function verify() {
    setChecking(true);
    try {
      const { verified } = await api<{ verified: number }>('/audit/verify', { method: 'POST' });
      setChain({ text: `Audit chain verified (${verified} entries)` });
    } catch (err) { setChain({ text: message(err), error: true }); }
    finally { setChecking(false); setRevision(value => value + 1); }
  }
  const timestamp = (at: string) => new Intl.DateTimeFormat(undefined, {
    day: '2-digit', month: 'short', hour: '2-digit', minute: '2-digit', second: '2-digit',
    ...(utc ? { timeZone: 'UTC', timeZoneName: 'short' } : {}),
  }).format(new Date(at));
  return <div className="management">
    <section className="panel parity-notice" role="status">
      <Icon name="shield-check" /><div><strong className={chain?.error ? 'error' : undefined}>{checking ? 'Verifying SHA-256 audit chain…' : chain?.text ?? 'SHA-256 chain not verified this session'}</strong>
        {!chain && !checking && <p className="muted">Each row hashes the entry before it. Click Verify chain to recompute every link.</p>}</div>
    </section>
    <section className="panel audit-panel">
      <header className="section-head"><h2>Audit Trail</h2><div className="actions">
        <button onClick={() => void verify()} disabled={checking}>Verify chain</button><a className="button" href={'/api/audit/csv' + query} download>Export CSV</a>
      </div></header>
      <div className="actions"><input aria-label="Filter audit events" placeholder="Filter by person, device, action…" value={search} onChange={event => setSearch(event.target.value)} />
        <div className="segmented">{Object.entries(categories).map(([value, label]) => <button key={value} aria-pressed={value === category} onClick={() => setCategory(value as keyof typeof categories)}>{label}</button>)}</div>
        <button aria-pressed={failed} onClick={() => setFailed(!failed)}>Failed only</button>
        <div className="segmented"><button aria-pressed={!utc} onClick={() => setUtc(false)}>Local</button><button aria-pressed={utc} onClick={() => setUtc(true)}>UTC</button></div>
      </div>
      {error && <p className="error" role="alert">{error} <button onClick={() => setRevision(value => value + 1)}>Retry</button></p>}
      <div className="audit-table"><table><thead><tr>{['When', 'Who', 'Action', 'Target', 'Hash'].map(label => <th key={label} scope="col">{label}</th>)}</tr></thead>
        <tbody>{rows.map(row => <tr key={row.seq} data-selected={selected === row.seq}>
          <td>{timestamp(row.at)}</td><td>{row.username ?? 'system'}</td>
          <td><button aria-pressed={selected === row.seq} onClick={() => setSelected(row.seq)}><span className={success(row) ? 'muted' : 'error'}>{row.outcome}</span> {row.action}</button></td>
          <td>{row.target || '–'}</td><td><code>{row.hash.slice(0, 8)}…</code></td>
        </tr>)}</tbody>
      </table>{!rows.length && !error && <p className="muted">No audit events match the current filter</p>}</div>
    </section>
    {selectedRow && <section className="panel audit-detail"><h2>Entry #{selectedRow.seq}</h2><p>{selectedRow.action} · {selectedRow.outcome} · {selectedRow.target || '–'}</p><p>{selectedRow.detail}</p>
      <strong>SHA-256 hash</strong><p><code>{selectedRow.hash}</code></p></section>}
  </div>;
}

export type FoundDevice = { address: string; model: string | null; vendor: Brand | null };
export function FindDevices({ close, choose, known }: { close: () => void; choose: (result: FoundDevice) => void; known: string[] }) {
  const [found, setFound] = useState<FoundDevice[]>();
  const [error, setError] = useState('');
  const [scan, setScan] = useState(0);
  useEffect(() => {
    const controller = new AbortController();
    setFound(undefined); setError('');
    api<FoundDevice[]>('/devices/discover', { method: 'POST', signal: controller.signal }).then(setFound).catch(err => {
      if (!controller.signal.aborted) setError(message(err));
    });
    return () => controller.abort();
  }, [scan]);
  return <Modal title="Find devices on the local network" onClose={close}>
    <p className="muted">Searches the gateway’s local network without sending a username or password.</p>
    {error ? <p className="error" role="alert">{error}</p> : !found ? <p role="status">Searching the local network…</p>
      : found.length ? <ul className="items">{found.map(device => <li key={device.address}><div><strong>{device.address}</strong>
        <small>{[device.vendor ? brands[device.vendor] : 'Brand not recognized', device.model].filter(Boolean).join(' · ')}</small></div>
        <button disabled={!device.vendor || known.includes(device.address)} onClick={() => choose(device)}>{known.includes(device.address) ? 'Already added' : 'Connect'}</button></li>)}</ul>
      : <p role="status">No devices answered. Make sure the recorder is on the gateway’s network and ONVIF is enabled, or add it by address.</p>}
    <div className="actions"><button onClick={() => setScan(value => value + 1)} disabled={!found && !error}>Search again</button><button onClick={close}>Close</button></div>
  </Modal>;
}

type Changed = { created: number; updated: number; skipped: number };
type Stats = Record<'sites' | 'areas' | 'devices' | 'channels' | 'groups' | 'layouts' | 'users', Changed>;
type DeviceAddress = { host: string; http_port: number; rtsp_port: number; https: boolean };
type DeviceRow = { id: string; name: string };
type SetupTicket = {
  ticket: string;
  summary: { exported_at: string; app_version: string; sha256_prefix: string; includes_passwords: boolean; includes_users: boolean; counts: Record<string, number> };
  preview: {
    stats: Stats; site_collisions: { file_name: string; local_name: string; new_name: string }[];
    address_changes: (DeviceRow & { old: DeviceAddress; new: DeviceAddress; password: string })[];
    replaceable_passwords: DeviceRow[]; skipped: { kind: string; name: string; reason: unknown }[];
    accounts: { username: string; role: string; display_name: string; outcome: string; demoted: boolean; disabled: boolean }[];
  };
};
type Report = {
  stats: Stats; kept_users: string[]; demoted_users: string[];
  renamed_sites: { file_name: string; name: string }[]; devices_needing_password: DeviceRow[];
  skipped: SetupTicket['preview']['skipped'];
  devices_with_file_password: string[];
};
const statNames = { sites: 'Sites', areas: 'Areas', devices: 'Devices', channels: 'Cameras', groups: 'Camera groups', layouts: 'Layouts', users: 'Accounts' } as const;
function ImportCounts({ stats }: { stats: Stats }) {
  return <ul className="items">{(Object.keys(statNames) as (keyof Stats)[]).filter(key => stats[key].created + stats[key].updated + stats[key].skipped > 0)
    .map(key => <li key={key}><strong>{statNames[key]}</strong><span>{stats[key].created} new · {stats[key].updated} updated · {stats[key].skipped} skipped</span></li>)}</ul>;
}
function SkippedRows({ rows }: { rows: SetupTicket['preview']['skipped'] }) {
  return rows.length > 0 && <section><h3>Not imported</h3><ul>{rows.map((row, index) => <li key={index}>{row.name || row.kind}: {
    typeof row.reason === 'string' ? row.reason.replace(/([a-z])([A-Z])/g, '$1 $2') : JSON.stringify(row.reason)
  }</li>)}</ul></section>;
}
const encodeFile = (file: File) => new Promise<string>((resolve, reject) => {
  const reader = new FileReader();
  reader.onload = () => resolve(String(reader.result).split(',', 2)[1]);
  reader.onerror = () => reject(new Error("Couldn't read the setup file."));
  reader.readAsDataURL(file);
});
const address = (value: DeviceAddress) => `${value.https ? 'https' : 'http'}://${value.host}:${value.http_port} · video port ${value.rtsp_port}`;

export function SetupImport({ close, canImportUsers, dirtyLayout, imported, checked }: { close: () => void; canImportUsers: boolean; dirtyLayout?: string; imported: () => void; checked: () => void }) {
  const [file, setFile] = useState<File>();
  const [opened, setOpened] = useState<SetupTicket>();
  const [report, setReport] = useState<Report>();
  const [users, setUsers] = useState(false);
  const [merge, setMerge] = useState(false);
  const [replace, setReplace] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [checks, setChecks] = useState<{ total: number; done: number; connected: number }>();
  const checking = useRef<AbortController>(null);
  const fileInput = useRef<HTMLInputElement>(null);
  useEffect(() => () => checking.current?.abort(), []);
  function discard() {
    if (opened) void api('/setup/open', { method: 'DELETE', data: { ticket: opened.ticket } }).catch(() => undefined);
    setOpened(undefined); setError(''); setMerge(false); setReplace(false); setUsers(false);
  }
  async function preview(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!file || busy) return;
    if (file.size > 32 * 1024 * 1024) { setError('Setup file is too large (maximum 32 MiB).'); return; }
    const form = event.currentTarget;
    const passphrase = new FormData(form).get('passphrase');
    form.reset();
    setBusy(true); setError('');
    try { setOpened(await api<SetupTicket>('/setup/open', { data: { file: await encodeFile(file), passphrase } })); }
    catch (err) { setError(message(err)); }
    finally { setBusy(false); }
  }
  async function apply() {
    if (!opened || busy) return;
    setBusy(true); setError('');
    try {
      setReport(await api<Report>('/setup/import', { data: {
        ticket: opened.ticket, import_users: canImportUsers && users, merge_sites_by_name: merge, replace_saved_passwords: replace,
      } }));
      setOpened(undefined); setFile(undefined); imported();
    } catch (err) { setError(message(err)); }
    finally { setBusy(false); }
  }
  async function checkConnections(ids: string[]) {
    const controller = new AbortController();
    checking.current = controller;
    const targets = ids.slice(0, 64);
    let connected = 0;
    let done = 0;
    setChecks({ total: targets.length, done, connected });
    for (const id of targets) {
      if (controller.signal.aborted) return;
      try {
        const { rtsp } = await api<{ rtsp: string }>('/devices/' + encodeURIComponent(id) + '/probe', { method: 'POST', signal: controller.signal });
        if (rtsp === 'Verified' || rtsp === 'NotChecked') connected++;
      } catch { if (controller.signal.aborted) return; }
      setChecks({ total: targets.length, done: ++done, connected });
    }
    checked();
  }
  return <Modal title={report ? 'Setup imported' : 'Import a setup file'} onClose={() => { if (!busy) { discard(); close(); } }}>
    <div className="wizard-steps">{['Open file', 'Review changes', 'Result'].map((label, index) => <span key={label} className={index === (report ? 2 : opened ? 1 : 0) ? 'active' : ''}><span className="step-number">{index + 1}</span>{label}</span>)}</div>
    {error && <p className="error" role="alert">{error}</p>}
    {report ? <><ImportCounts stats={report.stats} /><SkippedRows rows={report.skipped} />
      {!!report.renamed_sites.length && <p>Renamed sites: {report.renamed_sites.map(site => `${site.file_name} → ${site.name}`).join(', ')}</p>}
      {!!report.kept_users.length && <p>Accounts already here were left as they are: {report.kept_users.join(', ')}</p>}
      {!!report.demoted_users.length && <p>Imported as administrators: {report.demoted_users.join(', ')}</p>}
      {!!report.devices_needing_password.length && <p>Enter the password for: {report.devices_needing_password.map(device => device.name).join(', ')}</p>}
      {!!report.devices_with_file_password.length && !checks && <button onClick={() => void checkConnections(report.devices_with_file_password)}>Check connections</button>}
      {checks && <p role="status">Checked {checks.done} of {checks.total} · {checks.connected} connected · {checks.done - checks.connected} need attention</p>}
      <div className="actions"><button className="primary" onClick={close}>Done</button></div></>
    : opened ? <>
      <p>Exported {new Date(opened.summary.exported_at).toLocaleString()} · Unified VMS {opened.summary.app_version}</p>
      <p className="muted"><code>sha256 {opened.summary.sha256_prefix}</code></p>
      {!opened.summary.includes_passwords && <p className="parity-notice">Device passwords not included. Enter each device’s password after import.</p>}
      <ImportCounts stats={opened.preview.stats} />
      {dirtyLayout && <p className="parity-notice">If this import changes “{dirtyLayout}”, its unsaved layout edits will be discarded.</p>}
      {!!opened.preview.site_collisions.length && <section><h3>Sites with the same name</h3><ul>{opened.preview.site_collisions.map(site => <li key={site.new_name}>{site.file_name} → {merge ? site.local_name : site.new_name}</li>)}</ul>
        <label className="check"><input type="checkbox" checked={merge} onChange={event => setMerge(event.target.checked)} disabled={busy} />Merge sites by name</label></section>}
      {!!opened.preview.address_changes.length && <section><h3>Devices moving to another address</h3><ul>{opened.preview.address_changes.map(device => <li key={device.id}>{device.name}: {address(device.old)} → {address(device.new)}{device.password === 'DropLocal' ? ' · Saved password will be dropped' : ''}</li>)}</ul></section>}
      {!!opened.preview.replaceable_passwords.length && <label className="check"><input type="checkbox" checked={replace} onChange={event => setReplace(event.target.checked)} disabled={busy} />Replace saved passwords for {opened.preview.replaceable_passwords.map(device => device.name).join(', ')}</label>}
      {opened.summary.includes_users && <section><h3>Accounts in the file</h3><ul>{opened.preview.accounts.map(account => <li key={account.username}>{account.display_name} ({account.username}) · {account.role.replace(/_/g, ' ')} · {account.outcome}{account.disabled ? ' · Disabled' : ''}{account.demoted ? ' · Imported as administrator' : ''}</li>)}</ul>
        <label className="check"><input type="checkbox" checked={users} onChange={event => setUsers(event.target.checked)} disabled={busy || !canImportUsers} />Import accounts not already here{!canImportUsers && ' (requires Manage Users)'}</label></section>}
      <SkippedRows rows={opened.preview.skipped} />
      <div className="actions"><button onClick={discard} disabled={busy}>Back</button><button onClick={() => { discard(); close(); }} disabled={busy}>Cancel</button><button className="primary" onClick={() => void apply()} disabled={busy}>{busy ? 'Importing…' : 'Import'}</button></div>
    </> : <form onSubmit={preview}>
      <p className="muted">Choose a Unified VMS setup file and enter its passphrase to preview what changes on the gateway.</p>
      <div>
        <input hidden ref={fileInput} type="file" accept=".uvms" onChange={event => setFile(event.target.files?.[0])} disabled={busy} />
        <div className="actions"><button type="button" onClick={() => fileInput.current?.click()} disabled={busy}>Choose setup file (.uvms)</button><span aria-live="polite">{file?.name ?? 'No file chosen'}</span></div>
      </div>
      <label>Passphrase<input name="passphrase" type="password" autoComplete="off" required disabled={busy} /></label>
      <div className="actions"><button type="button" onClick={close} disabled={busy}>Cancel</button><button className="primary" type="submit" disabled={busy || !file}>{busy ? 'Opening…' : 'Open file'}</button></div>
    </form>}
  </Modal>;
}
