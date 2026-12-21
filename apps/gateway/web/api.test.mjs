import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import ts from 'typescript';

const source = readFileSync(new URL('./src/api.ts', import.meta.url), 'utf8');
const { outputText } = ts.transpileModule(source, { compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 } });
const { api, ApiError, brands } = await import('data:text/javascript,' + encodeURIComponent(outputText));

test('ONVIF is selectable and certificate rotation preserves both fingerprints', async t => {
  assert.equal(brands.onvif, 'ONVIF');
  const certificate = { expected: 'a'.repeat(64), presented: 'b'.repeat(64) };
  t.mock.method(globalThis, 'fetch', async (url, options) => {
    assert.equal(url, '/api/devices/certificate');
    assert.equal(JSON.parse(options.body).operation, 'inspect');
    return Response.json({ error: 'Certificate changed', certificate }, { status: 502 });
  });
  await assert.rejects(api('/devices/certificate', { data: { operation: 'inspect' } }),
    error => error instanceof ApiError && error.status === 502 && assert.deepEqual(error.certificate, certificate) === undefined);
});
