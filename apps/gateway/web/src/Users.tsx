import { useEffect, useState, type FormEvent } from 'react';
import { api, message, type ActionName, type Channel, type Role, type Site, type User, type UserRecord } from './api';

const roles: Record<Role, string> = {
  operator: 'Operator', supervisor: 'Supervisor', administrator: 'Administrator', system_owner: 'IT / System owner',
};
const actions = [
  ['view_live', 'Live'], ['view_recording', 'Recordings'], ['snapshot', 'Snapshot'], ['export', 'Export'], ['ptz', 'PTZ'],
] as const satisfies readonly (readonly [ActionName, string])[];
type SiteGrant = { site_id: string; action: typeof actions[number][0] };
type CameraGrant = { channel_id: string; action: ActionName };

function sameCameraGrant(a: CameraGrant, b: CameraGrant) {
  return a.channel_id === b.channel_id && a.action === b.action;
}

function scoped(role: Role) { return role === 'operator' || role === 'supervisor'; }
function allowed(role: Role, action: SiteGrant['action']) {
  return role !== 'operator' || (action !== 'export' && action !== 'ptz');
}

function passwordRules(password: string) {
  const length = Array.from(password).length;
  const lenOk = length >= 10 && length <= 256;
  const classes = [/[a-z]/, /[A-Z]/, /[0-9]/, /[^a-zA-Z0-9]/].filter(pattern => pattern.test(password)).length;
  const ready = lenOk && classes >= 3;
  const bars = length === 0 ? 0 : ready ? 4 : Math.max(1, Math.min(3, Number(length >= 6) + Number(lenOk) + Math.min(2, classes)));
  return { ready, bars };
}

function PasswordField({ label, value, onChange }: { label: string; value: string; onChange: (value: string) => void }) {
  const { ready, bars } = passwordRules(value);
  return <div className="password-field">
    <label>{label}<input type="password" autoComplete="new-password" value={value} onChange={event => onChange(event.target.value)} required /></label>
    <div className={ready ? 'password-strength ready' : 'password-strength'} role="meter" aria-label="Password strength"
      aria-valuemin={0} aria-valuemax={4} aria-valuenow={bars}>
      {[1, 2, 3, 4].map(bar => <span key={bar} className={bar <= bars ? 'filled' : undefined} />)}
    </div>
    <small>Use 10–256 characters and at least three of: lowercase, uppercase, digits, symbols.</small>
  </div>;
}

function GrantMatrix({ sites, role, grants, locked, onChange }: {
  sites: Site[]; role: Role; grants: SiteGrant[]; locked: boolean; onChange: (grants: SiteGrant[]) => void;
}) {
  if (!scoped(role)) return <div className="user-notice">
    <strong>Implicit global access</strong><p className="muted">{roles[role]} has access to every site, camera, device setting, user roster, and audit log.</p>
  </div>;
  if (!sites.length) return <p className="muted">No sites yet — add a device to create a site.</p>;
  return <div className="grant-scroll" tabIndex={0} role="region" aria-label="Site access matrix">
    <table className="grant-matrix">
      <thead><tr><th scope="col">Site</th>{actions.map(([action, label]) => <th key={action} scope="col">{label}</th>)}</tr></thead>
      <tbody>{sites.map(site => <tr key={site.id}>
        <th scope="row">{site.name}</th>
        {actions.map(([action, label]) => {
          const index = grants.findIndex(grant => grant.site_id === site.id && grant.action === action);
          const canGrant = allowed(role, action);
          return <td key={action}><input type="checkbox" aria-label={site.name + ': ' + label}
            checked={canGrant && index >= 0} disabled={locked || !canGrant}
            onChange={() => onChange(index < 0 ? [...grants, { site_id: site.id, action }] : grants.filter((_, i) => i !== index))} /></td>;
        })}
      </tr>)}</tbody>
    </table>
  </div>;
}

function initials(name: string) {
  return name.trim().split(/\s+/).slice(0, 2).map(part => Array.from(part)[0]?.toUpperCase()).join('');
}

