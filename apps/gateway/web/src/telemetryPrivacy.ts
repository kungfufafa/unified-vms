import type { BrowserOptions, ErrorEvent, StackFrame } from '@sentry/react';

type BrowserSpan = Parameters<NonNullable<BrowserOptions['beforeSendSpan']>>[0];

const errorTypes = new Set([
  'Error', 'TypeError', 'ReferenceError', 'SyntaxError', 'RangeError',
  'URIError', 'EvalError', 'AggregateError', 'UnhandledRejection',
]);
export const apiSpanName = 'Gateway browser API';
const hexId = (value: string | undefined, size: number): value is string =>
  value?.length === size && /^[a-f0-9]+$/i.test(value);

function frameLocation(frame: StackFrame, origin: string): StackFrame | undefined {
  if (!frame.filename) return;
  try {
    const url = new URL(frame.filename, origin);
    if (url.origin !== origin || url.pathname !== '/app.js') return;
    return { filename: '/app.js', lineno: frame.lineno, colno: frame.colno, in_app: true };
  } catch { return; }
}

export function scrubBrowserError(event: ErrorEvent, origin: string): ErrorEvent {
  const { trace_id, span_id } = event.contexts?.trace ?? {};
  const values = event.exception?.values;
  // Free-form strings can include request responses, operator names or credentials.
  return {
    type: undefined,
    event_id: event.event_id,
    timestamp: event.timestamp,
    level: event.level,
    platform: event.platform,
    environment: event.environment,
    release: event.release,
    sdk: event.sdk,
    message: values?.length ? undefined : 'Gateway browser error',
    contexts: hexId(trace_id, 32) && hexId(span_id, 16)
      ? { trace: { trace_id, span_id } }
      : undefined,
    exception: values?.length ? { values: values.map(exception => ({
      type: exception.type && errorTypes.has(exception.type) ? exception.type : 'Error',
      value: 'Gateway browser error',
      mechanism: { type: 'generic', handled: exception.mechanism?.handled },
      stacktrace: {
        frames: exception.stacktrace?.frames?.flatMap(frame => frameLocation(frame, origin) ?? []),
      },
    })) } : undefined,
  };
}

export function scrubBrowserSpan(span: BrowserSpan): BrowserSpan {
  const status = span.attributes['http.response.status_code'];
  const attributes: BrowserSpan['attributes'] = { 'sentry.op': 'http.client' };
  if (typeof status === 'number' && Number.isInteger(status) && status >= 100 && status < 600) {
    attributes['http.response.status_code'] = status;
  }
  return {
    trace_id: span.trace_id,
    span_id: span.span_id,
    parent_span_id: span.parent_span_id,
    name: apiSpanName,
    start_timestamp: span.start_timestamp,
    end_timestamp: span.end_timestamp,
    status: span.status,
    is_segment: span.is_segment,
    attributes,
  };
}
