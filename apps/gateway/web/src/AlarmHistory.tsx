import { useEffect, useState, type FormEvent } from 'react';
import { api, message, type Channel, type Site } from './api';
import { alarmFilter, alarmKinds, alarmPlayback, siteTime } from './alarmUtils';
import { AlarmRules } from './AlarmRules';
import type { PlaybackRange } from './Parity';

type Event = {
  id: string; channel_id: string; site_id: string; camera: string; device: string;
  kind: keyof typeof alarmKinds; severity: 'info' | 'high'; first_at: string;
  acknowledgment: { username: string; at: string } | null;
};
type Cursor = { first_at: string; id: string };
type Page = { events: Event[]; next: Cursor | null; unacknowledged: number };
type Filter = Partial<ReturnType<typeof alarmFilter>>;

export function AlarmHistory({ sites, channels, canManageDevices, open }: {
  sites: Site[]; channels: Channel[]; canManageDevices: boolean;
  open: (id: string, range?: PlaybackRange) => void;
}) {
  const [site, setSite] = useState('');
  const [camera, setCamera] = useState('');
  const [ack, setAck] = useState('');
  const [query, setQuery] = useState<{ filter: Filter; cursor?: Cursor }>({ filter: {} });
  const [page, setPage] = useState<Page>();
  const [pending, setPending] = useState('');
  const [busy, setBusy] = useState(true);
  const [error, setError] = useState('');
  useEffect(() => {
    const controller = new AbortController();
    void api<Page>('/alarms/history', { data: query, signal: controller.signal }).then(result => {
      if (controller.signal.aborted) return;
      setPage(previous => query.cursor && previous ? { ...result, events: [...previous.events, ...result.events] } : result);
    }).catch(err => { if (!controller.signal.aborted) setError(message(err)); })
      .finally(() => { if (!controller.signal.aborted) setBusy(false); });
    return () => controller.abort();
  }, [query]);

  function load(filter: Filter, cursor?: Cursor) {
    setBusy(true); setError('');
    if (!cursor) setPage(undefined);
    setQuery({ filter, cursor });
  }
  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    load(alarmFilter(new FormData(event.currentTarget)));
  }
  async function acknowledge(id: string) {
    setPending(id); setError('');
    try {
      await api('/alarms/acknowledge', { data: { id } });
      load(query.filter);
    } catch (err) { setError(message(err)); }
    finally { setPending(''); }
  }

  return <>
    <section className="panel">
      <header className="section-head"><h2>Alarm history</h2>
        {page && <button className="alarm-status" disabled={busy || !!pending} onClick={() => {
          setSite(query.filter.site_id ?? ''); setCamera(query.filter.channel_id ?? '');
          setAck('no'); load({ ...query.filter, acknowledged: false });
        }}>{page.unacknowledged} unacknowledged</button>}
      </header>
      <p className="muted">Saved recorder alarms, including muted alarms. Event times use the site time zone.</p>
      <form onSubmit={submit}>
        <div className="form-row">
          <label>Site<select name="site" value={site} onChange={event => { setSite(event.target.value); setCamera(''); }}>
            <option value="">All sites</option>{sites.map(item => <option key={item.id} value={item.id}>{item.name}</option>)}
          </select></label>
          <label>Camera<select name="camera" value={camera} onChange={event => setCamera(event.target.value)}>
            <option value="">All cameras</option>{channels.filter(item => !site || item.site_id === site).map(item =>
              <option key={item.id} value={item.id}>{item.name} · {item.device_name}</option>)}
          </select></label>
          <label>Kind<select name="kind"><option value="">All kinds</option>{Object.entries(alarmKinds).map(([key, label]) =>
            <option key={key} value={key}>{label}</option>)}</select></label>
          <label>Acknowledgment<select name="ack" value={ack} onChange={event => setAck(event.target.value)}>
            <option value="">Any</option><option value="no">Unacknowledged</option><option value="yes">Acknowledged</option>
          </select></label>
        </div>
        <div className="form-row">
          <label>From (UTC)<input type="datetime-local" name="from" /></label>
          <label>Until (UTC)<input type="datetime-local" name="to" /></label>
        </div>
        <div className="actions"><button className="primary" disabled={busy || !!pending}>Apply filters / Refresh</button></div>
      </form>
      {error && <p className="error" role="alert">{error}</p>}
      {busy && <p role="status">Loading alarm history…</p>}
      {page && !page.events.length && <p className="muted">No alarms match these filters.</p>}
      {!!page?.events.length && <ul className="items">{page.events.map(event => {
        const channel = channels.find(item => item.id === event.channel_id);
        const zone = sites.find(item => item.id === event.site_id)?.timezone;
        return <li key={event.id}><div><strong>{event.camera} · {alarmKinds[event.kind]}</strong>
          <small>{event.device} · <time dateTime={event.first_at}>{siteTime(event.first_at, zone)}</time> · {event.severity === 'high' ? 'High' : 'Info'}</small>
          {event.acknowledgment && <small>Acknowledged by {event.acknowledgment.username} · {siteTime(event.acknowledgment.at, zone)}</small>}
        </div><div className="actions">
          {channel?.capabilities.live && <button onClick={() => open(channel.id)}>View live</button>}
          {channel?.capabilities.live && channel.capabilities.recordings && <button onClick={() => open(channel.id, alarmPlayback(event.first_at))}>Play ±30s</button>}
          {!event.acknowledgment && <button disabled={busy || !!pending} onClick={() => void acknowledge(event.id)}>{pending === event.id ? 'Acknowledging…' : 'Acknowledge'}</button>}
        </div></li>;
      })}</ul>}
      {page?.next && <button disabled={busy || !!pending} onClick={() => load(query.filter, page.next!)}>Load older alarms</button>}
    </section>
    {canManageDevices && <AlarmRules sites={sites} channels={channels} />}
  </>;
}
