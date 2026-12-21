import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import ts from 'typescript';

const source = readFileSync(new URL('./src/telemetryPrivacy.ts', import.meta.url), 'utf8');
const { outputText } = ts.transpileModule(source, { compilerOptions: { module: ts.ModuleKind.ESNext } });
const { scrubBrowserError, scrubBrowserSpan } = await import('data:text/javascript,' + encodeURIComponent(outputText));

test('browser errors retain app stack locations but omit secrets and personal data', () => {
  const sanitized = scrubBrowserError({
    message: 'token=private', server_name: 'private',
    user: { email: 'private@example.com' },
    request: {
      url: 'https://viewer:private@gateway.example/?token=private',
      headers: { Authorization: 'Bearer private', Cookie: 'private' },
      data: { password: 'private' },
    },
    breadcrumbs: [{ message: 'private' }],
    contexts: { trace: { trace_id: 'a'.repeat(32), span_id: 'b'.repeat(16), data: { token: 'private' } } },
    extra: { nested: { password: 'private' } },
    exception: { values: [{
      type: 'TypeError', value: 'password=private',
      stacktrace: { frames: [{
        filename: 'https://viewer:private@gateway.example/app.js?token=private',
        abs_path: 'private', lineno: 10, colno: 2, vars: { token: 'private' },
      }, { filename: 'https://private.example/app.js' }] },
    }] },
  }, 'https://gateway.example');
  assert.doesNotMatch(JSON.stringify(sanitized), /private|gateway\.example|Authorization|Cookie/);
  assert.equal(sanitized.exception.values[0].type, 'TypeError');
  assert.deepEqual(sanitized.exception.values[0].stacktrace.frames, [
    { filename: '/app.js', lineno: 10, colno: 2, in_app: true },
  ]);
  assert.equal(sanitized.contexts.trace.trace_id, 'a'.repeat(32));
});

test('browser traces retain response status and timing but no URL, headers or nested data', () => {
  const span = scrubBrowserSpan({
    name: 'https://viewer:private@gateway.example/?token=private',
    trace_id: 'a'.repeat(32), span_id: 'b'.repeat(16),
    start_timestamp: 1, end_timestamp: 2, status: 'error', is_segment: true,
    attributes: {
      'http.response.status_code': 500, 'http.request.header.authorization': 'Bearer private',
      password: 'private', url: 'https://private@gateway.example',
    },
    links: [{ attributes: { token: 'private' } }],
  });
  assert.doesNotMatch(JSON.stringify(span), /private|gateway\.example|authorization/);
  assert.deepEqual(span.attributes, { 'sentry.op': 'http.client', 'http.response.status_code': 500 });
  assert.equal(span.end_timestamp, 2);
});
