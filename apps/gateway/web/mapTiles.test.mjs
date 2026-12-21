import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import ts from 'typescript';

const source = readFileSync(new URL('./src/mapTiles.ts', import.meta.url), 'utf8');
const { outputText } = ts.transpileModule(source, { compilerOptions: { module: ts.ModuleKind.ESNext } });
const { observeTileFailures } = await import('data:text/javascript,' + encodeURIComponent(outputText));

test('tile failures after a successful load are reported until another batch succeeds', () => {
  let events;
  let unavailable;
  observeTileFailures({ on(handlers) { events = handlers; } }, value => { unavailable = value; });

  events.loading();
  events.load();
  assert.equal(unavailable, false);

  events.loading();
  events.tileerror();
  assert.equal(unavailable, true);
  events.load();
  assert.equal(unavailable, true);

  events.loading();
  assert.equal(unavailable, true);
  events.load();
  assert.equal(unavailable, false);
});
