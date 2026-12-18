(function () {
  const stateListeners = new Set();
  const focusListeners = new Set();
  const findListeners = new Set();

  window.__gensengEmit = function (channel, payload) {
    if (channel === 'state') {
      for (const fn of stateListeners) fn(payload);
    } else if (channel === 'focus') {
      for (const fn of focusListeners) fn();
    } else if (channel === 'find') {
      for (const fn of findListeners) fn();
    }
  };

  window.genseng = {
    onFocus(cb) {
      focusListeners.add(cb);
    },
    onFind(cb) {
      findListeners.add(cb);
    },
    async command(action, value) {
      const handler = window.webkit?.messageHandlers?.genseng;
      if (!handler) throw new Error('Browser bridge unavailable');
      const raw = await handler.postMessage(JSON.stringify({ scope: 'chrome', action, value }));
      if (typeof raw === 'string' && raw.length) {
        return JSON.parse(raw);
      }
      return raw;
    },
    subscribe(cb) {
      stateListeners.add(cb);
      return () => stateListeners.delete(cb);
    },
  };
})();
