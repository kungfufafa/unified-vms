import { useEffect, useRef, useState, type FormEvent } from 'react';
import { api, cameraPath, downloadPath, message, type Channel, type Quality } from './api';
import { TalkButton } from './Talk';

type Span = { range: { start: string; end: string }; kind: string };
type Clip = { filename: string; sha256: string; bytes: number; download_url: string };
type ExportFile = Omit<Clip, 'filename' | 'sha256'> & { name: string; modified_at: string };
type Alarm = { channel_id: string; device_id: string; kind: string; received_at: string };
type Alarms = { supported_devices: { id: string; name: string }[]; watching: boolean; events: Alarm[] };

const displayTime = (value: string) => new Date(value).toLocaleString();
const size = (bytes: number) => bytes >= 1048576 ? `${(bytes / 1048576).toFixed(1)} MB` : `${Math.ceil(bytes / 1024)} KB`;

function localInput(time: number) {
  const date = new Date(time);
  return new Date(time - date.getTimezoneOffset() * 60_000).toISOString().slice(0, 16);
}

function RecordingTools({ channel }: { channel: Channel }) {
  const [range] = useState(() => {
    const now = Date.now();
    return { start: localInput(now - 3_600_000), end: localInput(now) };
  });
  const [spans, setSpans] = useState<Span[] | null>(null);
  const [clip, setClip] = useState<Clip | null>(null);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState<'search' | 'export' | null>(null);
  const controller = useRef<AbortController | null>(null);
  useEffect(() => () => controller.current?.abort(), []);

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const exporting = (event.nativeEvent as SubmitEvent).submitter?.getAttribute('value') === 'export';
    const fields = new FormData(event.currentTarget);
    const start = new Date(String(fields.get('start')));
    const end = new Date(String(fields.get('end')));
    if (!(start < end)) { setError('The end time must follow the start time.'); return; }
    if (exporting && +end - +start > 3_600_000) { setError('Choose a clip of one hour or less.'); return; }
    controller.current?.abort();
    const task = new AbortController();
    controller.current = task;
    setError('');
    setBusy(exporting ? 'export' : 'search');
    const data = { start: start.toISOString(), end: end.toISOString() };
    try {
      if (exporting) {
        setClip(null);
        setClip(await api<Clip>(cameraPath(channel.id, 'exports'), { data, signal: task.signal }));
      } else {
        setSpans(null);
        setSpans(await api<Span[]>(cameraPath(channel.id, 'recordings') + '?' + new URLSearchParams(data), { signal: task.signal }));
      }
    } catch (err) { if (!task.signal.aborted) setError(message(err)); }
    finally { if (!task.signal.aborted) setBusy(null); }
  }

  return <section className="panel">
    <h2>Recordings</h2>
    <form onSubmit={submit}>
      <div className="form-row datetime-row">
        <label>From (local time)<input type="datetime-local" name="start" defaultValue={range.start} required /></label>
        <label>To (local time)<input type="datetime-local" name="end" defaultValue={range.end} required /></label>
      </div>
      <div className="actions">
        {channel.capabilities.recordings && <button type="submit" value="search" disabled={busy !== null}>{busy === 'search' ? 'Searching…' : 'Search'}</button>}
        {channel.capabilities.export && <button type="submit" value="export" disabled={busy !== null}>{busy === 'export' ? 'Exporting…' : 'Export MP4'}</button>}
      </div>
    </form>
    {error && <p className="error" role="alert">{error}</p>}
    {clip && <p role="status"><a className="button" href={downloadPath(clip.download_url)} download={clip.filename}>Download MP4 · {size(clip.bytes)}</a></p>}
    {spans && (spans.length ? <ul className="items">{spans.map(({ range: span, kind }, index) => <li key={`${span.start}:${index}`}>
      <span>{displayTime(span.start)} – {displayTime(span.end)}</span><small>{kind}</small>
    </li>)}</ul> : <p className="muted">No recordings in this time range.</p>)}
  </section>;
}

