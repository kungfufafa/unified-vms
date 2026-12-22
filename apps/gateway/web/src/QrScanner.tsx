import { useEffect, useRef, useState, type FormEvent } from 'react';
import { brands } from './api';
import { Icon } from './Chrome';
import { labelMessages, readLabel, validSerial, type Label, type LabelBrand, type LabelOutcome } from './labelQr';
import { decodeQrCodes, luminance } from './qrDecoder';

type Detector = { detect(source: HTMLCanvasElement): Promise<{ rawValue: string }[]> };
type DetectorClass = { new (options: { formats: string[] }): Detector; getSupportedFormats?: () => Promise<string[]> };

// The browser's own QR reader where there is one (Chrome on Android, for example).
async function nativeDetector(): Promise<Detector | null> {
  const Native = (window as unknown as { BarcodeDetector?: DetectorClass }).BarcodeDetector;
  if (!Native) return null;
  try {
    const formats = await Native.getSupportedFormats?.();
    return formats && !formats.includes('qr_code') ? null : new Native({ formats: ['qr_code'] });
  } catch { return null; }
}

async function readCanvas(canvas: HTMLCanvasElement, detector: Detector | null): Promise<string[]> {
  if (detector) {
    try {
      const codes = await detector.detect(canvas);
      if (codes.length) return codes.map(code => code.rawValue);
    } catch { /* The local decoder below still runs. */ }
  }
  const context = canvas.getContext('2d', { willReadFrequently: true });
  if (!context || !canvas.width || !canvas.height) return [];
  const { data, width, height } = context.getImageData(0, 0, canvas.width, canvas.height);
  return decodeQrCodes(luminance(data, width, height));
}

function draw(canvas: HTMLCanvasElement, source: CanvasImageSource, width: number, height: number, side: number) {
  const scale = Math.min(1, side / Math.max(width, height));
  canvas.width = Math.max(1, Math.round(width * scale));
  canvas.height = Math.max(1, Math.round(height * scale));
  canvas.getContext('2d', { willReadFrequently: true })?.drawImage(source, 0, 0, canvas.width, canvas.height);
}

const loadImage = (url: string) => new Promise<HTMLImageElement>((resolve, reject) => {
  const image = new Image();
  image.onload = () => resolve(image);
  image.onerror = reject;
  image.src = url;
});

/** QR texts in a label photo, read on this device. The photo never leaves the page. */
async function readPhoto(file: File, detector: Detector | null): Promise<string[] | 'unreadable' | 'tooLarge'> {
  if (file.size > 64 * 1024 * 1024) return 'tooLarge';
  let source: ImageBitmap | HTMLImageElement;
  try { source = await createImageBitmap(file); }
  catch {
    // Some Safari formats decode only through an <img>.
    const url = URL.createObjectURL(file);
    try { source = await loadImage(url); } catch { return 'unreadable'; } finally { URL.revokeObjectURL(url); }
  }
  const width = 'naturalWidth' in source ? source.naturalWidth : source.width;
  const height = 'naturalHeight' in source ? source.naturalHeight : source.height;
  const canvas = document.createElement('canvas');
  try {
    if (!width || !height) return 'unreadable';
    if (width * height > 64_000_000) return 'tooLarge';
    // Full detail first; a smaller copy then smooths out blur and sensor noise.
    for (const side of Math.max(width, height) > 1000 ? [2400, 1000] : [2400]) {
      draw(canvas, source, width, height, side);
      const texts = await readCanvas(canvas, detector);
      if (texts.length) return texts;
    }
    return [];
  } finally {
    if ('close' in source) source.close();
    canvas.width = 0; canvas.height = 0;
  }
}

