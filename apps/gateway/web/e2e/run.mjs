// `npm run e2e`: one unattended run of the Easy Connect checks against loopback simulators.
// Builds and starts the browser lab, runs Playwright, always stops the lab, runs the headless
// GPUI cases and opens the real desktop window on an isolated data folder, then writes
// e2e/report/summary.md and summary.json. `--project=<name>` (repeatable) limits the run to
// those Playwright projects and, as `desktop-app`, to the desktop step. `android-emulator`
// runs only when named. Other arguments go to `playwright test`.
import { spawn } from 'node:child_process';
import { createWriteStream, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';

const web = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const root = resolve(web, '../../..');
const report = join(web, 'e2e', 'report');
const DESKTOP = 'desktop-app';
const desktopTest = ['--locked', '-p', 'unified-vms', '--bin', 'unified-vms'];

const { projects, playwrightArgs } = parseArgs(process.argv.slice(2));
const runDesktop = !projects.length || projects.includes(DESKTOP);
const browserProjects = projects.filter(project => project !== DESKTOP);
const runBrowsers = !projects.length || browserProjects.length > 0;

const started = new Date();
rmSync(report, { recursive: true, force: true });
mkdirSync(report, { recursive: true });
const env = withGstreamer({ ...process.env, VMS_TELEMETRY: '0', DO_NOT_TRACK: '1', VMS_UPDATE_DISABLE: '1' });
const rows = [];
const problems = [];
let lab = null;
for (const signal of ['SIGINT', 'SIGTERM']) process.on(signal, () => void stopLab().finally(() => process.exit(130)));

try {
  const tests = await step('Building the desktop test binary', () => cargoExecutable(['test', ...desktopTest, '--no-run']));
  if (runBrowsers && tests) await browsers(tests);
  if (runDesktop) await desktop();
} catch (error) {
  problems.push(error.message);
} finally {
  await stopLab();
}
const summary = writeSummary();
console.log('\n' + summary);
process.exitCode = problems.length || rows.some(row => row.result === 'failed' || row.result === 'flaky') ? 1 : 0;

function parseArgs(args) {
  const projects = [], playwrightArgs = [];
  for (let index = 0; index < args.length; index++) {
    const arg = args[index];
    const project = arg === '--project' ? args[++index] : arg.startsWith('--project=') ? arg.slice('--project='.length) : null;
    if (project === null) playwrightArgs.push(arg); else projects.push(...project.split(','));
  }
  return { projects, playwrightArgs };
}

/** On Windows, points the GStreamer build and runtime at the MSVC install, as scripts/env.sh does. */
function withGstreamer(base) {
  if (process.platform !== 'win32') return base;
  const roots = [base.GSTREAMER_1_0_ROOT_MSVC_X86_64, base.LOCALAPPDATA && join(base.LOCALAPPDATA, 'gstreamer', '1.0', 'msvc_x86_64'), 'C:\\Program Files\\gstreamer\\1.0\\msvc_x86_64'];
  const gst = roots.find(dir => dir && existsSync(join(dir, 'bin', 'pkg-config.exe')));
  if (!gst) return base;
  const pathKey = Object.keys(base).find(key => key.toUpperCase() === 'PATH') ?? 'PATH';
  return {
    ...base,
    GSTREAMER_1_0_ROOT_MSVC_X86_64: join(gst, '\\'),
    PKG_CONFIG: join(gst, 'bin', 'pkg-config.exe'),
    PKG_CONFIG_PATH: join(gst, 'lib', 'pkgconfig'),
    [pathKey]: `${join(gst, 'bin')};${base[pathKey] ?? ''}`,
  };
}

async function step(title, work) {
  console.log(`\n== ${title}`);
  try {
    return await work();
  } catch (error) {
    problems.push(`${title}: ${error.message}`);
    console.error(`!! ${title}: ${error.message}`);
    return null;
  }
}

/** Runs a command; `onOutput` sees raw stdout chunks, stderr goes to `log` or the terminal. */
function run(command, args, { cwd = root, extraEnv = {}, onOutput, log, inherit = false } = {}) {
  return new Promise((resolvePromise, reject) => {
    const child = spawn(command, args, { cwd, env: { ...env, ...extraEnv }, stdio: inherit ? 'inherit' : ['ignore', 'pipe', 'pipe'] });
    if (!inherit) {
      child.stdout.on('data', chunk => { onOutput?.(chunk.toString()); log?.write(chunk); });
      child.stderr.on('data', chunk => (log ?? process.stderr).write(chunk));
    }
    child.once('error', reject);
    child.once('close', code => resolvePromise(code));
  });
}

/** Builds with cargo and returns the path of the unified-vms executable it produced. */
async function cargoExecutable(args) {
  let output = '';
  const code = await run('cargo', [...args, '--message-format=json-render-diagnostics'], { onOutput: text => { output += text; } });
  if (code !== 0) throw new Error(`cargo ${args.join(' ')} exited with ${code}.`);
  const executable = output.split('\n').flatMap(line => {
    try {
      const message = JSON.parse(line);
      return message.reason === 'compiler-artifact' && message.target?.name === 'unified-vms' && message.executable ? [message.executable] : [];
    } catch { return []; }
  }).at(-1);
  if (!executable) throw new Error(`cargo ${args.join(' ')} reported no unified-vms executable.`);
  return executable;
}

async function browsers(tests) {
  lab = await step('Starting the simulator lab', () => startLab(tests));
  if (!lab) return;
  console.log(`   Gateway ${lab.info.gateway}, recorder HTTP ${lab.info.recorder.http_port}, RTSP ${lab.info.recorder.rtsp_port}. Simulation only.`);
  await step('Running Playwright', async () => {
    const cli = join(web, 'node_modules', '@playwright', 'test', 'cli.js');
    const args = [cli, 'test', ...browserProjects.map(project => `--project=${project}`), ...playwrightArgs];
    const extraEnv = { UVMS_LAB: lab.line, ...(projects.includes('android-emulator') && { UVMS_ANDROID_EMULATOR: '1' }) };
    await run(process.execPath, args, { cwd: web, extraEnv, inherit: true });
    const results = join(report, 'playwright.json');
    if (!existsSync(results)) throw new Error('Playwright wrote no results.');
    rows.push(...playwrightRows(JSON.parse(readFileSync(results, 'utf8'))));
  });
  await stopLab();
}

/** Starts the ignored lab test and resolves with its JSON line. The line holds synthetic logins, so it is never written to disk. */
function startLab(tests) {
  const log = createWriteStream(join(report, 'lab.log'));
  const child = spawn(tests, ['gateway::tests::easy_connect_browser_lab', '--exact', '--ignored', '--nocapture', '--test-threads=1'], {
    cwd: join(root, 'apps', 'desktop'), env, stdio: ['ignore', 'pipe', 'pipe'],
  });
  child.stderr.pipe(log);
  return new Promise((resolvePromise, reject) => {
    const timer = setTimeout(() => { child.kill(); reject(new Error('The lab printed no address line within 120 seconds. See e2e/report/lab.log.')); }, 120_000);
    // libtest prints "test <name> ... " without a newline before the lab's own line.
    createInterface({ input: child.stdout }).on('line', text => {
      const start = text.indexOf('{"lab":"easy-connect"');
      if (start < 0) { log.write(text + '\n'); return; }
      const line = text.slice(start);
      log.write(text.slice(0, start) + '<lab addresses and synthetic logins>\n');
      clearTimeout(timer);
      resolvePromise({ child, info: JSON.parse(line), line });
    });
    child.once('exit', code => { clearTimeout(timer); reject(new Error(`The lab exited with ${code} before it was ready. See e2e/report/lab.log.`)); });
  });
}

async function stopLab() {
  if (!lab) return;
  const { child, info } = lab;
  lab = null;
  if (child.exitCode !== null) return;
  const exited = new Promise(resolvePromise => child.once('exit', () => resolvePromise(true)));
  await fetch(`${info.control}/stop`, { method: 'POST', signal: AbortSignal.timeout(5_000) }).catch(() => undefined);
  if (!await Promise.race([exited, delay(30_000).then(() => false)])) {
    child.kill();
    problems.push('The lab did not stop within 30 seconds and was killed.');
  }
}

function delay(ms) {
  return new Promise(resolvePromise => setTimeout(resolvePromise, ms));
}

function playwrightRows(results) {
  const kinds = Object.fromEntries(results.config.projects.map(project => [project.name, project.metadata?.kind ?? 'headless']));
  const found = [];
  const walk = suite => {
    for (const spec of suite.specs ?? []) {
      for (const test of spec.tests) {
        const last = test.results.at(-1);
        const notes = [...(test.annotations ?? []), ...(last?.annotations ?? [])].map(note => note.description).filter(Boolean);
        found.push({
          scenario: spec.title, project: test.projectName, kind: kinds[test.projectName], durationMs: last?.duration ?? 0,
          result: test.status === 'skipped' ? 'skipped' : test.status === 'expected' ? (test.expectedStatus === 'failed' ? 'known bug' : 'passed') : test.status,
          note: [...new Set(notes)].join(' '),
        });
      }
    }
    for (const child of suite.suites ?? []) walk(child);
  };
  results.suites.forEach(walk);
  return found.map(row => ({ ...row, result: row.result === 'unexpected' ? 'failed' : row.result }));
}

async function desktop() {
  await step('Running the headless GPUI cases', () => gpuiCases());
  if (process.platform !== 'win32') {
    rows.push({ scenario: 'real window on an isolated data folder', project: DESKTOP, kind: 'real window', result: 'skipped', durationMs: 0, note: 'The window check uses the Windows window API and runs on Windows only.' });
    return;
  }
  const app = await step('Building the desktop executable', () => cargoExecutable(['build', ...desktopTest]));
  if (app) await step('Opening the real desktop window', () => realWindow(app));
}

/** The command from docs/VERIFICATION.md. Durations come from when libtest names and finishes each case. */
async function gpuiCases() {
  const log = createWriteStream(join(report, 'desktop-gpui.log'));
  const begun = new Map();
  const cases = [];
  let pending = '';
  const code = await run('cargo', ['test', ...desktopTest, '--', 'qa_tests::', '--test-threads=1'], {
    log,
    onOutput: text => {
      const lines = (pending + text).split('\n');
      pending = lines.pop();
      for (const line of [...lines, pending]) {
        const name = line.match(/^test (\S+) \.\.\./)?.[1];
        if (name && !begun.has(name)) begun.set(name, Date.now());
      }
      for (const line of lines) {
        const outcome = line.match(/^test (\S+) \.\.\. (ok|FAILED|ignored)/);
        if (outcome) cases.push({ name: outcome[1], outcome: outcome[2], durationMs: Date.now() - begun.get(outcome[1]) });
      }
    },
  });
  for (const item of cases) {
    rows.push({
      scenario: `GPUI ${item.name.replace(/^qa_tests::/, '').replace(/_/g, ' ')}`, project: DESKTOP, kind: 'headless', durationMs: item.durationMs,
      result: item.outcome === 'ok' ? 'passed' : item.outcome === 'ignored' ? 'skipped' : 'failed', note: '',
    });
  }
  if (code !== 0 && !cases.some(item => item.outcome === 'FAILED')) throw new Error(`cargo test exited with ${code}. See e2e/report/desktop-gpui.log.`);
  if (!cases.length) throw new Error('No GPUI case ran. See e2e/report/desktop-gpui.log.');
}

/** Starts unified-vms on a new temporary data folder, never the operator's, and closes it. */
async function realWindow(app) {
  const data = mkdtempSync(join(tmpdir(), 'uvms-e2e-desktop-'));
  const operatorDb = join(env.LOCALAPPDATA ?? '', 'UnifiedVMS', 'vms.sqlite3');
  const operatorBefore = existsSync(operatorDb) ? statSync(operatorDb).mtimeMs : null;
  const begun = Date.now();
  const log = createWriteStream(join(report, 'desktop-window.log'));
  const { UVMS_GATEWAY_URL: _remote, ...local } = env;
  const child = spawn(app, [], { cwd: data, env: { ...local, VMS_DATA_DIR: data }, stdio: ['ignore', 'pipe', 'pipe'] });
  child.stdout.pipe(log);
  child.stderr.pipe(log);
  const exited = new Promise(resolvePromise => child.once('exit', code => resolvePromise(code)));
  let output = '';
  const script = join(web, 'e2e', 'desktop-window.ps1');
  const screenshot = join(report, 'desktop-window.png');
  await run('powershell.exe', ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File', script, '-ProcessId', String(child.pid), '-Screenshot', screenshot],
    { cwd: web, onOutput: text => { output += text; }, log });
  const window = JSON.parse(output.trim().split('\n').at(-1) || '{}');
  if (!window.closed && child.exitCode === null) child.kill();
  const code = await Promise.race([exited, delay(10_000).then(() => 'still running')]);
  const usedIsolated = existsSync(join(data, 'vms.sqlite3'));
  const operatorAfter = existsSync(operatorDb) ? statSync(operatorDb).mtimeMs : null;
  rmSync(data, { recursive: true, force: true });
  const checks = [
    [window.appeared, `a window appeared after ${window.waitedMs} ms`],
    [window.title === 'Unified VMS', `its title is "${window.title}"`],
    [window.stayed, 'it stayed up for 5 seconds'],
    [window.colors > 1, `the screenshot has ${window.colors} sampled colours`],
    [window.closed && code === 0, `it closed on request with exit code ${code}`],
    [usedIsolated, 'it created its catalog in the temporary data folder'],
    [operatorAfter === operatorBefore, 'the operator data folder was not modified'],
  ];
  const failed = checks.filter(([ok]) => !ok).map(([, text]) => `Not true: ${text}.`);
  rows.push({
    scenario: 'real window on an isolated data folder', project: DESKTOP, kind: 'real window', durationMs: Date.now() - begun,
    result: failed.length ? 'failed' : 'passed',
    note: failed.length ? failed.join(' ') : `${window.width} × ${window.height} window, screenshot in e2e/report/desktop-window.png.`,
  });
}

function writeSummary() {
  const finished = new Date();
  const projectNames = [...new Set(rows.map(row => row.project))];
  const counts = Object.fromEntries(projectNames.map(name => {
    const own = rows.filter(row => row.project === name);
    const count = result => own.filter(row => row.result === result).length;
    return [name, { passed: count('passed'), failed: count('failed') + count('flaky'), 'known bug': count('known bug'), skipped: count('skipped'), total: own.length }];
  }));
  const physical = rows.filter(row => row.kind === 'physical device').length;
  const seconds = Math.round((finished - started) / 1000);
  const took = `${Math.floor(seconds / 60)} min ${seconds % 60} s`;
  writeFileSync(join(report, 'summary.json'), JSON.stringify({
    started: started.toISOString(), finished: finished.toISOString(), durationMs: finished - started,
    physicalDevices: physical, problems, projects: counts, rows,
  }, null, 2));
  const cell = text => String(text).replace(/\|/g, '\\|');
  const lines = [
    '# Easy Connect end-to-end run',
    '',
    `Started ${started.toISOString()}, took ${took}. Physical devices: ${physical}. Every row runs against loopback simulators. A \`headless\` or \`emulation\` row is a browser on this computer. A \`virtual phone\` row is Android's own Chrome in the Android emulator.`,
    '',
    ...problems.map(problem => `- Problem: ${problem}`),
    ...(problems.length ? [''] : []),
    '| Project | Passed | Failed | Known bug | Skipped | Total |',
    '|---|---:|---:|---:|---:|---:|',
    ...Object.entries(counts).map(([name, c]) => `| ${name} | ${c.passed} | ${c.failed} | ${c['known bug']} | ${c.skipped} | ${c.total} |`),
    '',
    '| Scenario | Project | Result | Duration | Evidence | Note |',
    '|---|---|---|---:|---|---|',
    ...rows.map(row => `| ${cell(row.scenario)} | ${row.project} | ${row.result} | ${(row.durationMs / 1000).toFixed(1)} s | ${row.kind} | ${cell(row.note)} |`),
    '',
  ];
  writeFileSync(join(report, 'summary.md'), lines.join('\n'));
  return lines.join('\n');
}
