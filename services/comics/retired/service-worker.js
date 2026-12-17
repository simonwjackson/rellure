// Replace the old root-scoped reader on its next online update. No fetch
// handler, cache eviction, database deletion, or forced tab navigation.
self.addEventListener("install", event => event.waitUntil(self.skipWaiting()))
self.addEventListener("activate", event => event.waitUntil(self.registration.unregister()))
