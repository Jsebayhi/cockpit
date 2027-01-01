self.addEventListener("install", () => {
  self.skipWaiting();
});

self.addEventListener("activate", (event) => {
  event.waitUntil(self.clients.claim());
});

self.addEventListener("push", (event) => {
  event.waitUntil(
    (async () => {
      let data = {};
      try {
        data = event.data ? event.data.json() : {};
      } catch (_) {
        data = { title: "Cockpit", body: event.data ? event.data.text() : "" };
      }
      const clients = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
      const hasVisibleClient = clients.some((c) => c.visibilityState === "visible");
      if (hasVisibleClient && data.session_id) {
        return;
      }
      const title = data.title || "Cockpit";
      const opts = {
        body: data.body || "",
        tag: data.tag || (data.session_id ? `cockpit-idle-${data.session_id}` : "cockpit-push"),
        data: { sessionId: data.session_id || null },
      };
      await self.registration.showNotification(title, opts);
    })()
  );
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
