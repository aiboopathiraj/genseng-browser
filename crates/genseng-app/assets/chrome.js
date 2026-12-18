const $ = (id) => document.getElementById(id);
let state, bookmarkSignature = '', deferredBookmarks, lastActive;
const nodes = new Map();

async function send(action, value) {
  try {
    return await window.genseng.command(action, value);
  } catch (error) {
    $('status').textContent = `Action failed: ${error.message || 'Please retry.'}`;
    return false;
  }
}

document.querySelector('nav').addEventListener('mousedown', (event) => {
  if (event.button !== 0) return;
  if (event.target.closest('button, input, select, form')) return;
  send('dragWindow');
});

document.querySelectorAll('[data-action]').forEach((button) =>
  button.addEventListener('click', () => send(button.dataset.action))
);
$('addressForm').addEventListener('submit', (event) => {
  event.preventDefault();
  send('navigate', $('address').value);
});
$('find').addEventListener('input', () => send('findText', $('find').value));
$('bookmarks').addEventListener('change', () => {
  const value = $('bookmarks').value;
  if (value) send('navigate', value);
  $('bookmarks').value = '';
  if (deferredBookmarks) renderBookmarks(deferredBookmarks, true);
});
$('bookmarks').addEventListener('blur', () => {
  if (deferredBookmarks) renderBookmarks(deferredBookmarks, true);
});

const strip = $('tabs'), add = $('newTab');
add.addEventListener('click', () => send('new'));

function layoutTabs() {
  if (!state) return;
  const ids = state.tabs.map((t) => t.id);
  const layout = tabLayout(
    strip.clientWidth,
    ids,
    state.active,
    state.tabs.filter((t) => t.pinned).map((t) => t.id)
  );
  strip.classList.remove('compact');
  ids.forEach((id, index) => {
    const node = nodes.get(id);
    if (!node) return;
    node.item.hidden = false;
    node.item.style.flexBasis = layout.widths[index] + 'px';
    const tab = state.tabs[index];
    const presentation = tabPresentation(
      tab,
      layout.widths[index],
      !!node.icon.dataset.url && node.icon.dataset.failed !== 'true'
    );
    node.item.classList.toggle('icon-only', presentation.compact);
    node.item.classList.toggle('pinned', !!tab.pinned);
    node.text.hidden = !presentation.showTitle;
    node.icon.hidden = !presentation.showIcon;
    node.fallback.hidden = !presentation.showFallback;
  });

  if (lastActive !== state.active) {
    lastActive = state.active;
    nodes.get(state.active)?.item.scrollIntoView?.({ block: 'nearest', inline: 'nearest' });
  }
  $('allTabs').title = `All ${state.tabs.length} tabs${layout.hidden ? ' · ' + layout.hidden + ' more' : ''}`;
}

strip.addEventListener(
  'wheel',
  (event) => {
    if (event.ctrlKey || strip.scrollWidth <= strip.clientWidth || Math.abs(event.deltaX) >= Math.abs(event.deltaY)) return;
    event.preventDefault();
    strip.scrollLeft += event.deltaY * (event.deltaMode === 1 ? 28 : event.deltaMode === 2 ? strip.clientWidth : 1);
  },
  { passive: false }
);

