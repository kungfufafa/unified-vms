// Android's own Chrome on a running Android emulator, for the `android-emulator` project.
import { execFileSync } from 'node:child_process';
import { join } from 'node:path';
import { _android, type BrowserContext } from '@playwright/test';

/** Chrome flags that play an MJPEG file as the camera and allow the page to use it. */
export const cameraArgs = (film: string) =>
  ['--use-fake-ui-for-media-stream', '--use-fake-device-for-media-stream', `--use-file-for-fake-video-capture=${film}`];

const sdk = process.env.ANDROID_HOME ?? join(process.env.LOCALAPPDATA ?? '', 'Android', 'Sdk');

/**
 * Opens the phone's Chrome for one test. `url` is a loopback address, which the phone gets under
 * the same port. `film` is what its camera sees. Without one the camera is refused.
 */
export async function onPhone(url: string, use: (context: BrowserContext) => Promise<void>, film?: string) {
  // Only an emulator: the test ends its Chrome and clears every cookie in it.
  const device = (await _android.devices()).find(item => item.serial().startsWith('emulator-'));
  if (!device) throw new Error('No Android emulator is running. See e2e/README.md.');
  const port = `tcp:${new URL(url).port}`;
  const adb = (...args: string[]) => execFileSync(join(sdk, 'platform-tools', 'adb'), ['-s', device.serial(), ...args]);
  adb('reverse', port, port);
  // Chrome reads start flags only as the debug app. The flags skip its first-run screen.
  await device.shell('am set-debug-app --persistent com.android.chrome');
  // Chrome would ask for this in the middle of a test.
  await device.shell('pm grant com.android.chrome android.permission.POST_NOTIFICATIONS');
  // A busy emulator reports that some system app isn't responding, on top of Chrome.
  await device.shell('settings put global hide_error_dialogs 1');
  // An emulator hides the on-screen keyboard because the computer has one.
  await device.shell('settings put secure show_ime_with_hard_keyboard 1');
  if (film) adb('push', film, '/data/local/tmp/film.mjpeg');
  const args = film ? cameraArgs('/data/local/tmp/film.mjpeg') : ['--deny-permission-prompts'];
  const context = await device.launchBrowser({ baseURL: url, args });
  try {
    await context.clearCookies();
    await use(context);
  } finally {
    // Chrome opens the tabs of the last test again, until the phone has no memory left.
    for (const page of context.pages()) await page.close().catch(() => undefined);
    await context.close();
    await device.close();
    adb('reverse', '--remove', port);
  }
}
