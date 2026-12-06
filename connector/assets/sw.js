// ShiftVault Connector service worker: makes the dashboard installable.
// It deliberately caches nothing from /api (printer data and camera pictures are always live and private).
const SHELL = 'sv-shell-v1';
self.addEventListener('install', (e) => { self.skipWaiting(); });
self.addEventListener('activate', (e) => {
  e.waitUntil(caches.keys().then((ks) => Promise.all(ks.filter((k) => k !== SHELL).map((k) => caches.delete(k)))).then(() => self.clients.claim()));
});
self.addEventListener('fetch', (e) => {
  const url = new URL(e.request.url);
  if (e.request.method !== 'GET' || url.origin !== location.origin || url.pathname.startsWith('/api/')) return;
  if (e.request.mode === 'navigate') {
    // Always try the network; show a small offline note if the connector cannot be reached.
    e.respondWith(fetch(e.request).catch(() => new Response(
      '<!doctype html><meta name=viewport content="width=device-width,initial-scale=1"><body style="font:16px system-ui;background:#0f1115;color:#e8eaf0;text-align:center;padding:20vh 20px"><h2>Cannot reach your connector</h2><p style="color:#8b93a4">Check the Raspberry Pi / server is on and your internet link is up, then reopen.</p>',
      { headers: { 'Content-Type': 'text/html; charset=utf-8' } })));
  }
});
