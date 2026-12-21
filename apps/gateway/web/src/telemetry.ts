import * as Sentry from '@sentry/react';
import { apiSpanName, scrubBrowserError, scrubBrowserSpan } from './telemetryPrivacy';

export async function initBrowserTelemetry() {
  if (navigator.doNotTrack === '1') return false;
  try {
    const response = await fetch('/api/config/telemetry', {
      cache: 'no-store', credentials: 'same-origin', signal: AbortSignal.timeout(2000),
    });
    if (!response.ok) return false;
    const config = await response.json();
    if (typeof config?.dsn !== 'string' || !config.dsn) return false;
    Sentry.init({
      dsn: config.dsn,
      environment: config.environment,
      release: config.release,
      tracesSampleRate: config.tracesSampleRate,
      dataCollection: {
        userInfo: false, cookies: false, httpHeaders: false, httpBodies: [],
        urlQueryParams: false, stackFrameVariables: false, frameContextLines: 0,
      },
      sendClientReports: false,
      defaultIntegrations: false,
      integrations: [Sentry.globalHandlersIntegration()],
      tracePropagationTargets: [],
      transportOptions: { fetchOptions: { referrerPolicy: 'no-referrer', credentials: 'omit' } },
      beforeSend: event => scrubBrowserError(event, window.location.origin),
      beforeSendSpan: scrubBrowserSpan,
    });
    return Sentry.isEnabled();
  } catch {
    return false;
  }
}

export function traceApiRequest(fetchResponse: () => Promise<Response>): Promise<Response> {
  if (!Sentry.isEnabled()) return fetchResponse();
  return Sentry.startSpan({ name: apiSpanName, op: 'http.client' }, async span => {
    const response = await fetchResponse();
    span.setAttribute('http.response.status_code', response.status);
    if (!response.ok) span.setStatus({ code: 2 });
    return response;
  });
}

export const reportReactError = Sentry.reactErrorHandler();
