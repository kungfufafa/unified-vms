export type StreamTransport = 'fmp4' | 'mjpeg';
export type TransportPreference = 'auto' | 'mjpeg';

type MseCtor = typeof MediaSource;

function getMseConstructor(): { ctor: MseCtor; managed: boolean } | null {
  if (typeof window === 'undefined') return null;
  if (typeof window.MediaSource !== 'undefined') {
    return { ctor: window.MediaSource, managed: false };
  }
  const managed = (window as unknown as { ManagedMediaSource?: MseCtor }).ManagedMediaSource;
  if (typeof managed !== 'undefined') {
    return { ctor: managed, managed: true };
  }
  return null;
}

export function supportsFmp4(codec = 'avc1.42e01e'): boolean {
  const mse = getMseConstructor();
  if (!mse) return false;
  return mse.ctor.isTypeSupported(`video/mp4; codecs="${codec}"`);
}

export type Fmp4StreamOptions = {
  signal: AbortSignal;
  live: boolean;
  /** The video element started or resumed playing. */
  onPlaying?: (codec: string) => void;
  /** The browser refused to start playback (autoplay policy); a tap on Play starts it. */
  onBlocked?: () => void;
  /** The whole clip arrived; playback goes on until the buffered footage is played. */
  onReceived?: () => void;
  /** The video element played to the end of everything it received. */
  onEnded?: () => void;
  onFallback?: (reason: string) => void;
  onError?: (reason: string) => void;
};

