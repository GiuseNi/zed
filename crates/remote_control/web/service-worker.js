"use strict";

// Without these, a new version of this file would wait until the app is fully closed.
self.addEventListener("install", () => self.skipWaiting());
self.addEventListener("activate", (event) => event.waitUntil(self.clients.claim()));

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
  event.waitUntil(openConversation(conversationId));
});

async function openConversation(conversationId) {
  const path = conversationId ? "/#/c/" + encodeURIComponent(conversationId) : "/";
  if (conversationId) await rememberConversation(conversationId);
  const windows = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
  if (!windows.length) return self.clients.openWindow(path);
  if (conversationId) windows[0].postMessage({ openConversation: conversationId });
  try {
    return await windows[0].focus();
  } catch (error) {
    return self.clients.openWindow(path);
  }
}

// iOS can bring the app forward on its start page, or drop the message to a suspended page, so
// the page also looks here when it opens or comes back on screen.
async function rememberConversation(conversationId) {
  try {
    const cache = await caches.open("zed-remote");
    await cache.put("/opened-conversation", new Response(JSON.stringify({ conversationId, at: Date.now() })));
  } catch (error) {
    console.error("cannot remember the conversation to open", error);
  }
}