export function CameraTools({ channel, quality }: { channel: Channel; quality: Quality }) {
  const [error, setError] = useState('');
  const [moving, setMoving] = useState(false);
  const live = channel.enabled && channel.capabilities.live;
  async function nudge(direction: string) {
    setMoving(true);
    setError('');
    try { await api(cameraPath(channel.id, 'ptz'), { data: { direction, action: 'nudge' } }); }
    catch (err) { setError(message(err)); }
    finally { setMoving(false); }
  }
  return <div className="camera-tools">
    {live && <section className="panel">
      <h2>Camera controls</h2>
      <div className="actions">
        {channel.capabilities.snapshot && <a className="button" href={'/api' + cameraPath(channel.id, 'snapshot.jpg', quality)} download="unified-vms.jpg">Save snapshot</a>}
        {channel.capabilities.talk_supported && <TalkButton channelId={channel.id} />}
      </div>
      {channel.capabilities.ptz && <>
        <div className="dpad" aria-label="PTZ movement">
          {([['up', '↑'], ['left', '←'], ['right', '→'], ['down', '↓']] as const).map(([direction, icon]) =>
            <button key={direction} className={'dpad-' + direction} aria-label={'Move ' + direction} disabled={moving} onClick={() => void nudge(direction)}>{icon}</button>)}
        </div>
        <div className="actions"><button disabled={moving} onClick={() => void nudge('zoom_in')}>Zoom +</button><button disabled={moving} onClick={() => void nudge('zoom_out')}>Zoom −</button></div>
      </>}
      {error && <p className="error" role="alert">{error}</p>}
    </section>}
    {(channel.capabilities.recordings || channel.capabilities.export) && <RecordingTools channel={channel} />}
  </div>;
}

export function AlarmsPanel() {
  const [status, setStatus] = useState<Alarms | null>(null);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const action = useRef<AbortController | null>(null);
  const generation = useRef(0);
  useEffect(() => {
    const controller = new AbortController();
    let timer: number;
    async function poll() {
      const epoch = generation.current;
      try {
        const data = await api<Alarms>('/alarms', { signal: controller.signal });
        if (!controller.signal.aborted && !action.current && generation.current === epoch) {
          setStatus(data);
        }
      } catch (err) {
        if (!controller.signal.aborted && !action.current && generation.current === epoch) setError(message(err));
      }
      if (!controller.signal.aborted) timer = window.setTimeout(poll, 2500);
    }
    void poll();
    return () => { controller.abort(); window.clearTimeout(timer); action.current?.abort(); };
  }, []);
  async function toggle() {
    const controller = new AbortController();
    action.current = controller;
    generation.current++;
    setBusy(true);
    setError('');
    try { setStatus(await api<Alarms>('/alarms/watch', { data: { enabled: !status?.watching }, signal: controller.signal })); }
    catch (err) { if (!controller.signal.aborted) setError(message(err)); }
    finally { action.current = null; if (!controller.signal.aborted) setBusy(false); }
  }
  return <section className="panel">
    <header className="section-head"><h2>Live alarm events</h2>
      <button className="alert-toggle" aria-pressed={status?.watching ?? false} disabled={busy || !status || (!status.watching && !status.supported_devices.length)}
        onClick={() => void toggle()}>{status?.watching ? 'Stop watching' : 'Start watching'}</button>
    </header>
    {error && <p className="error" role="alert">{error}</p>}
    {status ? <>
      <p className={status.watching ? 'alarm-status watching' : 'alarm-status'}>{status.watching ? 'Watching' : 'Not watching'} · {status.supported_devices.length} supported devices</p>
      {!status.events.length && <p className="muted">No alarm events received.</p>}
      <ul className="items">{status.events.map((alarm, index) => <li key={`${alarm.channel_id}:${alarm.received_at}:${index}`}>
        <div><strong>{alarm.kind}</strong><small>{status.supported_devices.find(device => device.id === alarm.device_id)?.name ?? 'Camera'}</small></div>
        <time dateTime={alarm.received_at}>{displayTime(alarm.received_at)}</time>
      </li>)}</ul>
    </> : !error && <p className="muted">Loading alarms…</p>}
  </section>;
}

export function ExportsPanel() {
  const [files, setFiles] = useState<ExportFile[] | null>(null);
  const [error, setError] = useState('');
  const [revision, setRevision] = useState(0);
  useEffect(() => {
    const controller = new AbortController();
    api<ExportFile[]>('/exports', { signal: controller.signal }).then(result => {
      if (!controller.signal.aborted) { setFiles(result); setError(''); }
    }).catch(err => { if (!controller.signal.aborted) setError(message(err)); });
    return () => controller.abort();
  }, [revision]);
  return <section className="panel">
    <header className="section-head"><h2>Recent MP4 clips</h2><button onClick={() => setRevision(value => value + 1)}>Refresh</button></header>
    {error && <p className="error" role="alert">{error}</p>}
    {!files && !error && <p className="muted">Loading exports…</p>}
    {files?.length === 0 && <p className="muted">No exports yet. Open a camera with recordings to export a clip.</p>}
    <ul className="items">{files?.map(file => <li key={file.name}>
      <div><strong>{file.name}</strong><small>{displayTime(file.modified_at)} · {size(file.bytes)}</small></div>
      <a className="button" href={downloadPath(file.download_url)} download={file.name}>Download MP4</a>
    </li>)}</ul>
  </section>;
}
