// Synthetic device labels, drawn in a separate browser context and photographed.
import QRCode from 'qrcode';
import type { Browser } from '@playwright/test';

export type Label = { brand: string; model: string; serial: string; qr?: string };

// Serials and codes made up for these tests. The QR layouts follow src/labelQr.ts.
export const synthetic = {
  hikvision: { serial: 'E2E9HK123', verification: 'KQWRTP' },
  dahua: { serial: '8E2E0DA1234567' },
  ezviz: { serial: 'E2E9EZ456', verification: 'ZXCVBN' },
  imou: { serial: '9E2E1C0D2B', safety: 'Lm4Nq7Rs' },
} as const;

export const hikvisionLabel: Label = {
  brand: 'HIKVISION', model: 'DS-7608NI-K2', serial: synthetic.hikvision.serial,
  qr: `www.hik-connect.com\n${synthetic.hikvision.serial}\n${synthetic.hikvision.verification}\nDS-7608NI-K2`,
};
export const dahuaLabel: Label = {
  brand: 'dahua', model: 'DH-XVR1B08', serial: synthetic.dahua.serial,
  qr: `{SN:${synthetic.dahua.serial},DT:DH-XVR1B08}`,
};
export const imouLabel: Label = {
  brand: 'imou', model: 'IPC-A22EP', serial: synthetic.imou.serial,
  qr: `{SN:${synthetic.imou.serial},DT:IPC-A22EP,SC:${synthetic.imou.safety}}`,
};
export const plainLabel: Label = { brand: 'NO QR', model: 'Bracket kit', serial: 'not a device' };

/** A photo of the given labels side by side, as a phone's gallery would hand it over. */
export async function labelPhoto(browser: Browser, labels: Label[], type: 'png' | 'jpeg' = 'png'): Promise<Buffer> {
  const context = await browser.newContext({ viewport: { width: 1000, height: 700 }, deviceScaleFactor: 1 });
  try {
    const page = await context.newPage();
    const cards = await Promise.all(labels.map(async label => `<figure>
      <header><b>${label.brand}</b><span>${label.model}</span></header>
      ${label.qr ? `<img alt="" src="${await QRCode.toDataURL(label.qr, { margin: 2, width: 260 })}">` : '<div class="blank"></div>'}
      <figcaption>S/N ${label.serial}<br>12V DC 1A · Made in PRC</figcaption>
    </figure>`));
    await page.setContent(`<style>
      body { margin: 0; background: #8a8f96; font: 15px Arial, sans-serif; }
      main { display: inline-flex; gap: 40px; padding: 36px; }
      figure { margin: 0; width: 300px; background: #f7f7f2; border: 1px solid #555; border-radius: 6px; padding: 14px; }
      header { display: flex; justify-content: space-between; margin-bottom: 8px; }
      img, .blank { display: block; width: 260px; height: 260px; margin: 0 auto; }
      figcaption { margin-top: 8px; color: #222; }
    </style><main>${cards.join('')}</main>`);
    // A camera's picture has a fixed size, so its film shows the whole page.
    return type === 'jpeg' ? await page.screenshot({ type }) : await page.locator('main').screenshot();
  } finally {
    await context.close();
  }
}
