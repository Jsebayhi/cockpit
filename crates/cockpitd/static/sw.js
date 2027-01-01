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
      const perm = data.permission;
      const hasActionablePerm = Boolean(
        typeof data.session_id === "string"
        && data.session_id.length > 0
        && perm
        && typeof perm.permission_id === "string"
        && perm.permission_id.length > 0
        && typeof perm.allow_option_id === "string"
        && perm.allow_option_id.length > 0
        && typeof perm.deny_option_id === "string"
        && perm.deny_option_id.length > 0
      );
      const opts = {
        body: data.body || "",
        tag: data.tag || (data.session_id ? `cockpit-idle-${data.session_id}` : "cockpit-push"),
        data: {
          sessionId: data.session_id || null,
          permission: hasActionablePerm
            ? {
              permission_id: perm.permission_id,
              allow_option_id: perm.allow_option_id,
              deny_option_id: perm.deny_option_id,
            }
            : null,
        },
      };
      if (hasActionablePerm) {
        opts.actions = [
          { action: "allow", title: "Allow once" },
          { action: "deny", title: "Deny" },
        ];
      }
      await self.registration.showNotification(title, opts);
    })()
  );
});

async function focusOrOpenSession(sessionId) {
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
}

self.addEventListener("notificationclick", (event) => {
  event.notification.close();
  const notifData = event.notification.data || {};
  const sessionId = notifData.sessionId || null;
  const perm = notifData.permission || null;
  event.waitUntil(
    (async () => {
      if ((event.action === "allow" || event.action === "deny") && sessionId && perm) {
        const chosenOptionId = event.action === "allow" ? perm.allow_option_id : perm.deny_option_id;
        try {
          const res = await fetch(
            `/api/v1/sessions/${encodeURIComponent(sessionId)}/acp/permissions/${encodeURIComponent(perm.permission_id)}`,
            {
              method: "POST",
              credentials: "same-origin",
              headers: { "Content-Type": "application/json" },
              body: JSON.stringify({ outcome: "selected", option_id: chosenOptionId }),
            }
          );
          if (res.ok || res.status === 404 || res.status === 409) {
            return;
          }
        } catch (_) {
        }
      }
      return focusOrOpenSession(sessionId);
    })()
  );
});
