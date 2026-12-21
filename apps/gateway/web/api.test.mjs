import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import ts from 'typescript';

function compile(file) {
  const source = readFileSync(new URL(file, import.meta.url), 'utf8');
  return ts.transpileModule(source, { compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 } }).outputText;
}
const moduleUrl = source => 'data:text/javascript,' + encodeURIComponent(source);
const source = compile('./src/api.ts').replace("'./telemetry'", JSON.stringify(moduleUrl(compile('./src/telemetry.ts'))));
const { api, ApiError, brands } = await import(moduleUrl(source));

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
