import { useEffect, useMemo, useRef, useState } from 'react';
import { divIcon, map, marker, tileLayer, type Map as LeafletMap, type Marker } from 'leaflet';
import 'leaflet/dist/leaflet.css';
import type { Channel, Site } from './api';

type Point = [latitude: number, longitude: number];
const indonesia: [Point, Point] = [[-11, 95], [6, 141]];

function MapCanvas({ label, pick, renderLayers, picker = false }: {
  label: string; pick?: (point: Point) => void;
  renderLayers: (map: LeafletMap) => void | (() => void); picker?: boolean;
}) {
  const element = useRef<HTMLDivElement>(null);
  const [instance, setInstance] = useState<LeafletMap>();
  const [unavailable, setUnavailable] = useState(false);
  useEffect(() => {
    const container = element.current;
    if (!container) return;
    const leaflet = map(container, { scrollWheelZoom: !picker, minZoom: 2, maxZoom: 19 });
    leaflet.fitBounds(indonesia, { padding: [16, 16] });
    let loaded = false;
    tileLayer('https://tile.openstreetmap.org/{z}/{x}/{y}.png', {
      attribution: '&copy; <a href="https://www.openstreetmap.org/copyright">OpenStreetMap contributors</a>',
    }).on('tileload', () => {
      loaded = true;
      setUnavailable(false);
    }).on('tileerror', () => {
      if (!loaded) setUnavailable(true);
    }).addTo(leaflet);
    if (pick) leaflet.on('click', ({ latlng }) => {
      const { lat, lng } = latlng.wrap();
      pick([Number(lat.toFixed(6)), Number(lng.toFixed(6))]);
    });
    const resize = new ResizeObserver(() => leaflet.invalidateSize());
    resize.observe(container);
    setInstance(leaflet);
    return () => { resize.disconnect(); leaflet.remove(); };
  }, [pick, picker]);
  useEffect(() => {
    if (instance) return renderLayers(instance);
  }, [instance, renderLayers]);
  return <>
    <div className={`map-canvas${picker ? ' map-picker' : ''}`} ref={element} role="region" aria-label={label} />
    {unavailable && <p className="muted" role="status">Map tiles unavailable. Check your connection to OpenStreetMap.</p>}
  </>;
}

function siteIcon(status = '') {
  return divIcon({ className: `site-pin ${status}`, iconSize: [20, 20], iconAnchor: [10, 10], popupAnchor: [0, -12] });
}

export function SitePicker({ point, pick }: { point: Point | null; pick: (point: Point) => void }) {
  const pin = useRef<Marker | null>(null);
  const renderLayers = useMemo(() => (map: LeafletMap) => {
    if (!point) {
      pin.current?.remove();
      pin.current = null;
      return;
    }
    if (!pin.current) pin.current = marker(point, { icon: siteIcon(), interactive: false, keyboard: false }).addTo(map);
    else pin.current.setLatLng(point);
    map.panInside(point, { padding: [20, 20] });
  }, [point]);
  return <MapCanvas label="Site pin picker" pick={pick} renderLayers={renderLayers} picker />;
}

export function SiteMap({ sites, channels, open }: { sites: Site[]; channels: Channel[]; open: (site: Site) => void }) {
  const pins = useMemo(() => sites.flatMap(site => site.latitude != null && site.longitude != null
    ? [{ site, point: [site.latitude, site.longitude] as Point }]
    : []), [sites]);
  const renderLayers = useMemo(() => (map: LeafletMap) => {
    const bySite = new Map<string, { cameras: Channel[]; online: number; offline: number; disabled: number }>();
    for (const channel of channels) {
      const counts = bySite.get(channel.site_id) ?? { cameras: [], online: 0, offline: 0, disabled: 0 };
      counts.cameras.push(channel);
      if (!channel.enabled) counts.disabled++;
      else if (channel.live_status === 'online') counts.online++;
      else if (channel.live_status === 'offline') counts.offline++;
      bySite.set(channel.site_id, counts);
    }
    const markers = pins.map(({ site, point }) => {
      const { cameras, online, offline, disabled } = bySite.get(site.id) ?? { cameras: [], online: 0, offline: 0, disabled: 0 };
      const total = cameras.length;
      const countLabel = `${total} ${total === 1 ? 'camera' : 'cameras'}`;
      const popup = () => {
        const detail = document.createElement('div');
        const heading = document.createElement('h2');
        heading.textContent = site.name;
        const count = document.createElement('p');
        count.textContent = countLabel;
        const status = document.createElement('p');
        status.className = 'muted';
        status.textContent = `${online} online · ${offline} offline · ${total - online - offline - disabled} unknown · ${disabled} disabled`;
        detail.append(heading, count, status);
        if (total) {
          const list = document.createElement('ul');
          list.className = 'site-popup-cameras';
          for (const camera of cameras) {
            const item = document.createElement('li');
            item.textContent = camera.name;
            list.append(item);
          }
          detail.append(list);
        }
        const action = document.createElement('button');
        action.type = 'button';
        action.className = 'primary';
        action.textContent = 'Open Live Wall';
        action.addEventListener('click', () => open(site));
        detail.append(action);
        return detail;
      };
      const title = `${site.name} (${countLabel})`;
      const pin = marker(point, { icon: siteIcon(offline ? 'offline' : online ? 'online' : ''), title })
        .bindPopup(popup, { minWidth: 190, maxWidth: 260 }).addTo(map);
      pin.getElement()?.setAttribute('aria-label', title);
      return pin;
    });
    return () => markers.forEach(pin => pin.remove());
  }, [pins, channels, open]);
  const unmapped = sites.length - pins.length;
  return <section className="panel site-map">
    <header>
      <h2>Camera locations in Indonesia</h2>
      <p className="muted">{pins.length ? 'Select a site pin to see camera status and open its Live Wall.' : 'No accessible sites have map coordinates yet.'}</p>
    </header>
    <MapCanvas label="Camera locations map" renderLayers={renderLayers} />
    {unmapped > 0 && <p className="muted">{unmapped} {unmapped === 1 ? 'site has' : 'sites have'} no coordinates and won’t appear on the map.</p>}
  </section>;
}
