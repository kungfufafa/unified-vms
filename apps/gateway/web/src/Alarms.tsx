import { useEffect, useRef, useState } from 'react';
import { api, message, type Channel } from './api';
import { Icon } from './Chrome';
import type { PlaybackRange } from './Parity';

type Alarm = { channel_id?: string; device_id: string; device_name?: string; kind: string; received_at: string };
type Row = Alarm & { last: string };
type Status = { supported_devices: { id: string; name: string; connected: boolean }[]; watching: boolean; events: Alarm[]; push_available: boolean; health_available: boolean };
type Toast = { row: Row; until: number };
const key = (alarm: Alarm) => `${alarm.channel_id ?? alarm.device_id}:${alarm.kind}:${alarm.received_at}`;
const sameKind = (a: Alarm, b: Alarm) => a.channel_id === b.channel_id && a.device_id === b.device_id && a.kind === b.kind;
const time = (alarm: Alarm) => new Date(alarm.received_at).toLocaleTimeString();

function rows(events: Alarm[]) {
  const result: Row[] = [];
  for (const event of [...events].reverse()) {
    const previous = event.channel_id && result.find(row => sameKind(row, event) && Date.parse(event.received_at) - Date.parse(row.last) <= 60_000);
    if (previous) previous.last = event.received_at;
    else result.unshift({ ...event, last: event.received_at });
  }
  return result;
}

const pushSupported = () => window.isSecureContext && 'serviceWorker' in navigator && 'PushManager' in window && 'Notification' in window;
let worker: Promise<ServiceWorkerRegistration> | undefined;
function register() {
  return worker ??= navigator.serviceWorker.register('/sw.js')
    .then(() => navigator.serviceWorker.ready)
    .catch(error => { worker = undefined; throw error; });
}

function decodeKey(value: string) {
  return Uint8Array.from(atob(value.replace(/-/g, '+').replace(/_/g, '/')), char => char.charCodeAt(0));
}