function UserEditor({ actor, record, sites, channels, onSaved, onCancel }: {
  actor: User; record?: UserRecord; sites: Site[]; channels: Channel[];
  onSaved: (user: UserRecord) => void; onCancel: () => void;
}) {
  const [username, setUsername] = useState('');
  const [displayName, setDisplayName] = useState(record?.display_name ?? '');
  const [role, setRole] = useState<Role>(record?.role ?? 'operator');
  const [disabled, setDisabled] = useState(record?.disabled ?? false);
  const [password, setPassword] = useState('');
  const [resetOpen, setResetOpen] = useState(false);
  const [resetPassword, setResetPassword] = useState('');
  const [busy, setBusy] = useState<'save' | 'reset' | null>(null);
  const [feedback, setFeedback] = useState<{ error: boolean; text: string } | null>(null);
  const [removedCameraGrants, setRemovedCameraGrants] = useState<CameraGrant[]>([]);
  const [grants, setGrants] = useState<SiteGrant[]>(() => record ? record.grants.flatMap(grant => {
    const action = actions.find(([action]) => action === grant.action)?.[0];
    return grant.scope.kind === 'site' && action ? [{ site_id: grant.scope.id, action }] : [];
  }) : sites.flatMap(({ id }) => [
    { site_id: id, action: 'view_live' as const }, { site_id: id, action: 'view_recording' as const },
  ]));
  const actorIsOwner = actor.role === 'system_owner';
  const isSelf = record?.id === actor.id;
  const locked = record?.role === 'system_owner' && !actorIsOwner;
  const path = record ? '/users/' + encodeURIComponent(record.id) : '/users';
  const cameraGrants = (record?.grants ?? []).flatMap(({ scope, action }) =>
    scope.kind === 'channel' ? [{ channel_id: scope.id, action }] : []
  ).filter(grant => !removedCameraGrants.some(removed => sameCameraGrant(grant, removed)));

  async function save(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (locked || busy || (!record && !passwordRules(password).ready)) return;
    setBusy('save');
    setFeedback(null);
    const access = { display_name: displayName, role, grants: scoped(role) ? grants.filter(grant => allowed(role, grant.action)) : [] };
    try {
      const user = await api<UserRecord>(path, record
        ? { method: 'PUT', data: { ...access, disabled, remove_camera_grants: removedCameraGrants } }
        : { data: { ...access, username, password } });
      setDisplayName(user.display_name);
      setRemovedCameraGrants([]);
      setFeedback({ error: false, text: 'Changes saved.' });
      onSaved(user);
    } catch (err) { setFeedback({ error: true, text: message(err) }); }
    finally { setBusy(null); }
  }

  async function reset(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!record || locked || busy || !passwordRules(resetPassword).ready) return;
    setBusy('reset');
    setFeedback(null);
    try {
      await api(path + '/password', { data: { password: resetPassword } });
      setResetOpen(false);
      setResetPassword('');
      setFeedback({ error: false, text: 'Password reset.' });
    } catch (err) { setFeedback({ error: true, text: message(err) }); }
    finally { setBusy(null); }
  }

  return <section className="panel user-editor" aria-label={record ? 'Edit user' : 'Create user'}>
    <header className="section-head user-editor-head">
      {record && <span className="user-avatar" aria-hidden="true">{initials(record.display_name)}</span>}
      <div>
        <h2>{record?.display_name ?? 'Create local workstation user'}</h2>
        <p className="muted">{record ? `@${record.username}${isSelf ? ' · Signed in' : ''}` : 'Role sets the ceiling; site checkboxes grant site access below that ceiling.'}</p>
      </div>
      {record ? !locked && <button type="button" aria-expanded={resetOpen} disabled={!!busy} onClick={() => {
        setResetOpen(!resetOpen); setResetPassword(''); setFeedback(null);
      }}>Reset password</button> : <button type="button" disabled={!!busy} onClick={onCancel}>Cancel</button>}
    </header>
    {locked && <p className="user-notice">Only another System owner can edit, reset passwords for, or disable System owner accounts.</p>}
    {resetOpen && <form className="user-notice" onSubmit={reset}>
      <h3 className="eyebrow">Reset password for @{record?.username}</h3>
      <PasswordField label="New password" value={resetPassword} onChange={setResetPassword} />
      <div className="actions"><button className="primary" disabled={!!busy || !passwordRules(resetPassword).ready}>Set password</button></div>
    </form>}
    <form onSubmit={save}>
      <div className={record ? '' : 'form-row user-name-row'}>
        {!record && <label>Username<input value={username} onChange={event => setUsername(event.target.value)} autoComplete="off" maxLength={64} required /></label>}
        <label>Display name<input value={displayName} onChange={event => setDisplayName(event.target.value)} disabled={locked} maxLength={120} required /></label>
      </div>
      {!record && <PasswordField label="Initial password" value={password} onChange={setPassword} />}
      <fieldset className="user-roles" disabled={locked || isSelf}>
        <legend className="eyebrow">Role</legend>
        <div className="actions">
          {(Object.keys(roles) as Role[]).filter(value => value !== 'system_owner' || actorIsOwner || record?.role === value).map(value =>
            <button key={value} type="button" aria-pressed={value === role} onClick={() => {
              setRole(value);
              setGrants(previous => previous.filter(grant => allowed(value, grant.action)));
            }}>{roles[value]}</button>)}
        </div>
      </fieldset>
      {record && <label className="check"><input type="checkbox" checked={disabled} disabled={locked || isSelf}
        onChange={event => setDisabled(event.target.checked)} /> Disabled</label>}
      <GrantMatrix sites={sites} role={role} grants={grants} locked={locked || isSelf} onChange={setGrants} />
      {cameraGrants.length > 0 && <div className="user-notice camera-grants">
        <h3 className="eyebrow">Camera exceptions ({cameraGrants.length})</h3>
        <div className="actions">{cameraGrants.map(grant => {
          const camera = channels.find(channel => channel.id === grant.channel_id)?.name ?? 'Camera ' + grant.channel_id.slice(0, 8);
          return <span className="camera-grant" key={grant.channel_id + grant.action}>
            {camera} <small>{grant.action}</small>
            {!locked && <button type="button" aria-label={`Remove ${camera} ${grant.action} exception`}
              onClick={() => setRemovedCameraGrants(previous => [...previous, grant])}>×</button>}
          </span>;
        })}</div>
      </div>}
      {feedback && <p role={feedback.error ? 'alert' : 'status'} className={feedback.error ? 'error' : 'user-success'}>{feedback.text}</p>}
      {!locked && <div className="actions user-save">
        <button className="primary" disabled={!!busy || (!record && !passwordRules(password).ready)}>{record ? 'Save changes' : 'Create user'}</button>
      </div>}
    </form>
  </section>;
}