let draggedTab = null, dropBefore = null, dragX = 0, dragScrollFrame;
function clearDropMarker() {
  strip.querySelectorAll('.drop-before,.drop-after').forEach((el) => el.classList.remove('drop-before', 'drop-after'));
}
function markDrop(x) {
  clearDropMarker();
  const others = [...strip.children].filter((el) => Number(el.dataset.tabId) !== draggedTab);
  const target = others.find((el) => {
    const r = el.getBoundingClientRect();
    return x < r.left + r.width / 2;
  });
  dropBefore = target ? Number(target.dataset.tabId) : null;
  if (target) target.classList.add('drop-before');
  else others.at(-1)?.classList.add('drop-after');
}
function dragScroll() {
  if (draggedTab === null) return;
  const r = strip.getBoundingClientRect();
  const delta = dragX < r.left + 36 ? -12 : dragX > r.right - 36 ? 12 : 0;
  if (delta) {
    strip.scrollLeft += delta;
    markDrop(dragX);
  }
  dragScrollFrame = requestAnimationFrame(dragScroll);
}
function endTabDrag() {
  cancelAnimationFrame(dragScrollFrame);
  draggedTab = null;
  clearDropMarker();
  strip.querySelectorAll('.dragging').forEach((el) => el.classList.remove('dragging'));
}
strip.addEventListener('dragstart', (event) => {
  const item = event.target.closest('.tab');
  if (!item || event.target.closest('.close')) {
    event.preventDefault();
    return;
  }
  draggedTab = Number(item.dataset.tabId);
  dragX = event.clientX;
  event.dataTransfer.effectAllowed = 'move';
  event.dataTransfer.setData('application/x-genseng-tab', String(draggedTab));
  item.classList.add('dragging');
  dragScrollFrame = requestAnimationFrame(dragScroll);
});
strip.addEventListener('dragover', (event) => {
  if (draggedTab === null) return;
  event.preventDefault();
  event.dataTransfer.dropEffect = 'move';
  dragX = event.clientX;
  markDrop(dragX);
});
strip.addEventListener('drop', (event) => {
  if (draggedTab === null) return;
  event.preventDefault();
  markDrop(event.clientX);
  const value = { id: draggedTab, beforeId: dropBefore };
  endTabDrag();
  send('reorderTab', value);
});
strip.addEventListener('dragleave', (event) => {
  if (!strip.contains(event.relatedTarget)) {
    cancelAnimationFrame(dragScrollFrame);
    clearDropMarker();
  }
});
strip.addEventListener('dragenter', () => {
  if (draggedTab !== null) {
    cancelAnimationFrame(dragScrollFrame);
    dragScrollFrame = requestAnimationFrame(dragScroll);
  }
});
document.addEventListener('dragend', endTabDrag);
window.addEventListener('blur', endTabDrag);
$('allTabs').addEventListener('click', () => send('allTabs'));
strip.addEventListener('keydown', (event) => {
  if (event.target !== strip || !state?.tabs?.length) return;
  const ids = state.tabs.map((t) => t.id), index = ids.indexOf(state.active);
  let next;
  if (event.key === 'ArrowLeft') next = ids[(index + ids.length - 1) % ids.length];
  if (event.key === 'ArrowRight') next = ids[(index + 1) % ids.length];
  if (event.key === 'Home') next = ids[0];
  if (event.key === 'End') next = ids.at(-1);
  if (next !== undefined) {
    event.preventDefault();
    send('select', next);
  }
});
new ResizeObserver(layoutTabs).observe(strip);

