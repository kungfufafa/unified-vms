import { useEffect, useRef, useState } from 'react';
import { api, ApiError, cameraPath, message, request } from './api';
import { packetizer, type Codec } from './audio';

type Status = { active: boolean; channel_id: string | null; codec?: Codec | null };
type Run = {
  controller: AbortController;
  context?: AudioContext;
  mic?: MediaStream;
  processor?: ScriptProcessorNode;
  source?: MediaStreamAudioSourceNode;
  started?: Promise<unknown>;
  timer?: number;
};

let stopping: Promise<unknown> = Promise.resolve();

function release(run: Run, stopPath: string) {
  run.controller.abort();
  window.clearTimeout(run.timer);
  if (run.processor) {
    run.processor.onaudioprocess = null;
    run.processor.disconnect();
  }
  run.source?.disconnect();
  run.mic?.getTracks().forEach(track => track.stop());
  if (run.context) void run.context.close().catch(() => {});
  if (!run.started) return Promise.resolve();
  const previous = stopping;
  stopping = Promise.allSettled([previous, run.started]).then(() => request(stopPath, { method: 'POST', keepalive: true }, false));
  return stopping;
}

export function TalkButton({ channelId }: { channelId: string }) {
  const active = useRef<Run | null>(null);
  const [phase, setPhase] = useState<'idle' | 'starting' | 'talking' | 'stopping'>('idle');
  const [error, setError] = useState('');
  const stopPath = cameraPath(channelId, 'talk/stop');
  useEffect(() => {
    const close = () => {
      const run = active.current;
      if (!run) return;
      active.current = null;
      void release(run, stopPath).catch(() => {});
    };
    const pageHide = () => { close(); setPhase('idle'); };
    window.addEventListener('pagehide', pageHide);
    return () => { window.removeEventListener('pagehide', pageHide); close(); };
  }, [stopPath]);

  function finish(run: Run, reason = '') {
    if (active.current !== run) return;
    active.current = null;
    setPhase('stopping');
    if (reason) setError(reason);
    void release(run, stopPath).catch(err => {
      if (!reason) setError(message(err));
    }).finally(() => setPhase('idle'));
  }

  async function toggle() {
    if (active.current) { finish(active.current); return; }
    setError('');
    if (!navigator.mediaDevices?.getUserMedia || !window.AudioContext) {
      setError('Talk requires microphone access on HTTPS or localhost.');
      return;
    }
    const run: Run = { controller: new AbortController() };
    active.current = run;
    setPhase('starting');
    const { signal } = run.controller;
    try {
      const context = new AudioContext();
      run.context = context;
      const resumed = context.resume().then(() => null, err => err as Error);
      const mic = await navigator.mediaDevices.getUserMedia({ audio: { channelCount: 1 }, video: false });
      if (signal.aborted) { mic.getTracks().forEach(track => track.stop()); return; }
      run.mic = mic;
      const resumeError = await resumed;
      if (resumeError) throw resumeError;
      await stopping.catch(() => {});
      if (signal.aborted) return;
      run.started = api(cameraPath(channelId, 'talk/start'), { method: 'POST' });
      await run.started;
      if (signal.aborted) return;
      const audioPath = cameraPath(channelId, 'talk/audio');
      let sending = false;
      function startAudio(codec: Codec) {
        const input = context.createMediaStreamSource(mic);
        const processor = context.createScriptProcessor(1024, 1, 1);
        run.source = input;
        run.processor = processor;
        const push = packetizer(context.sampleRate, codec, packet => {
          if (sending || signal.aborted) return;
          sending = true;
          void request(audioPath, { method: 'POST', signal, body: packet, headers: { 'Content-Type': 'application/octet-stream' } })
            .catch(err => {
              if (!signal.aborted && !(err instanceof ApiError && err.status === 429)) finish(run, message(err));
            })
            .finally(() => { sending = false; });
        });
        processor.onaudioprocess = event => push(event.inputBuffer.getChannelData(0));
        input.connect(processor);
        processor.connect(context.destination);
        for (const track of mic.getTracks()) track.addEventListener('ended', () => finish(run, 'The microphone disconnected.'), { once: true });
        setPhase('talking');
      }
      const deadline = Date.now() + 15000;
      async function poll() {
        try {
          const state = await api<Status>('/talk/status', { signal });
          if (signal.aborted) return;
          if (!state.active || state.channel_id !== channelId) {
            finish(run, run.processor ? '' : 'The camera could not open its talk channel.');
            return;
          }
          const codec = state.codec;
          if (!run.processor) {
            if (codec === 'pcma' || codec === 'pcmu') startAudio(codec);
            else if (Date.now() >= deadline) { finish(run, 'The camera did not open its talk channel in time.'); return; }
          }
          run.timer = window.setTimeout(() => void poll(), run.processor ? 1000 : 200);
        } catch (err) {
          if (!signal.aborted) finish(run, message(err));
        }
      }
      void poll();
    } catch (err) {
      if (!signal.aborted) finish(run, message(err));
    }
  }

  return <><button type="button" aria-pressed={phase === 'talking' || phase === 'starting'} disabled={phase === 'stopping'}
    onClick={() => void toggle()}>{({ idle: 'Talk', starting: 'Cancel talk', talking: 'Stop talk', stopping: 'Stopping…' })[phase]}</button>
    {error && <span className="error" role="alert">{error}</span>}</>;
}
