(function () {
  const listeners = new Set();
  window.__gensengDownloadsEmit = function (payload) {
    for (const fn of listeners) fn(payload);
  };
  window.downloads = {
    async command(action, id) {
      const handler = window.webkit?.messageHandlers?.genseng;
      if (!handler) throw new Error('Downloads bridge unavailable');
      const raw = await handler.postMessage(JSON.stringify({ scope: 'downloads', action, id }));
      if (typeof raw === 'string' && raw.length) {
        return JSON.parse(raw);
      }
      return raw;
    },
    subscribe(cb) {
      listeners.add(cb);
      return () => listeners.delete(cb);
    },
  };
})();