export function Users({ actor, sites, channels }: { actor: User; sites: Site[]; channels: Channel[] }) {
  const [users, setUsers] = useState<UserRecord[]>([]);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);
  const [search, setSearch] = useState('');
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState('');
  useEffect(() => {
    const controller = new AbortController();
    api<UserRecord[]>('/users', { signal: controller.signal }).then(records => {
      if (!controller.signal.aborted) {
        setUsers(records);
        setSelectedId(records[0]?.id ?? null);
      }
    }).catch(err => {
      if (!controller.signal.aborted) setError(message(err));
    }).finally(() => {
      if (!controller.signal.aborted) setLoading(false);
    });
    return () => controller.abort();
  }, []);
  const query = search.trim().toLowerCase();
  const filtered = users.filter(user => [user.username, user.display_name, user.role, roles[user.role]].some(value => value.toLowerCase().includes(query)));
  const selected = users.find(user => user.id === selectedId);
  function saved(user: UserRecord) {
    setUsers(previous => [...previous.filter(record => record.id !== user.id), user].sort((a, b) => a.username.localeCompare(b.username)));
    setSelectedId(user.id);
    setCreating(false);
  }
  return <div className="users-workspace">
    <section className="panel user-roster" aria-label="User roster">
      <header className="section-head">
        <h2 className="eyebrow">Users ({users.length})</h2>
        <button className="primary" disabled={loading || !!error} onClick={() => setCreating(true)}>+ New</button>
      </header>
      <input aria-label="Search users" placeholder="Search users…" type="search" value={search} onChange={event => setSearch(event.target.value)} />
      {error ? <p className="error" role="alert">{error}</p> : loading ? <p className="muted" role="status">Loading users…</p> :
        !filtered.length ? <p className="muted">{users.length ? 'No users match this search.' : 'No users yet.'}</p> :
        <ul className="user-list">{filtered.map(user => <li key={user.id}>
          <button aria-pressed={!creating && user.id === selectedId} onClick={() => { setSelectedId(user.id); setCreating(false); }}>
            <span className="user-avatar" aria-hidden="true">{initials(user.display_name)}</span>
            <span className="user-summary"><strong>{user.display_name}</strong><small>@{user.username}</small>
              <span className="user-badges"><span>{roles[user.role]}</span>{user.disabled && <span className="disabled-badge">Disabled</span>}</span>
            </span>
          </button>
        </li>)}</ul>}
    </section>
    {creating || selected ? <UserEditor key={creating ? 'new' : selected?.id} actor={actor} record={creating ? undefined : selected}
      sites={sites} channels={channels} onSaved={saved} onCancel={() => setCreating(false)} /> :
      <section className="panel empty"><p className="muted">{loading ? 'Loading user workspace…' : 'Select or create a user.'}</p></section>}
  </div>;
}
