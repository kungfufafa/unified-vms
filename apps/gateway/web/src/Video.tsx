import { useEffect, useRef, useState } from 'react';
import { api, brands, cameraPath, request, type Channel, type Quality } from './api';
import { Icon } from './Chrome';
import {
  attachFmp4Stream,
  supportsFmp4,
  type StreamTransport,
  type TransportPreference,
} from './fmp4';

type StreamStatus = { label: string; problem: string | null };

const hasVideo = (channel: Channel) => channel.enabled && channel.capabilities.live;

function jpegFromPart(bytes: Uint8Array) {
  const headers = new TextDecoder().decode(bytes.subarray(0, 512));
  const separator = headers.indexOf('\r\n\r\n');
  const size = Number(headers.slice(0, separator).match(/Content-Length: (\d+)/i)?.[1]);
  const start = separator + 4;
  if (separator < 0 || !size || start + size > bytes.length) throw new Error('Invalid video frame.');
  return new Blob([bytes.slice(start, start + size)], { type: 'image/jpeg' });
}

function formatDuration(seconds: number) {
  if (!Number.isFinite(seconds) || seconds < 0) return '0:00';
  const total = Math.floor(seconds);
  const mins = Math.floor(total / 60);
  const secs = total % 60;
  return `${mins}:${secs.toString().padStart(2, '0')}`;
}

function CameraLabel({
  channel,
  state,
  problem,
  transport,
  badgeText,
}: {
  channel: Channel;
  state: string;
  /** Why the camera can't show video, when the gateway knows. */
  problem?: string | null;
  transport?: StreamTransport;
  badgeText?: string;
}) {
  return <div className="tile-label">
    <div className="video-badges">
      <span className={'video-status' + (state === 'Playing' ? ' playing' : '')}>{state}</span>
      {transport && (
        <span className={'transport-badge ' + transport}>
          {badgeText ?? (transport === 'fmp4' ? 'H.264' : 'MJPEG')}
        </span>
      )}
    </div>
    {problem && <p className="tile-problem">{problem[0].toUpperCase() + problem.slice(1)}</p>}
    <span className="tile-title">
      <strong>{channel.name}</strong>
      <small>{channel.device_name} · {brands[channel.brand]}</small>
    </span>
  </div>;
}

export function Wall({ channels, quality, columns, onFocus, onSelect, selected }: {
  channels: (Channel | null)[]; quality: Quality; columns: number; onFocus: (id: string) => void;
  onSelect?: (index: number) => void; selected?: number;
}) {
  const images = useRef(new Map<number, HTMLImageElement>());
  const [states, setStates] = useState<Record<string, StreamStatus>>({});

  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    const previews = channels.flatMap((channel, index) => {
      const image = images.current.get(index);
      return channel && hasVideo(channel) && image ? [{ channel, image, index }] : [];
    });
    const urls = new Map<number, string>();
    let timer: number;
    const state = (id: string, label: string, problem: string | null = null) => {
      if (!signal.aborted) setStates(previous => previous[id]?.label === label && previous[id].problem === problem
        ? previous : { ...previous, [id]: { label, problem } });
    };
    async function update({ channel, image, index }: typeof previews[number]) {
      const id = channel.id;
      try {
        const response = await request(cameraPath(id, 'stream.mjpeg', quality) + '&frames=1', { signal });
        const frame = jpegFromPart(new Uint8Array(await response.arrayBuffer()));
        if (signal.aborted) return;
        const url = URL.createObjectURL(frame);
        image.src = url;
        const previous = urls.get(index);
        if (previous) URL.revokeObjectURL(previous);
        urls.set(index, url);
        state(id, 'Playing');
      } catch {
        if (signal.aborted) return;
        try {
          const { label, problem } = await api<StreamStatus>(cameraPath(id, 'status', quality) + '&transport=mjpeg', { signal });
          state(id, problem ? 'Unavailable' : label === 'Playing' ? 'Waiting for video' : label, problem);
        } catch {
          state(id, 'Unavailable');
        }
      }
    }
    async function refresh() {
      let next = 0;
      await Promise.all(Array.from({ length: Math.min(4, previews.length) }, async () => {
        while (!signal.aborted && next < previews.length) await update(previews[next++]);
      }));
      if (!signal.aborted && previews.length) timer = window.setTimeout(refresh, 700);
    }
    void refresh();
    return () => {
      controller.abort();
      window.clearTimeout(timer);
      for (const { image } of previews) image.removeAttribute('src');
      for (const url of urls.values()) URL.revokeObjectURL(url);
    };
  }, [channels, quality]);

  return <div className={`wall wall-${columns}`}>
    {Array.from({ length: columns * columns }, (_, index) => {
      const channel = channels[index];
      if (!channel) {
        const empty = <><Icon name="video" /><span>Select a camera from the drawer</span></>;
        return onSelect ? <button type="button" className="tile empty-tile" key={index} aria-pressed={selected === index} aria-label={`Select empty tile ${index + 1}`} onClick={() => onSelect(index)}>{empty}</button>
          : <div className="tile empty-tile" key={index}>{empty}</div>;
      }
      return <button type="button" className="tile" key={index} aria-pressed={onSelect ? selected === index : undefined}
        aria-label={`${onSelect ? 'Select tile for' : 'Open'} ${channel.name}`} onClick={() => onSelect ? onSelect(index) : onFocus(channel.id)}>
        <img alt="" ref={image => {
          if (image) images.current.set(index, image);
          else images.current.delete(index);
        }} />
        <CameraLabel channel={channel} state={!channel.enabled ? 'Disabled' : !hasVideo(channel) ? 'Unavailable' : states[channel.id]?.label ?? 'Connecting'}
          problem={hasVideo(channel) ? states[channel.id]?.problem : null} />
      </button>;
    })}
  </div>;
}

