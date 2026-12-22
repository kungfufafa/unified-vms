import { defineConfig, devices } from '@playwright/test';

// `metadata.kind` is the report's evidence column. Nothing here runs on a physical device.
const desktop = { viewport: { width: 1366, height: 850 } };

// Needs a running Android emulator, so `npm run e2e` adds it only when it is named.
const androidEmulator = {
  name: 'android-emulator',
  workers: 1,
  timeout: 300_000,
  expect: { timeout: 60_000 },
  // The desktop browser here only draws the label photos.
  use: { channel: 'chromium' },
  metadata: { kind: 'virtual phone' },
};

export default defineConfig({
  testDir: 'e2e',
  testMatch: '*.spec.ts',
  outputDir: 'e2e/report/results',
  fullyParallel: true,
  forbidOnly: true,
  retries: 0,
  workers: 4,
  timeout: 90_000,
  expect: { timeout: 20_000 },
  reporter: [['list'], ['json', { outputFile: 'e2e/report/playwright.json' }]],
  use: { trace: 'off', video: 'off', screenshot: 'only-on-failure' },
  projects: [
    {
      // Full Chrome for Testing in new headless mode. The headless shell has no camera API.
      name: 'web-desktop',
      use: { ...devices['Desktop Chrome'], ...desktop, channel: 'chromium' },
      metadata: { kind: 'headless' },
    },
    {
      name: 'android-chrome-emulation',
      use: { ...devices['Pixel 7'], channel: 'chromium' },
      metadata: { kind: 'emulation' },
    },
    {
      name: 'ios-webkit-emulation',
      use: { ...devices['iPhone 15'] },
      metadata: { kind: 'emulation' },
    },
    {
      // Installed Edge with its own H.264 decoder, so H.264 playback never depends on the bundled build.
      name: 'edge-h264',
      grep: /@h264/,
      use: { ...devices['Desktop Edge'], ...desktop, channel: 'msedge' },
      metadata: { kind: 'headless' },
    },
    ...(process.env.UVMS_ANDROID_EMULATOR ? [androidEmulator] : []),
  ],
});
