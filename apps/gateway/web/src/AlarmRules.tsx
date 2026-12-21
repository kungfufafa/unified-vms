import { useEffect, useState, type FormEvent } from 'react';
import { api, message, type Channel, type Site } from './api';
import { clock, clockMinute } from './alarmUtils';

const weekdays = ['Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday', 'Sunday'];
type Rules = {
  schedule: { weekday: number; start_minute: number; end_minute: number }[];
  mutes: { from: string; until: string | null }[];
};
const inputTime = (value: string) => value.slice(0, 19);
const utcTime = (value: string) => new Date(value + 'Z').toISOString();

export function AlarmRules({ sites, channels }: { sites: Site[]; channels: Channel[] }) {
  const [site, setSite] = useState('');
  const [camera, setCamera] = useState('');
  const [rules, setRules] = useState<Rules>();
  const [error, setError] = useState('');
  const [saved, setSaved] = useState(false);
  const [busy, setBusy] = useState(false);
  const id = camera || site;
  const kind = camera ? 'channel' : 'site';
  useEffect(() => {
    setRules(undefined); setError(''); setSaved(false);
    if (!id) return;
    const controller = new AbortController();
    void api<Rules>('/alarms/notification-rules', { data: { target: { kind, id } }, signal: controller.signal })
      .then(result => { if (!controller.signal.aborted) setRules(result); })
      .catch(err => { if (!controller.signal.aborted) setError(message(err)); });
    return () => controller.abort();
  }, [kind, id]);
  function update(next: Rules) { setRules(next); setSaved(false); }
  async function save(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    setBusy(true); setError(''); setSaved(false);
    try {
      await api('/alarms/notification-rules', { method: 'PUT', data: { target: { kind, id }, rules } });
      setSaved(true);
    } catch (err) { setError(message(err)); }
    finally { setBusy(false); }
  }
  return <section className="panel">
    <h2>Alarm notification rules</h2>
    <p className="muted">Both site and camera schedules must allow delivery. Either mute suppresses alerts and Web Push, not history.</p>
    <div className="form-row">
      <label>Rules site<select value={site} disabled={busy} onChange={event => { setRules(undefined); setSite(event.target.value); setCamera(''); }}>
        <option value="">Select a site</option>{sites.map(item => <option key={item.id} value={item.id}>{item.name}</option>)}
      </select></label>
      <label>Rules camera<select value={camera} disabled={!site || busy} onChange={event => { setRules(undefined); setCamera(event.target.value); }}>
        <option value="">Whole site</option>{channels.filter(item => item.site_id === site).map(item =>
          <option key={item.id} value={item.id}>{item.name} · {item.device_name}</option>)}
      </select></label>
    </div>
    {error && <p className="error" role="alert">{error}</p>}
    {saved && <p role="status">Alarm notification rules saved.</p>}
    {id && !rules && !error && <p role="status">Loading notification rules…</p>}
    {rules && <form onSubmit={event => void save(event)}>
      <fieldset disabled={busy}>
        <legend>Weekly schedule ({sites.find(item => item.id === site)?.timezone})</legend>
        <p className="muted">No windows allows all hours. An end before the start continues overnight.</p>
        {rules.schedule.map((window, index) => {
          const change = (field: keyof typeof window, value: number) => update({ ...rules, schedule: rules.schedule.map((item, i) => i === index ? { ...item, [field]: value } : item) });
          return <div className="form-row" key={index}>
            <label>Weekday<select value={window.weekday} onChange={event => change('weekday', Number(event.target.value))}>
              {weekdays.map((day, index) => <option key={day} value={index}>{day}</option>)}
            </select></label>
            <label>Start<input type="time" required value={clock(window.start_minute)} onChange={event => change('start_minute', event.target.value ? clockMinute(event.target.value) : NaN)} /></label>
            <label>End<input type="time" required={window.end_minute !== 1440} value={window.end_minute === 1440 ? '' : clock(window.end_minute)} onChange={event => change('end_minute', event.target.value ? clockMinute(event.target.value) : NaN)} /></label>
            <label>End of day (24:00)<input type="checkbox" checked={window.end_minute === 1440} onChange={event => change('end_minute', event.target.checked ? 1440 : 1020)} /></label>
            <button type="button" onClick={() => update({ ...rules, schedule: rules.schedule.filter((_, i) => i !== index) })}>Remove window</button>
          </div>;
        })}
        <button type="button" disabled={rules.schedule.length >= 100} onClick={() => update({ ...rules, schedule: [...rules.schedule, { weekday: 0, start_minute: 540, end_minute: 1020 }] })}>Add window</button>
      </fieldset>
      <fieldset disabled={busy}>
        <legend>Mute intervals (UTC)</legend>
        <p className="muted">Leave the end blank to mute indefinitely.</p>
        {rules.mutes.map((mute, index) => {
          const change = (field: keyof typeof mute, value: string | null) => update({ ...rules, mutes: rules.mutes.map((item, i) => i === index ? { ...item, [field]: value } : item) });
          return <div className="form-row" key={index}>
            <label>Mute from<input type="datetime-local" required step="1" value={inputTime(mute.from)} onChange={event => change('from', event.target.value ? utcTime(event.target.value) : '')} /></label>
            <label>Mute until<input type="datetime-local" step="1" value={inputTime(mute.until ?? '')} onChange={event => change('until', event.target.value ? utcTime(event.target.value) : null)} /></label>
            <button type="button" onClick={() => update({ ...rules, mutes: rules.mutes.filter((_, i) => i !== index) })}>Remove mute</button>
          </div>;
        })}
        <button type="button" disabled={rules.mutes.length >= 100} onClick={() => update({ ...rules, mutes: [...rules.mutes, { from: new Date().toISOString(), until: null }] })}>Add mute</button>
      </fieldset>
      <button className="primary" disabled={busy}>Save rules</button>
    </form>}
  </section>;
}