export function FocusVideo({
  channel,
  quality,
  mode = 'auto',
  onTransport,
}: {
  channel: Channel;
  quality: Quality;
  mode?: TransportPreference;
  onTransport?: (transport: StreamTransport) => void;
}) {
  const video = useRef<HTMLVideoElement>(null);
  const image = useRef<HTMLImageElement>(null);
  const wantFmp4 = mode !== 'mjpeg' && supportsFmp4();
  const [transport, setTransport] = useState<StreamTransport>(wantFmp4 ? 'fmp4' : 'mjpeg');
  const [label, setLabel] = useState('Connecting');
  const [fallbackNote, setFallbackNote] = useState('');
  const [problem, setProblem] = useState<string | null>(null);

  useEffect(() => {
    const next: StreamTransport = mode !== 'mjpeg' && supportsFmp4() ? 'fmp4' : 'mjpeg';
    setTransport(next);
    setFallbackNote('');
    setProblem(null);
  }, [channel.id, quality, mode]);

  useEffect(() => {
    onTransport?.(transport);
  }, [transport, onTransport]);

  // Primary path: H.264/fMP4 passthrough via MediaSource Extensions.
  useEffect(() => {
    if (transport !== 'fmp4' || !hasVideo(channel)) return;
    const element = video.current;
    if (!element) return;

    let cancelled = false;
    let attempt = 0;
    let retryTimer: number | undefined;
    let currentController: AbortController | null = null;

    const start = () => {
      if (cancelled) return;
      currentController?.abort();
      const controller = new AbortController();
      currentController = controller;
      setLabel(attempt === 0 ? 'Connecting' : 'Reconnecting');

      const url = '/api' + cameraPath(channel.id, 'stream.mp4', quality) + `&t=${Date.now()}`;
      void attachFmp4Stream(element, url, {
        signal: controller.signal,
        live: true,
        onPlaying: () => {
          if (cancelled) return;
          attempt = 0;
          setLabel('Playing');
          setProblem(null);
        },
        onBlocked: () => {
          if (!cancelled) setLabel('Paused · tap to play');
        },
        onFallback: reason => {
          if (cancelled) return;
          setFallbackNote(reason);
          setTransport('mjpeg');
        },
        onError: () => {
          if (cancelled) return;
          attempt++;
          if (attempt >= 2) {
            setFallbackNote('Switched to MJPEG fallback.');
            setTransport('mjpeg');
          } else {
            setLabel('Reconnecting');
            retryTimer = window.setTimeout(start, 1800);
          }
        },
      });
    };

    start();

    return () => {
      cancelled = true;
      window.clearTimeout(retryTimer);
      currentController?.abort();
    };
  }, [channel, quality, transport]);

  // Fallback path: existing MJPEG stream.
  useEffect(() => {
    if (transport !== 'mjpeg' || !hasVideo(channel)) return;
    const element = image.current;
    if (!element) return;
    const controller = new AbortController();
    let retry: number | undefined;
    let poll: number | undefined;
    const open = () => {
      retry = undefined;
      element.src = '/api' + cameraPath(channel.id, 'stream.mjpeg', quality) + `&retry=${Date.now()}`;
    };
    async function reconnect() {
      if (retry === undefined && !controller.signal.aborted) {
        retry = window.setTimeout(open, 2000);
        await updateStatus();
      }
    }
    async function updateStatus() {
      try {
        const data = await api<StreamStatus>(cameraPath(channel.id, 'status', quality) + '&transport=mjpeg', { signal: controller.signal });
        if (controller.signal.aborted) return;
        setProblem(data.problem);
        setLabel(data.problem ? 'Unavailable' : data.label === 'Playing' && retry !== undefined ? 'Reconnecting' : data.label);
      } catch {
        if (!controller.signal.aborted) setLabel('Unavailable');
      }
    }
    async function status() {
      await updateStatus();
      if (!controller.signal.aborted) poll = window.setTimeout(status, 2500);
    }
    element.addEventListener('error', reconnect);
    setLabel('Connecting');
    open();
    poll = window.setTimeout(status, 1000);
    return () => {
      controller.abort();
      window.clearTimeout(poll);
      window.clearTimeout(retry);
      element.removeEventListener('error', reconnect);
      element.removeAttribute('src');
    };
  }, [channel, quality, transport]);

  const effectiveState = !channel.enabled ? 'Disabled' : !hasVideo(channel) ? 'Unavailable' : label;

  return <div className="tile focus-video">
    {transport === 'fmp4'
      ? <video ref={video} autoPlay muted playsInline onClick={() => { if (video.current?.paused) void video.current.play().catch(() => undefined); }} />
      : <img alt="" ref={image} />}
    <CameraLabel
      channel={channel}
      state={effectiveState}
      problem={hasVideo(channel) ? problem : null}
      transport={hasVideo(channel) ? transport : undefined}
      badgeText={transport === 'fmp4' ? 'H.264' : fallbackNote ? 'MJPEG fallback' : 'MJPEG'}
    />
  </div>;
}

