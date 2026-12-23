"use strict";

// Zed sends a notification only when the page is not open, and iOS revokes subscriptions that
// receive pushes without a visible notification, so every push is shown.
self.addEventListener("push", (event) => {
  let data = {};
  try {
    data = event.data ? event.data.json() : {};
  } catch (error) {
    data = {};
  }
  const title = typeof data.title === "string" && data.title ? data.title : "Zed";
  const body = typeof data.body === "string" ? data.body : "";
  const conversationId = typeof data.conversation_id === "string" ? data.conversation_id : "";
  event.waitUntil(
    self.registration.showNotification(title, {
      body,
      tag: conversationId || "zed",
      icon: "/icon.svg",
      data: { conversationId },
    })
  );
});

self.addEventListener("notificationclick", (event) => {
  event.notification.close();
  const conversationId = (event.notification.data && event.notification.data.conversationId) || "";
  const path = conversationId ? "/#/c/" + encodeURIComponent(conversationId) : "/";
  event.waitUntil(
    self.clients.matchAll({ type: "window", includeUncontrolled: true }).then((windows) => {
      for (const client of windows) {
        if ("focus" in client) {
          if ("navigate" in client) {
            return client.navigate(path).then((navigated) => (navigated || client).focus());
          }
          return client.focus();
        }
      }
      return self.clients.openWindow(path);
    })
  );
});