export function Alarms({ visible, channels, open }: {
  visible: boolean; channels: Channel[]; open: (id: string, preRoll?: PlaybackRange) => void;
}) {
  const [status, setStatus] = useState<Status>();
  const [toasts, setToasts] = useState<Toast[]>([]);
  const [error, setError] = useState('');
  const [pushError, setPushError] = useState('');
  const [enabled, setEnabled] = useState(false);
  const [busy, setBusy] = useState(false);
  const [pushBusy, setPushBusy] = useState(false);
  const mutation = useRef(0);
  const seen = useRef<Set<string> | undefined>(undefined);
  const supported = pushSupported();
  useEffect(() => {
    if (supported) void register().catch(error => setPushError(message(error)));
  }, [supported]);
  useEffect(() => {
    const controller = new AbortController();
    const signal = controller.signal;
    let timer: number;
    async function poll() {
      const epoch = mutation.current;
      try {
        const data = await api<Status>('/alarms', { signal });
        if (!signal.aborted && epoch === mutation.current && epoch % 2 === 0) {
          const grouped = rows(data.events);
          const arriving = grouped.filter(row => seen.current && !seen.current.has(key(row)) && (row.channel_id ? data.watching : data.health_available));
          seen.current = new Set(grouped.map(key));
          if (arriving.length) {
            const until = Date.now() + 12_000;
            setToasts(existing => [...arriving.map(row => ({ row, until })), ...existing.filter(({ row }) => !arriving.some(other => sameKind(row, other)))].slice(0, 3));
          }
          setStatus(data); setError('');
          if (!data.watching && !data.health_available) setEnabled(false);
        }
      } catch (err) {
        if (!signal.aborted && epoch === mutation.current) setError(message(err));
      }
      if (!signal.aborted) timer = window.setTimeout(poll, 2500);
    }
    void poll();
    return () => { controller.abort(); window.clearTimeout(timer); };
  }, []);
  useEffect(() => {
    if (!toasts.length) return;
    const timer = window.setTimeout(() => setToasts(items => items.filter(item => item.until > Date.now())), Math.max(0, Math.min(...toasts.map(item => item.until)) - Date.now()));
    return () => window.clearTimeout(timer);
  }, [toasts]);
  useEffect(() => {
    if (!supported || !status?.push_available || (!status.watching && !status.health_available) || pushBusy) return;
    const controller = new AbortController();
    void register().then(reg => reg.pushManager.getSubscription()).then(async subscription => {
      if (subscription && !controller.signal.aborted) {
        const result = await api<{ subscribed: boolean }>('/push/status', { data: { endpoint: subscription.endpoint }, signal: controller.signal });
        if (!controller.signal.aborted) setEnabled(result.subscribed);
      } else if (!controller.signal.aborted) setEnabled(false);
    }).catch(error => { if (!controller.signal.aborted) setPushError(message(error)); });
    return () => controller.abort();
  }, [supported, status, pushBusy]);

  async function toggleWatch() {
    mutation.current++; setBusy(true); setError('');
    try {
      const data = await api<Status>('/alarms/watch', { data: { enabled: !status?.watching } });
      setStatus(data);
      if (!data.watching) {
        if (!data.health_available) setEnabled(false);
        setToasts(items => items.filter(({ row }) => !row.channel_id));
      }
    } catch (err) { setError(message(err)); }
    finally { mutation.current++; setBusy(false); }
  }

  async function togglePush() {
    setPushBusy(true); setPushError('');
    try {
      if (!enabled && await Notification.requestPermission() !== 'granted') throw new Error('Allow notifications in your browser to enable Web Push.');
      const registration = await register();
      let subscription = await registration.pushManager.getSubscription();
      if (enabled) {
        if (subscription) {
          await api('/push/unsubscribe', { data: { endpoint: subscription.endpoint } });
          await subscription.unsubscribe();
        }
        setEnabled(false);
      } else {
        const { public_key } = await api<{ public_key: string }>('/push/vapid-public-key');
        const applicationServerKey = decodeKey(public_key);
        const existing = subscription?.options.applicationServerKey;
        if (subscription && (!existing || new Uint8Array(existing).some((byte, i) => byte !== applicationServerKey[i]) || existing.byteLength !== applicationServerKey.length)) {
          await subscription.unsubscribe();
          subscription = null;
        }
        subscription ??= await registration.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey });
        await api('/push/subscribe', { data: subscription.toJSON() });
        setEnabled(true);
      }
    } catch (err) { setPushError(message(err)); }
    finally { setPushBusy(false); }
  }

  function view(row: Row, playback = false) {
    if (!row.channel_id) return;
    setToasts(items => items.filter(item => playback ? !sameKind(item.row, row) : item.row.channel_id !== row.channel_id));
    if (!playback) return open(row.channel_id);
    const start = Date.parse(row.received_at) - 10_000;
    const end = Math.max(Date.parse(row.last) + 20_000, start + 30_000);
    open(row.channel_id, { start: new Date(start).toISOString(), end: new Date(end).toISOString() });
  }

  const channelFor = (alarm: Alarm) => channels.find(channel => channel.id === alarm.channel_id && channel.capabilities.live);
  const events = rows(status?.events ?? []).filter(row => !row.channel_id || channelFor(row));
  return <>
    {visible && <section className="panel">
      <header className="section-head"><h2>Live alarms</h2>
        <button className={status?.watching ? '' : 'primary'} disabled={busy || pushBusy || !status || (!status.watching && !status.supported_devices.length)} onClick={() => void toggleWatch()}>
          {status?.watching ? 'Stop watching' : 'Watch for alarms'}
        </button>
      </header>
      <p className="muted">{status?.watching ? `Watching ${status.supported_devices.length} ${status.supported_devices.length === 1 ? 'device' : 'devices'}. A new alarm pops up in the corner of this window` :
        'Get told the moment a Hikvision or Dahua device on the local network reports motion or an alarm'}</p>
      {status?.watching && <ul className="items" aria-label="Recorder status">{status.supported_devices.map(device => <li key={device.id}>
        <span>{device.name}</span><span className={device.connected ? 'alarm-status watching' : 'alarm-status'}>{device.connected ? 'Connected' : 'Not connected'}</span>
      </li>)}</ul>}
      {status?.health_available && <p className="muted">Device health monitoring is active. Offline and recovery alerts appear automatically.</p>}
      <div className="actions"><button role="switch" aria-checked={enabled} disabled={!supported || !status?.push_available || (!status.watching && !status.health_available) || busy || pushBusy} onClick={() => void togglePush()}>Push notifications</button></div>
      <p className="muted">{status?.push_available === false ? 'Web Push is unavailable on this gateway.' : supported ? status?.health_available ? 'Push notifications last until your session ends or you turn them off.' : 'Push notifications last until you stop watching or your session ends.' : 'Web Push requires a supported browser in a secure context.'}</p>
      {error && <p className="error" role="alert">{error}</p>}{pushError && <p className="error" role="alert">{pushError}</p>}
      {status?.watching && !events.length && <p className="muted">No alarm since watching started</p>}
      {events.length > 0 && <ul className="items alarm-rows">{events.map(row => {
        const channel = channelFor(row);
        if (!row.channel_id) return <li key={key(row)}><strong>{row.kind}</strong><time dateTime={row.received_at}>{time(row)}</time><span>{row.device_name}</span></li>;
        return <li key={key(row)}><button onClick={() => view(row)}><strong>{row.kind}</strong>
          <time dateTime={row.received_at}>{time(row)}</time><span>{channel?.name}<small>{channel?.device_name}</small></span><span>View live</span>
        </button></li>;
      })}</ul>}
    </section>}
    <div className="alarm-toasts" aria-live="polite">{toasts.map(({ row }) => {
      const channel = channelFor(row);
      return (!row.channel_id || channel) && <section className="panel alarm-toast" key={key(row)}>
        <header className="section-head"><Icon name="bell" /><strong>{row.kind} · {channel?.name ?? row.device_name}</strong>
          <time dateTime={row.received_at}>{time(row)}</time><button className="icon-button" aria-label="Dismiss alarm" onClick={() => setToasts(items => items.filter(item => !sameKind(item.row, row)))}><Icon name="x" /></button>
        </header>
        {channel && <><p className="muted">{channel.device_name}</p>
        <div className="actions"><button className="primary" onClick={() => view(row)}>View live</button>
          {channel.capabilities.recordings && <button onClick={() => view(row, true)}>Play 10s before</button>}</div></>}
      </section>;
    })}</div>
  </>;
}