/** Reads a device label by camera, photo or typing, for `brand`. */
export function QrScanner({ brand, onFound, manual }: { brand: LabelBrand; manual?: boolean; onFound: (label: Label, brand: LabelBrand) => void }) {
  const [camera, setCamera] = useState<'off' | 'starting' | 'on'>('off');
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState('');
  const [hint, setHint] = useState('');
  const [others, setOthers] = useState<{ brand: LabelBrand; label: Label }[]>([]);
  const [typed, setTyped] = useState('');
  const video = useRef<HTMLVideoElement>(null);
  const stream = useRef<MediaStream | null>(null);
  const timer = useRef<number | undefined>(undefined);
  const detector = useRef<Promise<Detector | null> | null>(null);
  const attempt = useRef(0);
  const photoInput = useRef<HTMLInputElement>(null);
  const getDetector = () => (detector.current ??= nativeDetector());

  function stop() {
    attempt.current += 1;
    window.clearTimeout(timer.current);
    stream.current?.getTracks().forEach(track => track.stop());
    stream.current = null;
    if (video.current) video.current.srcObject = null;
    setCamera('off');
    setBusy(false);
    setOthers([]);
  }

  // Camera permission, playback and label decoding can finish after a stop or restart.
  function begin() {
    stop();
    setHint('');
    setProblem('');
    const id = attempt.current;
    return () => attempt.current === id;
  }
  useEffect(() => stop, []);
  useEffect(() => {
    if (camera === 'off') return;
    const hidden = () => { if (document.visibilityState === 'hidden') stop(); };
    document.addEventListener('visibilitychange', hidden);
    window.addEventListener('pagehide', stop);
    hidden();
    return () => {
      document.removeEventListener('visibilitychange', hidden);
      window.removeEventListener('pagehide', stop);
    };
  }, [camera]);

  /** True once a serial was accepted. */
  function settle(outcome: LabelOutcome, live: boolean): boolean {
    setOthers([]);
    if (outcome.kind === 'found') {
      stop();
      onFound(outcome.label, brand);
      return true;
    }
    const message = outcome.kind === 'multiple'
      ? live ? 'More than one serial number is in view. Point the camera at one label.' : labelMessages.multiple
      : outcome.kind === 'other-brand'
        ? `This QR code is a ${outcome.matches.map(match => brands[match.brand]).join(' or ')} label, not ${brands[brand]}.`
        : live ? `This QR code has no ${brands[brand]} serial number. Point the camera at the device label.` : labelMessages.none;
    if (outcome.kind === 'other-brand') setOthers(outcome.matches);
    if (live) setHint(message); else setProblem(message);
    return false;
  }

  async function startCamera() {
    const current = begin();
    if (!window.isSecureContext || !navigator.mediaDevices?.getUserMedia) {
      setProblem(window.isSecureContext
        ? 'This browser can’t use the camera. Choose a photo or type the serial number instead.'
        : 'Scanning with the camera needs a secure (HTTPS) connection to the gateway. Choose a photo or type the serial number instead.');
      return;
    }
    const failed = (error: unknown) => {
      if (!current()) return;
      const name = !stream.current && error instanceof DOMException ? error.name : '';
      stop();
      setProblem(name === 'NotAllowedError' || name === 'SecurityError'
        ? 'Camera access is blocked for this site. Choose a photo or type the serial number instead.'
        : name === 'NotFoundError' || name === 'OverconstrainedError'
          ? 'No camera was found. Choose a photo or type the serial number instead.'
          : 'The camera is unavailable. Choose a photo or type the serial number instead.');
    };
    setCamera('starting');
    try {
      const media = await navigator.mediaDevices.getUserMedia({ video: { facingMode: { ideal: 'environment' } }, audio: false });
      if (!current()) { media.getTracks().forEach(track => track.stop()); return; }
      stream.current = media;
      const element = video.current;
      if (!element) { stop(); return; }
      media.getVideoTracks().forEach(track => track.addEventListener('ended', failed, { once: true }));
      element.srcObject = media;
      await element.play();
      if (!current()) return;
      setCamera('on');
      const canvas = document.createElement('canvas');
      const scanFrame = async () => {
        if (!current()) return;
        if (element.readyState >= 2 && element.videoWidth) {
          draw(canvas, element, element.videoWidth, element.videoHeight, 1280);
          const texts = await readCanvas(canvas, await getDetector());
          if (!current()) return;
          const outcome = texts.length ? await readLabel(texts, brand) : null;
          if (!current() || (outcome && settle(outcome, true))) return;
        }
        timer.current = window.setTimeout(() => void scanFrame().catch(failed), 250);
      };
      await scanFrame();
    } catch (error) {
      failed(error);
    }
  }

  async function choosePhoto(file: File | undefined) {
    if (!file) return;
    const current = begin();
    if (photoInput.current) photoInput.current.value = '';
    setBusy(true);
    try {
      const texts = await readPhoto(file, await getDetector());
      if (!current()) return;
      const outcome = typeof texts === 'string' ? texts : await readLabel(texts, brand);
      if (!current()) return;
      if (typeof outcome === 'string') setProblem(labelMessages[outcome]);
      else settle(outcome, false);
    } catch {
      if (current()) setProblem(labelMessages.unreadable);
    } finally {
      if (current()) setBusy(false);
    }
  }

  function submitTyped(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const serial = typed.trim().toUpperCase();
    if (!validSerial(serial)) { setProblem('Enter the serial number from the device label (up to 50 letters, digits or hyphens).'); return; }
    stop();
    setTyped('');
    onFound({ serial }, brand);
  }

  return <section className={manual ? "scanner manual" : "scanner"} aria-label="Read the device label">
    <div className="scanner-stage" hidden={camera === 'off'}>
      <video ref={video} playsInline muted aria-label="Camera view of the device label" />
      <p className="scanner-status" role="status">{camera === 'starting' ? 'Starting the camera…' : hint || 'Hold the label’s QR code inside the frame.'}</p>
    </div>
    <div className="actions scanner-actions">
      {camera === 'off'
        ? <button type="button" className="primary" onClick={() => void startCamera()}><Icon name="camera" />Scan with camera</button>
        : <button type="button" onClick={stop}><Icon name="x" />Stop camera</button>}
      <button type="button" disabled={busy} onClick={() => photoInput.current?.click()}><Icon name="folder-open" />{busy ? 'Reading photo…' : 'Choose a photo'}</button>
      <input ref={photoInput} type="file" accept="image/*" hidden onChange={event => void choosePhoto(event.target.files?.[0])} />
    </div>
    <p className="muted">The photo and camera view are read on this device and never uploaded.</p>
    {problem && <p className="error" role="alert">{problem}</p>}
    {others.length > 0 && <div className="actions">{others.map(match =>
      <button type="button" key={match.brand} onClick={() => { stop(); onFound(match.label, match.brand); }}>Use as {brands[match.brand]} label</button>)}</div>}
    <form className="serial-entry" onSubmit={submitTyped}>
      <label>{manual ? "Serial number (SN)" : "Or type the serial number (SN)"}
        <input value={typed} onChange={event => {
          if (busy || camera !== 'off' || others.length) stop();
          setProblem('');
          setTyped(event.target.value);
        }} autoComplete="off" autoCapitalize="characters" spellCheck={false}
          maxLength={50} placeholder="Printed after SN on the label" />
      </label>
      <button type="submit" disabled={!typed.trim()}>Use this serial number</button>
    </form>
  </section>;
}
