import { useState, type FormEvent } from 'react';
import { api, message, type AuthResult, type Health } from './api';
import { Icon, StatusBar, ThemeButton } from './Chrome';

export function Auth({ health, notice, signedIn, theme, toggleTheme }: {
  health: Health | null; notice: string; signedIn: (result: AuthResult) => void;
  theme: 'dark' | 'light'; toggleTheme: () => void;
}) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [password, setPassword] = useState('');
  const [showPassword, setShowPassword] = useState(false);
  const [showRepeat, setShowRepeat] = useState(false);
  const setup = health?.needs_bootstrap ?? false;
  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const fields = new FormData(event.currentTarget);
    if (setup && fields.get('password') !== fields.get('repeat')) { setError('Passwords do not match.'); return; }
    const data = { username: fields.get('username'), display_name: fields.get('display_name'), password: fields.get('password') };
    setBusy(true); setError('');
    try { signedIn(await api<AuthResult>(setup ? '/bootstrap' : '/auth/login', { data, auth: false })); }
    catch (err) { setError(message(err)); }
    finally { setBusy(false); }
  }
  const passwordLength = Array.from(password).length;
  const lengthOk = passwordLength >= 10 && passwordLength <= 256;
  const classes = [/[a-z]/.test(password), /[A-Z]/.test(password), /[0-9]/.test(password), /[^a-zA-Z0-9]/.test(password)];
  const classCount = classes.filter(Boolean).length;
  const strength = !passwordLength ? 0 : lengthOk && classCount >= 3 ? 4 : Math.min(3, Math.max(1, Number(passwordLength >= 6) + Number(lengthOk) + Math.min(2, classCount)));
  const rules = [lengthOk, classes[0], classes[1], classes[2] || classes[3]];
  const ruleLabels = ['10+ chars', 'a-z', 'A-Z', '0-9 / symbol'];
  return <div className="auth-shell">
    <header className="auth-topbar">
      <div className="auth-brand"><img src="/brand/logo.png" alt="" /><strong>Unified VMS</strong><span className="meta">{health?.version && `v${health.version}`}</span><span className="vrule" /><span className="eyebrow">{setup ? 'FIRST-TIME WORKSTATION SETUP' : 'AUTHENTICATION · SHIFT SIGN IN'}</span></div>
      <div className="auth-security"><span className="meta">LOCAL ARGON2ID</span><span className="vrule" /><span className="meta">12H SESSION</span><ThemeButton theme={theme} toggle={toggleTheme} /></div>
    </header>
    <main className="auth-body">
      <section className="login">
        <div className="login-content">
          <header className="login-heading"><p className="eyebrow accent">{setup ? 'FIRST RUN · WORKSTATION CLAIM' : 'SHIFT HANDOFF · LOCAL OPERATOR'}</p><h1>{!health ? 'Connecting to gateway' : setup ? 'Set up your control room' : 'Sign in'}</h1><p className="muted">{setup ? 'Create the local IT / System owner account for this workstation.' : 'Enter your local username and password to unlock workspace controls.'}</p></header>
          {health && notice && <div className="notice" role="alert"><Icon name="triangle-alert" /><div><strong>Session ended</strong><p>{notice}</p></div></div>}
          {health && <form className="login-form" onSubmit={submit}>
            <fieldset disabled={busy}>
              <label>Username<input name="username" placeholder="username" autoComplete="username" autoFocus required /></label>
              {setup && <label>Display name<input name="display_name" placeholder="display name" autoComplete="name" required /></label>}
              <label>Password<span className="password-field"><input name="password" placeholder="password" type={showPassword ? 'text' : 'password'} autoComplete={setup ? 'new-password' : 'current-password'} value={password} onChange={event => setPassword(event.target.value)} required /><button type="button" className="icon-button" aria-label={showPassword ? 'Hide password' : 'Show password'} onClick={() => setShowPassword(!showPassword)}><Icon name={showPassword ? 'eye-off' : 'eye'} /></button></span></label>
              {setup && <><div className="password-rules"><div className="strength-gauge">{rules.map((_, i) => <span key={i} className={i < strength ? 'met' : ''} />)}</div><div className="rule-labels">{rules.map((met, i) => <span key={i} className={met ? 'met' : ''}>{met ? '✓' : '·'} {ruleLabels[i]}</span>)}</div></div><label>Repeat password<span className="password-field"><input name="repeat" placeholder="password" type={showRepeat ? 'text' : 'password'} autoComplete="new-password" required /><button type="button" className="icon-button" aria-label={showRepeat ? 'Hide repeat password' : 'Show repeat password'} onClick={() => setShowRepeat(!showRepeat)}><Icon name={showRepeat ? 'eye-off' : 'eye'} /></button></span></label></>}
            </fieldset>
            {error && <p className="error" role="alert">{error}</p>}
            <button className="primary login-submit" disabled={busy}>{busy ? (setup ? 'Creating system owner…' : 'Signing in…') : setup ? 'Create system owner' : 'Sign in to workspace'}</button>
          </form>}
          {!health && notice && <p className="error" role="alert">{notice}</p>}
        </div>
        <div className="login-footer"><Icon name="info" /><p className="muted">{setup ? 'Set up the first account from the gateway machine.' : 'Sessions unlock controls for 12 hours. Forgotten passwords can be reset by an IT / System owner.'}</p></div>
      </section>
      <section className="auth-stage" aria-label="Unified VMS security overview">
        <header><span className="eyebrow">{setup ? 'LOCAL WORKSTATION NODE' : 'PRE-AUTH SECURITY ISOLATION'}</span><span className="status-pill"><i className="dot ok" />{setup ? 'Engine Ready' : 'Catalog Sealed Until Sign-In'}</span></header>
        <div className="auth-art"><img src={setup ? '/brand/auth-control-room.jpg' : '/brand/auth-uvms-vault.jpg'} alt={setup ? 'Unified VMS multi-vendor control room' : 'Unified VMS sealed workstation vault'} /></div>
        <footer><div><p className="eyebrow accent">{setup ? 'FIG 01 // LOCAL MULTI-VENDOR CONTROL NODE' : 'FIG 02 // ZERO DATA EXPOSURE BEFORE AUTH'}</p><p className="muted">{setup ? '7 vendor protocols · AES-256-GCM vault · SHA-256 hash-chained SQLite audit' : 'Site names, camera labels, and RBAC rights load strictly after Argon2id sign-in'}</p></div><span className="status-pill neutral">Zero Cloud</span></footer>
      </section>
    </main>
    <StatusBar status={health ? 'Ready' : 'Connecting…'} version={health?.version} />
  </div>;
}
