import { globalHandlersIntegration, init, isEnabled, reactErrorHandler, startSpan } from '@sentry/react';
import { apiSpanName, scrubBrowserError, scrubBrowserSpan } from './telemetryPrivacy';

type BrowserConfig = { dsn: string; environment: string; release: string; tracesSampleRate: number };

export function browserTelemetry(config: BrowserConfig) {
  init({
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
    integrations: [globalHandlersIntegration()],
    tracePropagationTargets: [],
    transportOptions: { fetchOptions: { referrerPolicy: 'no-referrer', credentials: 'omit' } },
    beforeSend: event => scrubBrowserError(event, window.location.origin),
    beforeSendSpan: scrubBrowserSpan,
  });
  if (!isEnabled()) return;
  return {
    reportReactError: reactErrorHandler(),
    traceApiRequest: (fetchResponse: () => Promise<Response>) =>
      startSpan({ name: apiSpanName, op: 'http.client' }, async span => {
        const response = await fetchResponse();
        span.setAttribute('http.response.status_code', response.status);
        if (!response.ok) span.setStatus({ code: 2 });
        return response;
      }),
  };
}