export async function attachFmp4Stream(
  video: HTMLVideoElement,
  url: string,
  options: Fmp4StreamOptions,
): Promise<void> {
  const { signal, live, onPlaying, onBlocked, onReceived, onEnded, onFallback, onError } = options;
  const mse = getMseConstructor();
  if (!mse) {
    onFallback?.('Browser does not support MediaSource Extensions.');
    return;
  }

  let response: Response;
  try {
    response = await fetch(url, {
      cache: 'no-store',
      credentials: 'same-origin',
      signal,
    });
  } catch (err) {
    if (signal.aborted) return;
    onError?.(err instanceof Error ? err.message : 'Stream request failed.');
    return;
  }

  if (signal.aborted) return;

  if (!response.ok) {
    const detail = await response.json().catch(() => null);
    const reason = detail?.error || `Stream unavailable (${response.status}).`;
    if (response.status === 415) {
      onFallback?.(reason);
    } else {
      onError?.(reason);
    }
    return;
  }

  if (!response.body) {
    onFallback?.('Streaming response body is unavailable.');
    return;
  }

  const codec = response.headers.get('X-VMS-Codec')?.trim() || 'avc1.42e01e';
  const mime = `video/mp4; codecs="${codec}"`;
  if (!mse.ctor.isTypeSupported(mime)) {
    try {
      await response.body.cancel();
    } catch {
      // ignore
    }
    onFallback?.(`Unsupported H.264 codec (${codec}).`);
    return;
  }

  const mediaSource = new mse.ctor();
  if (mse.managed) {
    video.disableRemotePlayback = true;
  }
  const objectUrl = URL.createObjectURL(mediaSource);
  let cleaned = false;
  let reader: ReadableStreamDefaultReader<Uint8Array> | null = null;

  const handlePlaying = () => {
    if (!signal.aborted) onPlaying?.(codec);
  };
  const handleEnded = () => {
    if (!signal.aborted && !live) onEnded?.();
  };
  const handleMediaError = () => {
    if (signal.aborted || cleaned) return;
    const decode = video.error?.code === MediaError.MEDIA_ERR_DECODE
      || video.error?.code === MediaError.MEDIA_ERR_SRC_NOT_SUPPORTED;
    cleanup();
    if (decode) onFallback?.('This browser could not decode the H.264 stream.');
    else onError?.(video.error?.message || 'H.264 playback error.');
  };

  const cleanup = () => {
    if (cleaned) return;
    cleaned = true;
    video.removeEventListener('playing', handlePlaying);
    video.removeEventListener('ended', handleEnded);
    video.removeEventListener('error', handleMediaError);
    if (reader) {
      reader.cancel().catch(() => undefined);
      reader = null;
    }
    try {
      if (mediaSource.readyState === 'open') {
        mediaSource.endOfStream();
      }
    } catch {
      // ignore
    }
    video.pause();
    video.removeAttribute('src');
    video.load();
    URL.revokeObjectURL(objectUrl);
  };

  signal.addEventListener('abort', cleanup, { once: true });
  video.addEventListener('playing', handlePlaying);
  video.addEventListener('ended', handleEnded);
  video.addEventListener('error', handleMediaError);
  video.src = objectUrl;

  try {
    await new Promise<void>((resolve, reject) => {
      if (mediaSource.readyState === 'open') {
        resolve();
        return;
      }
      const onOpen = () => {
        signal.removeEventListener('abort', onAbort);
        resolve();
      };
      const onAbort = () => {
        mediaSource.removeEventListener('sourceopen', onOpen);
        reject(new DOMException('Aborted', 'AbortError'));
      };
      mediaSource.addEventListener('sourceopen', onOpen, { once: true });
      signal.addEventListener('abort', onAbort, { once: true });
    });

    if (signal.aborted || mediaSource.readyState !== 'open') {
      cleanup();
      return;
    }

    const sourceBuffer = mediaSource.addSourceBuffer(mime);
    sourceBuffer.mode = 'segments';

    const waitUpdateEnd = () =>
      new Promise<void>((resolve, reject) => {
        if (!sourceBuffer.updating) {
          resolve();
          return;
        }
        const onEnd = () => {
          sourceBuffer.removeEventListener('error', onBufErr);
          resolve();
        };
        const onBufErr = () => {
          sourceBuffer.removeEventListener('updateend', onEnd);
          reject(new Error('SourceBuffer error'));
        };
        sourceBuffer.addEventListener('updateend', onEnd, { once: true });
        sourceBuffer.addEventListener('error', onBufErr, { once: true });
      });

    const trimBuffer = async (aggressive: boolean) => {
      if (mediaSource.readyState !== 'open' || sourceBuffer.updating) return;
      if (sourceBuffer.buffered.length === 0) return;
      const start = sourceBuffer.buffered.start(0);
      const end = sourceBuffer.buffered.end(sourceBuffer.buffered.length - 1);
      const keepBehind = aggressive ? 2 : live ? 12 : 120;
      const targetEnd = Math.min(video.currentTime - keepBehind, end - 2);
      if (targetEnd > start + 0.5) {
        sourceBuffer.remove(start, targetEnd);
        await waitUpdateEnd();
      }
    };

    const appendChunk = async (chunk: Uint8Array) => {
      if (signal.aborted || mediaSource.readyState !== 'open') return;
      await waitUpdateEnd();
      try {
        sourceBuffer.appendBuffer(chunk as BufferSource);
        await waitUpdateEnd();
      } catch (err) {
        if (err instanceof DOMException && err.name === 'QuotaExceededError') {
          await trimBuffer(true);
          if (!signal.aborted && mediaSource.readyState === 'open') {
            sourceBuffer.appendBuffer(chunk as BufferSource);
            await waitUpdateEnd();
          }
        } else {
          throw err;
        }
      }
    };

    reader = response.body.getReader();
    let started = false;
    let chunkCount = 0;

    while (!signal.aborted) {
      const { value, done } = await reader.read();
      if (done) break;
      if (!value || value.byteLength === 0) continue;

      await appendChunk(value);
      chunkCount++;

      if (!started && sourceBuffer.buffered.length > 0) {
        started = true;
        if (live) {
          const end = sourceBuffer.buffered.end(sourceBuffer.buffered.length - 1);
          if (end > 0.5 && video.currentTime < end - 1.5) {
            video.currentTime = Math.max(0, end - 0.3);
          }
        }
        video.play().catch((err: unknown) => {
          if (!signal.aborted && err instanceof DOMException && err.name === 'NotAllowedError') onBlocked?.();
        });
      } else if (live && sourceBuffer.buffered.length > 0) {
        const end = sourceBuffer.buffered.end(sourceBuffer.buffered.length - 1);
        if (end - video.currentTime > 2.2) {
          video.currentTime = Math.max(0, end - 0.35);
        }
      }

      if (chunkCount % 12 === 0) {
        await trimBuffer(false);
      }
    }

    if (!signal.aborted) {
      await waitUpdateEnd();
      if (mediaSource.readyState === 'open') {
        try {
          mediaSource.endOfStream();
        } catch {
          // ignore
        }
      }
      if (live) {
        onError?.('Stream disconnected.');
      } else {
        onReceived?.();
      }
    }
  } catch (err) {
    if (!signal.aborted && !cleaned) {
      cleanup();
      onError?.(err instanceof Error ? err.message : 'H.264 playback error.');
    }
  }
}
