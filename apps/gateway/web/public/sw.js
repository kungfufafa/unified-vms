self.addEventListener('push', event => {
  let alarm;
  try { alarm = event.data?.json(); } catch { return; }
  if (typeof alarm?.channel_id !== 'string' || typeof alarm.kind !== 'string') return;
  event.waitUntil(self.registration.showNotification('Unified VMS alarm', {
    body: alarm.kind,
    icon: '/icon.svg',
    tag: `alarm:${alarm.channel_id}:${alarm.kind}`,
    data: { channel: alarm.channel_id },
  }));
});

self.addEventListener('notificationclick', event => {
  event.notification.close();
  const channel = event.notification.data?.channel;
  if (typeof channel !== 'string') return;
  const url = new URL('/', self.location.origin);
  url.searchParams.set('alarm', channel);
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
