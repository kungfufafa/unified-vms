import { useEffect, useRef, useState } from 'react';
import { api, brands, cameraPath, request, type Channel, type Quality } from './api';
import { Icon } from './Chrome';

const hasVideo = (channel: Channel) => channel.enabled && channel.capabilities.live;

function jpegFromPart(bytes: Uint8Array) {
  const headers = new TextDecoder().decode(bytes.subarray(0, 512));
  const separator = headers.indexOf('\r\n\r\n');
  const size = Number(headers.slice(0, separator).match(/Content-Length: (\d+)/i)?.[1]);
  const start = separator + 4;
  if (separator < 0 || !size || start + size > bytes.length) throw new Error('Invalid video frame.');
  return new Blob([bytes.slice(start, start + size)], { type: 'image/jpeg' });
}

function CameraLabel({ channel, state }: { channel: Channel; state: string }) {
  return <div className="tile-label">
    <span className={'video-status' + (state === 'Playing' ? ' playing' : '')}>{state}</span>
    <span className="tile-title"><strong>{channel.name}</strong><small>{channel.device_name} · {brands[channel.brand]}</small></span>
  </div>;
}

export function Wall({ channels, quality, columns, onFocus }: {
  channels: Channel[]; quality: Quality; columns: number; onFocus: (id: string) => void;
}) {
  const images = useRef(new Map<string, HTMLImageElement>());
  const [states, setStates] = useState<Record<string, string>>({});

  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    const previews = channels.flatMap(channel => {
      const image = images.current.get(channel.id);
      return hasVideo(channel) && image ? [{ channel, image }] : [];
    });
    const urls = new Map<string, string>();
    let timer: number;
    const state = (id: string, label: string) => {
      if (!signal.aborted) setStates(previous => previous[id] === label ? previous : { ...previous, [id]: label });
    };
    async function update({ channel, image }: typeof previews[number]) {
      const id = channel.id;
      try {
        const response = await request(cameraPath(id, 'stream.mjpeg', quality) + '&frames=1', { signal });
        const frame = jpegFromPart(new Uint8Array(await response.arrayBuffer()));
        if (signal.aborted) return;
        const url = URL.createObjectURL(frame);
        image.src = url;
        const previous = urls.get(id);
        if (previous) URL.revokeObjectURL(previous);
        urls.set(id, url);
        state(id, 'Playing');
      } catch {
        if (signal.aborted) return;
        try {
          const { label } = await api<{ label: string }>(cameraPath(id, 'status', quality), { signal });
          state(id, label === 'Playing' ? 'Waiting for video' : label);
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
    {channels.map(channel => <button type="button" className="tile" key={channel.id}
      aria-label={`Open ${channel.name}`} onClick={() => onFocus(channel.id)}>
      <img alt="" ref={image => {
        if (image) images.current.set(channel.id, image);
        else images.current.delete(channel.id);
      }} />
      <CameraLabel channel={channel} state={!channel.enabled ? 'Disabled' : !hasVideo(channel) ? 'Unavailable' : states[channel.id] ?? 'Connecting'} />
    </button>)}
    {Array.from({ length: Math.max(0, columns * columns - channels.length) }, (_, index) => <div className="tile empty-tile" key={`empty-${index}`}><Icon name="video" /><span>Select a camera from the drawer</span></div>)}
  </div>;
}

export function FocusVideo({ channel, quality }: { channel: Channel; quality: Quality }) {
  const image = useRef<HTMLImageElement>(null);
  const [label, setLabel] = useState('Connecting');
  useEffect(() => {
    const element = image.current;
    if (!element || !hasVideo(channel)) return;
    const controller = new AbortController();
    let retry: number | undefined;
    let poll: number | undefined;
    const open = () => {
      retry = undefined;
      setLabel('Connecting');
      element.src = '/api' + cameraPath(channel.id, 'stream.mjpeg', quality) + `&retry=${Date.now()}`;
    };
    function reconnect() {
      if (retry === undefined && !controller.signal.aborted) {
        setLabel('Reconnecting');
        retry = window.setTimeout(open, 2000);
      }
    }
    async function status() {
      try {
        const data = await api<{ label: string }>(cameraPath(channel.id, 'status', quality), { signal: controller.signal });
        if (!controller.signal.aborted) setLabel(retry === undefined ? data.label : 'Reconnecting');
      } catch {
        if (!controller.signal.aborted) setLabel('Unavailable');
      }
      if (!controller.signal.aborted) poll = window.setTimeout(status, 2500);
    }
    element.addEventListener('error', reconnect);
    open();
    poll = window.setTimeout(status, 1000);
    return () => {
      controller.abort();
      window.clearTimeout(poll);
      window.clearTimeout(retry);
      element.removeEventListener('error', reconnect);
      element.removeAttribute('src');
    };
  }, [channel, quality]);
  return <div className="tile focus-video">
    <img alt="" ref={image} />
    <CameraLabel channel={channel} state={!channel.enabled ? 'Disabled' : !hasVideo(channel) ? 'Unavailable' : label} />
  </div>;
}
