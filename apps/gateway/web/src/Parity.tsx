import { useEffect, useRef, useState, type FormEvent } from 'react';
import { api, cameraPath, downloadPath, message, type Channel, type Quality } from './api';
import { TalkButton } from './Talk';

export type PlaybackRange = { start: string; end: string };
type Span = { range: PlaybackRange; kind: string };
type Clip = { filename: string; sha256: string; bytes: number; download_url: string };
type ExportFile = Omit<Clip, 'filename' | 'sha256'> & { name: string; modified_at: string };

const displayTime = (value: string) => new Date(value).toLocaleString();
const size = (bytes: number) => bytes >= 1048576 ? `${(bytes / 1048576).toFixed(1)} MB` : `${Math.ceil(bytes / 1024)} KB`;

function localInput(time: number) {
  const date = new Date(time);
  return new Date(time - date.getTimezoneOffset() * 60_000).toISOString().slice(0, 16);
}

function inlinePreviewUrl(downloadUrl: string) {
  const safe = downloadPath(downloadUrl);
  return safe ? `${safe}?inline=1` : undefined;
}

function spanDuration(start: string, end: string) {
  const secs = Math.max(0, Math.round((new Date(end).getTime() - new Date(start).getTime()) / 1000));
  if (secs < 60) return `${secs}s`;
  const mins = Math.floor(secs / 60);
  if (mins < 60) return `${mins}m ${secs % 60}s`;
  return `${Math.floor(mins / 60)}h ${mins % 60}m`;
}

const canShare = typeof navigator !== 'undefined' && typeof navigator.share === 'function';
const canShareFiles = canShare && typeof navigator.canShare === 'function' && (() => {
  try {
    return navigator.canShare({ files: [new File([], 'clip.mp4', { type: 'video/mp4' })] });
  } catch {
    return false;
  }
})();
const LINK_NOTE = 'Recipients need a gateway account with export access to open this link.';

/** Shares the MP4 itself where the browser can, else a link that needs gateway access. */
function ShareButton({ url, name }: { url: string; name: string }) {
  const [file, setFile] = useState<File | null>(null);
  const [busy, setBusy] = useState(false);
  const safe = downloadPath(url);
  if (!canShare || !safe) return null;

  const shareFile = async (clip: File) => {
    try {
      await navigator.share({ files: [clip], title: name });
      setFile(null);
    } catch (err) {
      // The download outlasted the tap's permission to open the share sheet: keep the file for another tap.
      if (err instanceof DOMException && err.name === 'NotAllowedError') setFile(clip);
    }
  };
  const shareLink = () => navigator.share({ title: name, text: LINK_NOTE, url: new URL(safe, window.location.origin).toString() }).catch(() => undefined);
  const share = async () => {
    if (file) return shareFile(file);
    if (!canShareFiles) return shareLink();
    setBusy(true);
    try {
      const response = await fetch(safe, { credentials: 'same-origin' });
      if (!response.ok) throw new Error(`Download failed (${response.status}).`);
      const clip = new File([await response.blob()], name, { type: 'video/mp4' });
      if (navigator.canShare({ files: [clip] })) await shareFile(clip);
      else await shareLink();
    } catch {
      // The share sheet was dismissed or the download failed; Download MP4 still works.
    } finally {
      setBusy(false);
    }
  };
  return <button type="button" disabled={busy} title={canShareFiles ? 'Share the MP4 file' : LINK_NOTE} onClick={() => void share()}>
    {busy ? 'Preparing…' : file ? 'Share file' : canShareFiles ? 'Share' : 'Share link'}
  </button>;
}

const QUICK_RANGES: { label: string; ms: number | 'today' }[] = [
  { label: '15m', ms: 15 * 60_000 },
  { label: '1h', ms: 3_600_000 },
  { label: '6h', ms: 6 * 3_600_000 },
  { label: '24h', ms: 24 * 3_600_000 },
  { label: 'Today', ms: 'today' },
];

