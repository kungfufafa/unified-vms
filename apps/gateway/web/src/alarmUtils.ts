export const alarmKinds = {
  motion: 'Motion', line_crossing: 'Line crossing', intrusion: 'Intrusion',
  alarm_input: 'Alarm input', tamper: 'Camera covered', video_loss: 'Video lost',
};

export function siteTime(value: string, timeZone = 'UTC') {
  const options = {
    year: 'numeric', month: 'short', day: 'numeric',
    hour: '2-digit', minute: '2-digit', second: '2-digit', timeZoneName: 'short',
  } as const;
  let formatter;
  try {
    formatter = new Intl.DateTimeFormat(undefined, { ...options, timeZone });
  } catch (error) {
    if (!(error instanceof RangeError)) throw error;
    formatter = new Intl.DateTimeFormat(undefined, { ...options, timeZone: 'UTC' });
  }
  return formatter.format(new Date(value));
}

export function alarmPlayback(value: string) {
  const at = Date.parse(value);
  return { start: new Date(at - 30_000).toISOString(), end: new Date(at + 30_000).toISOString() };
}

export function alarmFilter(fields: FormData) {
  const read = (name: string) => String(fields.get(name) || '');
  const utc = (name: string) => {
    const value = read(name);
    return value ? new Date(value + 'Z').toISOString() : undefined;
  };
  const ack = read('ack');
  return {
    from: utc('from'), to: utc('to'), site_id: read('site') || undefined,
    channel_id: read('camera') || undefined, kind: read('kind') || undefined,
    acknowledged: ack ? ack === 'yes' : undefined,
  };
}

export function clock(minute: number) {
  if (!Number.isFinite(minute)) return '';
  return [Math.floor(minute / 60), minute % 60].map(value => String(value).padStart(2, '0')).join(':');
}

export function clockMinute(value: string) {
  const [hours, minutes] = value.split(':').map(Number);
  return hours * 60 + minutes;
}