function renderTabs(tabs, active) {
  const keep = new Set(tabs.map((tab) => tab.id));
  for (const [id, node] of nodes) {
    if (!keep.has(id)) {
      node.item.remove();
      nodes.delete(id);
    }
  }
  tabs.forEach((tab, index) => {
    let node = nodes.get(tab.id);
    if (!node) {
      const item = document.createElement('div');
      item.dataset.tabId = String(tab.id);
      item.draggable = true;
      item.addEventListener('contextmenu', (event) => {
        event.preventDefault();
        send('tabMenu', tab.id);
      });
      item.addEventListener('auxclick', (event) => {
        if (event.button === 1) {
          event.preventDefault();
          send('close', tab.id);
        }
      });
      const label = document.createElement('button');
      label.className = 'label';
      label.addEventListener('click', () => send('select', tab.id));
      const close = document.createElement('button');
      close.className = 'close';
      close.textContent = '×';
      close.title = 'Close tab';
      close.addEventListener('click', () => send('close', tab.id));
      const icon = document.createElement('img');
      icon.className = 'favicon';
      icon.draggable = false;
      icon.alt = '';
      icon.referrerPolicy = 'no-referrer';
      const fallback = document.createElement('span');
      fallback.className = 'tab-fallback';
      fallback.setAttribute('aria-hidden', 'true');
      const text = document.createElement('span');
      text.className = 'tab-title';
      icon.addEventListener('error', () => {
        icon.dataset.failed = 'true';
        icon.hidden = true;
        fallback.hidden = false;
        layoutTabs();
      });
      icon.addEventListener('load', layoutTabs);
      label.append(icon, fallback, text);
      item.append(label, close);
      node = { item, label, close, icon, fallback, text };
      nodes.set(tab.id, node);
    }
    const selected = tab.id === active;
    node.item.classList.add('tab');
    node.item.classList.toggle('active', selected);
    node.item.classList.toggle('is-loading', !!tab.loading);
    node.label.title = (tab.title || 'New tab') + ' — ' + tab.url;
    node.label.setAttribute('aria-current', String(selected));
    const title = (tab.muted ? 'Muted · ' : '') + (tab.title || 'New tab');
    node.label.setAttribute('aria-label', (tab.loading ? 'Loading: ' : '') + title);
    node.label.setAttribute('aria-busy', String(!!tab.loading));
    node.text.textContent = title;
    const pdf = /\.pdf(?:$|[?#])/i.test(tab.url || '') || /\.pdf$/i.test(tab.title || '');
    const kind = tab.loading ? 'loading' : pdf ? 'document' : tab.url === 'genseng:home' ? 'home' : 'globe';
    if (node.fallback.dataset.kind !== kind) {
      node.fallback.dataset.kind = kind;
      node.fallback.classList.toggle('loading', kind === 'loading');
      node.fallback.replaceChildren();
      const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
      svg.setAttribute('viewBox', '0 0 16 16');
      svg.classList.add('icon');
      const shapes =
        kind === 'document'
          ? [['path', { d: 'M4 1h5l3 3v11H4z M9 1v4h3 M6 8h4 M6 11h4' }]]
          : kind === 'home'
            ? [['path', { d: 'M2 7l6-5 6 5 M4 6v8h8V6 M7 14V9h2v5' }]]
            : [['circle', { cx: 8, cy: 8, r: 6 }], ['path', { d: 'M2 8h12 M8 2c-4 4-4 8 0 12 M8 2c4 4 4 8 0 12' }]];
      for (const [tag, attrs] of shapes) {
        const e = document.createElementNS(svg.namespaceURI, tag);
        for (const [k, v] of Object.entries(attrs)) e.setAttribute(k, v);
        svg.append(e);
      }
      node.fallback.append(svg);
    }
    const iconURL = !tab.error && /^(https?:|data:image\/)/i.test(tab.favicon || '') ? tab.favicon : '';
    if (node.icon.dataset.url !== iconURL) {
      node.icon.dataset.url = iconURL;
      node.icon.dataset.failed = 'false';
      node.icon.hidden = !iconURL;
      node.fallback.hidden = !!iconURL;
      if (iconURL) node.icon.src = iconURL;
      else node.icon.removeAttribute('src');
    }
    node.icon.hidden = !!tab.loading || !iconURL || node.icon.dataset.failed === 'true';
    node.fallback.hidden = !node.icon.hidden;
    node.close.disabled = !!tab.closing;
    node.close.textContent = '×';
    node.close.setAttribute('aria-label', `Close ${tab.title || 'tab'}`);
    if ($('tabs').children[index] !== node.item) $('tabs').insertBefore(node.item, $('tabs').children[index] || null);
  });
}

function renderBookmarks(bookmarks, force = false) {
  const signature = JSON.stringify(bookmarks);
  if (signature === bookmarkSignature) return;
  if (!force && document.activeElement === $('bookmarks')) {
    deferredBookmarks = bookmarks;
    return;
  }
  const options = [new Option('Bookmarks', ''), ...bookmarks.map((b) => new Option(b.title, b.url))];
  $('bookmarks').replaceChildren(...options);
  bookmarkSignature = signature;
  deferredBookmarks = null;
}

window.genseng.subscribe((next) => {
  state = next;
  document.body.classList.toggle('sidebar-open', !!next.sidebarOpen);
  document.body.classList.toggle('private', !!next.privateMode);
  $('sidebarToggle').setAttribute('aria-expanded', String(!!next.sidebarOpen));
  $('sidebarToggle').classList.toggle('selected', !!next.sidebarOpen);
  $('sidebar').hidden = !next.sidebarOpen;
  $('historyPanel').hidden = !next.historyOpen;
  $('settingsPanel').hidden = !next.settingsOpen;
  if (next.settings) {
    for (const key of ['searchEngine', 'appearance']) {
      if (document.activeElement !== $(key)) $(key).value = next.settings[key];
    }
    $('restoreSession').checked = next.settings.restoreSession;
    const seLabel = next.settings.searchEngine === 'duckduckgo' ? 'DuckDuckGo' : next.settings.searchEngine === 'bing' ? 'Bing' : 'Google';
    $('address').placeholder = `Search ${seLabel} or enter an address`;
  }
  $('privateBadge').hidden = !next.privateMode;
  renderGroups(next);
  if (next.historyOpen) renderHistory();
  const running = next.downloads.filter((d) => d.active).length;
  $('downloadCount').hidden = !running;
  $('downloadCount').textContent = String(running);
  $('downloadsButton').title = running ? `Downloads · ${running} in progress` : 'Downloads (⌘⇧J)';
  $('stopAgent').hidden = !next.agentEnabled;
  $('live').textContent = `${next.live} live · ${next.tabs.length} tabs`;
  $('economy').classList.toggle('enabled', next.economy);
  $('economy').setAttribute('aria-pressed', String(next.economy));
  if (document.activeElement !== $('address')) $('address').value = next.url === 'genseng:home' ? '' : next.url;
  $('addressForm').classList.toggle('is-loading', !!next.loading);
  $('back').disabled = !next.back;
  $('forward').disabled = !next.forward;
  $('reloadIcon').setAttribute('href', next.loading ? '#i-stop' : '#i-reload');
  const active = next.tabs.find((t) => t.id === next.active), download = next.downloads[0];
  $('status').textContent =
    (next.capturing ? 'Recording compatibility · ' : '') +
    (active?.error || (next.loading ? 'Loading…' : next.message) + (download ? ` · ${download.name}: ${download.state}` : ''));
  renderTabs(next.tabs, next.active);
  renderBookmarks(next.bookmarks);
  layoutTabs();
});

window.genseng.onFocus(() => {
  $('address').focus();
  $('address').select();
});
window.genseng.onFind(() => {
  $('find').hidden = false;
  $('find').focus();
  $('find').select();
});
$('find').addEventListener('keydown', (event) => {
  if (event.key === 'Escape') {
    $('find').value = '';
    $('find').hidden = true;
    send('findText', '');
    $('address').focus();
  }
});

send('state');

let groupSignature = '';
function renderGroups(next) {
  const signature = JSON.stringify([next.groups, next.activeGroup]);
  if (signature === groupSignature) return;
  groupSignature = signature;
  $('groupList').replaceChildren(
    ...(next.groups || []).map((g) => {
      const row = document.createElement('div');
      row.className = 'group-row';
      const button = document.createElement('button');
      const groupIcon = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
      groupIcon.setAttribute('viewBox', '0 0 16 16');
      groupIcon.setAttribute('aria-hidden', 'true');
      groupIcon.classList.add('icon');
      const shape = document.createElementNS(groupIcon.namespaceURI, 'path');
      shape.setAttribute('d', 'M2 3.5h5l1.5 2H14v8H2z');
      groupIcon.append(shape);
      const name = document.createElement('span');
      name.textContent = g.name;
      button.append(groupIcon, name);
      button.classList.toggle('selected', g.id === next.activeGroup);
      button.setAttribute('aria-pressed', String(g.id === next.activeGroup));
      button.addEventListener('click', () => send('selectGroup', g.id));
      button.addEventListener('dragover', (event) => {
        if (draggedTab !== null) {
          event.preventDefault();
          event.dataTransfer.dropEffect = 'move';
        }
      });
      button.addEventListener('drop', (event) => {
        if (draggedTab !== null) {
          event.preventDefault();
          const id = draggedTab;
          endTabDrag();
          send('moveToGroup', { id, groupId: g.id });
        }
      });
      const edit = document.createElement('button');
      edit.textContent = '…';
      edit.className = 'group-options';
      edit.setAttribute('aria-label', 'Edit ' + g.name);
      edit.title = 'Rename or delete ' + g.name;
      edit.addEventListener('click', () => {
        $('groupId').value = g.id;
        $('groupName').value = g.name;
        $('deleteGroup').hidden = g.id === 'default';
        $('groupEditor').hidden = false;
        $('groupName').focus();
      });
      row.append(button, edit);
      return row;
    })
  );
}

$('addGroup').addEventListener('click', () => {
  $('groupId').value = '';
  $('groupName').value = '';
  $('deleteGroup').hidden = true;
  $('groupEditor').hidden = false;
  $('groupName').focus();
});
$('groupEditor').addEventListener('submit', (event) => {
  event.preventDefault();
  const id = $('groupId').value, name = $('groupName').value.trim();
  if (!name) return;
  send(id ? 'renameGroup' : 'createGroup', id ? { id, name } : name);
  $('groupEditor').hidden = true;
});
$('cancelGroup').addEventListener('click', () => {
  $('groupEditor').hidden = true;
});
$('deleteGroup').addEventListener('click', () => {
  send('deleteGroup', $('groupId').value);
  $('groupEditor').hidden = true;
});

function renderHistory() {
  const query = $('historySearch').value.toLocaleLowerCase();
  const rows = (state?.history || []).filter((r) => (r.title + ' ' + r.url).toLocaleLowerCase().includes(query)).slice(0, 100);
  $('historyResults').replaceChildren(
    ...rows.map((r) => {
      const row = document.createElement('div');
      row.className = 'history-row';
      const link = document.createElement('button');
      link.textContent = r.title + ' — ' + r.url;
      link.title = new Date(r.time).toLocaleString();
      link.addEventListener('click', () => {
        send('new', r.url);
        send('history');
      });
      const remove = document.createElement('button');
      remove.textContent = '×';
      remove.setAttribute('aria-label', 'Remove ' + r.title + ' from history');
      remove.addEventListener('click', () => send('deleteHistory', r.url));
      row.append(link, remove);
      return row;
    })
  );
  $('historyEmpty').hidden = rows.length > 0;
}
$('historySearch').addEventListener('input', renderHistory);

for (const key of ['searchEngine', 'appearance']) {
  $(key).addEventListener('change', () => send('updateSettings', { [key]: $(key).value }));
}
$('restoreSession').addEventListener('change', () => send('updateSettings', { restoreSession: $('restoreSession').checked }));
