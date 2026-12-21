import type { ErrorInfo } from 'react';
import type { browserTelemetry } from './sentryBrowser';

let telemetry: ReturnType<typeof browserTelemetry>;

export async function initBrowserTelemetry() {
  if (navigator.doNotTrack === '1') return;
  try {
    const response = await fetch('/api/config/telemetry', {
      cache: 'no-store', credentials: 'same-origin', signal: AbortSignal.timeout(2000),
    });
    if (!response.ok) return;
    const config = await response.json();
    if (typeof config?.dsn !== 'string' || !config.dsn) return;
    const { browserTelemetry } = await import('./sentryBrowser');
    telemetry = browserTelemetry(config);
  } catch {
    // Optional telemetry must not interrupt the application.
  }
}

export function traceApiRequest(fetchResponse: () => Promise<Response>): Promise<Response> {
  return telemetry ? telemetry.traceApiRequest(fetchResponse) : fetchResponse();
}

export function reportReactError(error: unknown, info: ErrorInfo) {
  if (telemetry) telemetry.reportReactError(error, info);
  else console.error(error);
}

export function reportUncaughtReactError(error: unknown, info: ErrorInfo) {
  if (telemetry) telemetry.reportReactError(error, info);
  else if (typeof window.reportError === 'function') window.reportError(error);
  else console.error(error);
}