export function PlaybackVideo({
  channel,
  range,
  mode = 'auto',
  onClose,
}: {
  channel: Channel;
  range: { start: string; end: string };
  mode?: TransportPreference;
  onClose: () => void;
}) {
  const container = useRef<HTMLDivElement>(null);
  const video = useRef<HTMLVideoElement>(null);
  const image = useRef<HTMLImageElement>(null);
  const wantFmp4 = mode !== 'mjpeg' && supportsFmp4();
  const [transport, setTransport] = useState<StreamTransport>(wantFmp4 ? 'fmp4' : 'mjpeg');
  const [label, setLabel] = useState('Connecting');
  const [paused, setPaused] = useState(false);
  const [speed, setSpeed] = useState(1);
  const [elapsed, setElapsed] = useState(0);

  const query = new URLSearchParams({ start: range.start, end: range.end }).toString();
  const rangeMs = new Date(range.end).getTime() - new Date(range.start).getTime();
  const firstHourOnly = rangeMs > 3_600_000;
  const clipSeconds = Math.min(rangeMs, 3_600_000) / 1000;

  useEffect(() => {
    setTransport(mode !== 'mjpeg' && supportsFmp4() ? 'fmp4' : 'mjpeg');
    setPaused(false);
    setSpeed(1);
    setElapsed(0);
  }, [channel.id, range.start, range.end, mode]);

  useEffect(() => {
    if (transport !== 'fmp4') return;
    const element = video.current;
    if (!element) return;
    const controller = new AbortController();
    setLabel('Loading clip');

    const url = '/api' + cameraPath(channel.id, 'playback.mp4') + '?' + query;
    void attachFmp4Stream(element, url, {
      signal: controller.signal,
      live: false,
      onPlaying: () => {
        if (!controller.signal.aborted) setLabel('Playing');
      },
      onBlocked: () => {
        if (controller.signal.aborted) return;
        setPaused(true);
        setLabel('Paused · tap Play');
      },
      onEnded: () => {
        if (controller.signal.aborted) return;
        // Footage that stops well short of the range means the recorder ended the replay early.
        const complete = element.currentTime >= clipSeconds - 3;
        setLabel(!complete ? 'Recording ended early' : firstHourOnly ? 'End of first hour' : 'End of clip');
      },
      onFallback: () => {
        if (!controller.signal.aborted) setTransport('mjpeg');
      },
      onError: () => {
        if (!controller.signal.aborted) setTransport('mjpeg');
      },
    });

    const onTime = () => setElapsed(element.currentTime);
    const onPlay = () => setPaused(false);
    const onPause = () => {
      setPaused(true);
      if (!element.ended) setLabel('Paused');
    };
    const onWaiting = () => {
      if (!element.paused) setLabel('Buffering');
    };
    element.addEventListener('timeupdate', onTime);
    element.addEventListener('play', onPlay);
    element.addEventListener('pause', onPause);
    element.addEventListener('waiting', onWaiting);

    return () => {
      controller.abort();
      element.removeEventListener('timeupdate', onTime);
      element.removeEventListener('play', onPlay);
      element.removeEventListener('pause', onPause);
      element.removeEventListener('waiting', onWaiting);
    };
  }, [channel.id, query, transport, clipSeconds, firstHourOnly]);

  useEffect(() => {
    if (transport !== 'mjpeg') return;
    const element = image.current;
    if (!element) return;
    setLabel('Playing');
    element.src = '/api' + cameraPath(channel.id, 'playback.mjpeg') + '?' + query;
    const onError = () => setLabel('Playback ended');
    element.addEventListener('error', onError);
    return () => {
      element.removeEventListener('error', onError);
      element.removeAttribute('src');
    };
  }, [channel.id, query, transport]);

  const togglePlay = () => {
    const el = video.current;
    if (!el) return;
    if (el.paused) void el.play().catch(() => undefined);
    else el.pause();
  };

  const seekBy = (delta: number) => {
    const el = video.current;
    if (!el || el.buffered.length === 0) return;
    const min = el.buffered.start(0);
    const max = el.buffered.end(el.buffered.length - 1);
    let target = Math.min(max, Math.max(min, el.currentTime + delta));
    // Snap into the nearest buffered range if a real recorder had a recording gap.
    let inRange = false;
    let nearest = target;
    let bestDist = Infinity;
    for (let i = 0; i < el.buffered.length; i++) {
      const start = el.buffered.start(i);
      const end = el.buffered.end(i);
      if (target >= start && target <= end) {
        inRange = true;
        break;
      }
      const edge = target < start ? start : end;
      const dist = Math.abs(target - edge);
      if (dist < bestDist) {
        bestDist = dist;
        nearest = edge;
      }
    }
    el.currentTime = inRange ? target : nearest;
  };

  const changeSpeed = (next: number) => {
    setSpeed(next);
    if (video.current) video.current.playbackRate = next;
  };

  const toggleFullscreen = () => {
    const target = container.current;
    if (!target) return;
    if (document.fullscreenElement) {
      void document.exitFullscreen().catch(() => undefined);
    } else if (target.requestFullscreen) {
      void target.requestFullscreen().catch(() => undefined);
    } else {
      (video.current as (HTMLVideoElement & { webkitEnterFullscreen?: () => void }) | null)?.webkitEnterFullscreen?.();
    }
  };

  return <div className="playback-shell" ref={container}>
    <div className="tile focus-video">
      {transport === 'fmp4'
        ? <video ref={video} autoPlay muted playsInline />
        : <img alt="" ref={image} />}
      <CameraLabel
        channel={channel}
        state={label}
        transport={transport}
        badgeText={transport === 'fmp4' ? 'Playback · H.264' : 'Playback · MJPEG'}
      />
    </div>
    <div className="playback-controls" role="region" aria-label="Playback controls">
      <button type="button" className="primary" onClick={onClose}>Live</button>
      {transport === 'fmp4' && <>
        <button type="button" onClick={togglePlay}>{paused ? 'Play' : 'Pause'}</button>
        <button type="button" aria-label="Rewind 10 seconds" onClick={() => seekBy(-10)}>−10s</button>
        <button type="button" aria-label="Forward 10 seconds" onClick={() => seekBy(10)}>+10s</button>
        <div className="segmented" aria-label="Playback speed">
          {[0.5, 1, 2].map(rate => (
            <button key={rate} type="button" aria-pressed={speed === rate} onClick={() => changeSpeed(rate)}>
              {rate}×
            </button>
          ))}
        </div>
        <span className="meta playback-time">{formatDuration(elapsed)} / {formatDuration(clipSeconds)}</span>
      </>}
      {firstHourOnly && <span className="meta">First hour only</span>}
      <button type="button" onClick={toggleFullscreen}>Fullscreen</button>
    </div>
  </div>;
}
