self.addEventListener("install", () => {
  self.skipWaiting();
});

self.addEventListener("activate", (event) => {
  event.waitUntil(self.clients.claim());
});

self.addEventListener("notificationclick", (event) => {
  event.notification.close();
  const sessionId = event.notification.data && event.notification.data.sessionId;
  event.waitUntil(
    (async () => {
      const clients = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
      for (const client of clients) {
        if ("focus" in client) {
          await client.focus();
          if (sessionId) {
            client.postMessage({ type: "focus_session", sessionId });
          }
          return;
        }
      }
      if (self.clients.openWindow) {
        const targetUrl = sessionId ? `/?session=${encodeURIComponent(sessionId)}` : "/";
        return self.clients.openWindow(targetUrl);
      }
    })()
  );
});
