import type { TileLayer } from 'leaflet';

export function observeTileFailures(layer: Pick<TileLayer, 'on'>, setUnavailable: (unavailable: boolean) => void) {
  let failed = false;
  layer.on({
    loading: () => { failed = false; },
    tileerror: () => { failed = true; setUnavailable(true); },
    load: () => setUnavailable(failed),
  });
}
