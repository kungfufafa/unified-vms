self.addEventListener('push', event => {
  let alarm;
  try { alarm = event.data?.json(); } catch { return; }
  const channel = alarm?.channel_id;
  const health = typeof alarm?.device_id === 'string' && typeof alarm.device_name === 'string'
    && ['Device offline', 'Device recovered'].includes(alarm.kind);
  if (typeof alarm?.kind !== 'string' || (typeof channel !== 'string' && !health)) return;
  event.waitUntil(self.registration.showNotification('Unified VMS alarm', {
    body: health ? `${alarm.kind}: ${alarm.device_name}` : alarm.kind,
    icon: '/icon.svg',
    tag: health ? `health:${alarm.device_id}` : `alarm:${channel}:${alarm.kind}`,
    data: health ? { health: true } : { channel },
  }));
});

self.addEventListener('notificationclick', event => {
  event.notification.close();
  const channel = event.notification.data?.channel;
  const url = new URL('/', self.location.origin);
  if (event.notification.data?.health === true) url.searchParams.set('view', 'alarms');
  else if (typeof channel === 'string') url.searchParams.set('alarm', channel);
  else return;
  event.waitUntil((async () => {
    const windows = await self.clients.matchAll({ type: 'window', includeUncontrolled: true });
    for (const client of windows) {
      if (new URL(client.url).origin === url.origin) {
        const opened = await client.navigate(url.href);
        if (opened) return opened.focus();
      }
    }
    return self.clients.openWindow(url.href);
  })());
});