function RecordingTools({
  channel,
  onPlay,
  activePlayback,
}: {
  channel: Channel;
  onPlay?: (range: PlaybackRange) => void;
  activePlayback?: PlaybackRange | null;
}) {
  const [startValue, setStartValue] = useState(() => localInput(Date.now() - 3_600_000));
  const [endValue, setEndValue] = useState(() => localInput(Date.now()));
  const [spans, setSpans] = useState<Span[] | null>(null);
  const [clip, setClip] = useState<Clip | null>(null);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [busy, setBusy] = useState<'search' | 'export' | null>(null);
  const controller = useRef<AbortController | null>(null);
  useEffect(() => () => controller.current?.abort(), []);

  function applyQuickRange(ms: number | 'today') {
    const now = Date.now();
    const startMs = ms === 'today'
      ? new Date(new Date(now).setHours(0, 0, 0, 0)).getTime()
      : now - ms;
    setStartValue(localInput(startMs));
    setEndValue(localInput(now));
    setError('');
  }

  async function runExport(startIso: string, endIso: string, note = '') {
    const durationMs = new Date(endIso).getTime() - new Date(startIso).getTime();
    if (!(durationMs > 0)) { setError('The end time must follow the start time.'); return; }
    if (durationMs > 3_600_000) { setError('Choose a clip of one hour or less.'); return; }
    controller.current?.abort();
    const task = new AbortController();
    controller.current = task;
    setError('');
    setNotice(note);
    setBusy('export');
    setClip(null);
    try {
      setClip(await api<Clip>(cameraPath(channel.id, 'exports'), {
        data: { start: startIso, end: endIso },
        signal: task.signal,
      }));
    } catch (err) {
      if (!task.signal.aborted) setError(message(err));
    } finally {
      if (!task.signal.aborted) setBusy(null);
    }
  }

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const action = (event.nativeEvent as SubmitEvent).submitter?.getAttribute('value') ?? 'search';
    const start = new Date(startValue);
    const end = new Date(endValue);
    if (!(start < end)) { setError('The end time must follow the start time.'); return; }
    const data = { start: start.toISOString(), end: end.toISOString() };

    if (action === 'play') {
      setError('');
      onPlay?.(data);
      return;
    }

    if (action === 'export') {
      await runExport(data.start, data.end);
      return;
    }

    controller.current?.abort();
    const task = new AbortController();
    controller.current = task;
    setError('');
    setBusy('search');
    try {
      setSpans(null);
      setSpans(await api<Span[]>(cameraPath(channel.id, 'recordings') + '?' + new URLSearchParams(data), { signal: task.signal }));
    } catch (err) { if (!task.signal.aborted) setError(message(err)); }
    finally { if (!task.signal.aborted) setBusy(null); }
  }

  function exportSpan(span: PlaybackRange) {
    const startMs = new Date(span.start).getTime();
    const spanEndMs = new Date(span.end).getTime();
    const endMs = Math.min(spanEndMs, startMs + 3_600_000);
    const note = spanEndMs > endMs ? 'Exports are limited to one hour, so this clip covers the first hour of the recording.' : '';
    void runExport(new Date(startMs).toISOString(), new Date(endMs).toISOString(), note);
  }

  return <section className="panel">
    <h2>Recordings</h2>
    <div className="quick-ranges" role="group" aria-label="Quick time range">
      {QUICK_RANGES.map(preset => (
        <button key={preset.label} type="button" onClick={() => applyQuickRange(preset.ms)}>
          {preset.label}
        </button>
      ))}
    </div>
    <form onSubmit={submit}>
      <div className="form-row datetime-row">
        <label>From (local time)<input type="datetime-local" name="start" value={startValue} onChange={e => setStartValue(e.target.value)} required /></label>
        <label>To (local time)<input type="datetime-local" name="end" value={endValue} onChange={e => setEndValue(e.target.value)} required /></label>
      </div>
      <div className="actions">
        {channel.capabilities.recordings && <button type="submit" value="search" disabled={busy !== null}>{busy === 'search' ? 'Searching…' : 'Search'}</button>}
        {channel.capabilities.recordings && onPlay && <button type="submit" value="play" disabled={busy !== null}>Play range</button>}
        {channel.capabilities.export && <button type="submit" value="export" className="primary" disabled={busy !== null}>{busy === 'export' ? 'Exporting…' : 'Export MP4'}</button>}
      </div>
    </form>
    {error && <p className="error" role="alert">{error}</p>}
    {clip && <div className="export-card" role="status">
      <video className="export-preview" controls playsInline preload="metadata" src={inlinePreviewUrl(clip.download_url)} />
      <div className="export-actions">
        <a className="button primary" href={downloadPath(clip.download_url)} download={clip.filename}>Download MP4 · {size(clip.bytes)}</a>
        <ShareButton url={clip.download_url} name={clip.filename} />
      </div>
      {notice && <p className="meta">{notice}</p>}
      <small className="meta">SHA-256: {clip.sha256.slice(0, 16)}…</small>
    </div>}
    {spans && (spans.length ? <ul className="items span-list">{spans.map(({ range: span, kind }, index) => {
      const isPlaying = activePlayback?.start === span.start && activePlayback?.end === span.end;
      return <li key={`${span.start}:${index}`} className="span-item">
        <div className="span-meta">
          <strong>{displayTime(span.start)}</strong>
          <small>{spanDuration(span.start, span.end)} · {kind}</small>
        </div>
        <div className="actions">
          {onPlay && <button type="button" aria-pressed={isPlaying} onClick={() => onPlay(span)}>{isPlaying ? 'Playing' : 'Play'}</button>}
          {channel.capabilities.export && <button type="button" disabled={busy !== null} onClick={() => exportSpan(span)}>Export</button>}
        </div>
      </li>;
    })}</ul> : <p className="muted">No recordings in this time range.</p>)}
  </section>;
}

export function CameraTools({
  channel,
  quality,
  onPlay,
  activePlayback,
}: {
  channel: Channel;
  quality: Quality;
  onPlay?: (range: PlaybackRange) => void;
  activePlayback?: PlaybackRange | null;
}) {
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
    {(channel.capabilities.recordings || channel.capabilities.export) && (
      <RecordingTools channel={channel} onPlay={onPlay} activePlayback={activePlayback} />
    )}
  </div>;
}

export function ExportsPanel() {
  const [files, setFiles] = useState<ExportFile[] | null>(null);
  const [error, setError] = useState('');
  const [revision, setRevision] = useState(0);
  const [previewName, setPreviewName] = useState<string | null>(null);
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
    <ul className="items">{files?.map(file => {
      const open = previewName === file.name;
      return <li key={file.name} className="export-row">
        <div className="export-row-head">
          <div>
            <strong>{file.name}</strong>
            <small>{displayTime(file.modified_at)} · {size(file.bytes)}</small>
          </div>
          <div className="export-actions">
            <button type="button" aria-pressed={open} onClick={() => setPreviewName(open ? null : file.name)}>
              {open ? 'Hide preview' : 'Preview'}
            </button>
            <a className="button primary" href={downloadPath(file.download_url)} download={file.name}>Download MP4</a>
            <ShareButton url={file.download_url} name={file.name} />
          </div>
        </div>
        {open && <video className="export-preview" controls playsInline preload="metadata" src={inlinePreviewUrl(file.download_url)} />}
      </li>;
    })}</ul>
  </section>;
}
