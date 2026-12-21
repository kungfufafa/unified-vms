import type { Brand } from './api';

// Reuse the native client's Lucide sources, not font glyphs or a second icon set.
const icons = import.meta.glob('../../../desktop/assets/icons/*.svg', { query: '?raw', import: 'default', eager: true }) as Record<string, string>;
export function Icon({ name }: { name: string }) {
  return <span className="icon" aria-hidden="true" dangerouslySetInnerHTML={{ __html: icons[`../../../desktop/assets/icons/${name}.svg`] ?? '' }} />;
}

export const brandDescriptions: Record<Brand, string> = {
  hikvision: 'NVRs, DVRs & IP cameras · HiLook',
  dahua: 'NVRs, XVRs & IP cameras',
  ezviz: 'Wi-Fi cameras on local network',
  imou: 'Wi-Fi cameras · serial or QR',
  generic_rtsp: 'Any camera with an RTSP stream',
  onvif: 'ONVIF Profile S/G cameras and recorders',
};
export const nativeBrands = ['hikvision', 'dahua', 'ezviz', 'imou'] as const;
export function BrandMark({ brand }: { brand: Brand }) {
  if (brand === 'generic_rtsp') return <strong>RTSP</strong>;
  if (brand === 'onvif') return <strong>ONVIF</strong>;
  return <span className={`brand-mark brand-${brand}`}>
    <img className="dark-mark" src={`/brand/${brand}-dark.${brand === 'ezviz' ? 'png' : 'svg'}`} alt={brand} />
    <img className="light-mark" src={`/brand/${brand}-light.${brand === 'ezviz' ? 'png' : 'svg'}`} alt={brand} />
  </span>;
}
export function BrandCard({ brand, onClick }: { brand: Brand; onClick: () => void }) {
  return <button className="brand-card" onClick={onClick} type="button">
    <span className="brand-card-logo"><BrandMark brand={brand} /></span>
    <span className="brand-caption">{brandDescriptions[brand]}<Icon name="arrow-right" /></span>
  </button>;
}
export function ThemeButton({ theme, toggle }: { theme: 'dark' | 'light'; toggle: () => void }) {
  const label = theme === 'dark' ? 'Switch to light theme' : 'Switch to dark theme';
  return <button className="icon-button theme-button" onClick={toggle} aria-label={label} title={label}><Icon name={theme === 'dark' ? 'sun' : 'moon'} /></button>;
}
export function StatusBar({ status = 'Ready', version }: { status?: string; version?: string }) {
  return <footer className="statusbar"><span role="status">{status}</span><span className="meta">{version ? `v${version}` : 'Unified VMS'}</span></footer>;
}
