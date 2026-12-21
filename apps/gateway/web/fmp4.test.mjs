import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import ts from 'typescript';

const source = readFileSync(new URL('./src/fmp4.ts', import.meta.url), 'utf8');
const { outputText } = ts.transpileModule(source, { compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 } });
const { attachFmp4Stream } = await import('data:text/javascript,' + encodeURIComponent(outputText));

class FakeSourceBuffer extends EventTarget {
  updating = false;
  mode = 'sequence';
  end = 0;
  get buffered() {
    const end = this.end;
    return { length: end > 0 ? 1 : 0, start: () => 0, end: () => end };
  }
  appendBuffer() {
    this.updating = true;
    queueMicrotask(() => {
      this.end += 1;
      this.updating = false;
      this.dispatchEvent(new Event('updateend'));
    });
  }
  remove() {}
}

class FakeMediaSource extends EventTarget {
  static isTypeSupported() { return true; }
  readyState = 'open';
  addSourceBuffer() { return new FakeSourceBuffer(); }
  endOfStream() { this.readyState = 'ended'; }
}

globalThis.window = globalThis;
globalThis.MediaSource = FakeMediaSource;
globalThis.MediaError = { MEDIA_ERR_DECODE: 3, MEDIA_ERR_SRC_NOT_SUPPORTED: 4 };
URL.createObjectURL = () => 'blob:clip';
URL.revokeObjectURL = () => undefined;

class FakeVideo extends EventTarget {
  currentTime = 0;
  error = null;
  constructor(play) { super(); this.play = play; }
  pause() {}
  removeAttribute() {}
  load() {}
}

function serve(chunks) {
  globalThis.fetch = async () => new Response(new ReadableStream({
    start(controller) {
      for (const chunk of chunks) controller.enqueue(new Uint8Array(chunk));
      controller.close();
    },
  }), { headers: { 'X-VMS-Codec': 'avc1.42e01e' } });
}

function recorder() {
  const calls = [];
  const on = name => (...args) => calls.push([name, ...args]);
  return {
    calls,
    names: () => calls.map(([name]) => name),
    options: signal => ({
      signal,
      live: false,
      onPlaying: on('playing'),
      onBlocked: on('blocked'),
      onReceived: on('received'),
      onEnded: on('ended'),
      onFallback: on('fallback'),
      onError: on('error'),
    }),
  };
}

test('a refused play() reports blocked, never playing', async () => {
  serve([[1, 2, 3]]);
  const video = new FakeVideo(() => Promise.reject(new DOMException('autoplay', 'NotAllowedError')));
  const log = recorder();
  await attachFmp4Stream(video, '/clip', log.options(new AbortController().signal));
  await new Promise(resolve => setTimeout(resolve));
  assert.ok(log.names().includes('blocked'));
  assert.ok(!log.names().includes('playing'));
});

test('playing comes from the video element, not the request', async () => {
  serve([[1]]);
  const video = new FakeVideo(() => Promise.resolve());
  const log = recorder();
  await attachFmp4Stream(video, '/clip', log.options(new AbortController().signal));
  assert.ok(!log.names().includes('playing'));
  video.dispatchEvent(new Event('playing'));
  assert.deepEqual(log.calls.find(([name]) => name === 'playing'), ['playing', 'avc1.42e01e']);
});

test('the end of the download is not the end of the clip', async () => {
  serve([[1], [2], [3]]);
  const video = new FakeVideo(() => Promise.resolve());
  const log = recorder();
  await attachFmp4Stream(video, '/clip', log.options(new AbortController().signal));
  assert.ok(log.names().includes('received'));
  assert.ok(!log.names().includes('ended'), 'buffered footage is still to play');
  video.dispatchEvent(new Event('ended'));
  assert.ok(log.names().includes('ended'));
});

test('a decode error falls back to MJPEG', async () => {
  serve([[1]]);
  const video = new FakeVideo(() => Promise.resolve());
  const log = recorder();
  await attachFmp4Stream(video, '/clip', log.options(new AbortController().signal));
  video.error = { code: 3, message: 'decode' };
  video.dispatchEvent(new Event('error'));
  assert.ok(log.names().includes('fallback'));
  assert.ok(!log.names().includes('error'));
});
