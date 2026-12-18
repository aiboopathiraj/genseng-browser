const list = document.getElementById('list'), nodes = new Map();
async function command(action, id) {
  try {
    const result = await window.downloads.command(action, id);
    document.getElementById('feedback').textContent = result?.error || '';
    return result;
  } catch {
    document.getElementById('feedback').textContent = 'Action failed. Please try again.';
  }
}
const bytes = (n) => (n >= 1048576 ? (n / 1048576).toFixed(1) + ' MB' : n >= 1024 ? (n / 1024).toFixed(0) + ' KB' : Math.max(0, n || 0) + ' bytes');
function render(records) {
  const keep = new Set(records.map((r) => r.id));
  for (const [id, n] of nodes) if (!keep.has(id)) { n.row.remove(); nodes.delete(id); }
  records.forEach((record, index) => {
    let n = nodes.get(record.id);
    if (!n) {
      const row = document.createElement('article');
      row.className = 'download';
      row.dataset.downloadId = record.id;
      const icon = document.createElement('span');
      icon.className = 'file-icon';
      icon.textContent = '↓';
      icon.setAttribute('aria-hidden', 'true');
      const details = document.createElement('div');
      details.className = 'details';
      const name = document.createElement('div');
      name.className = 'name';
      const description = document.createElement('div');
      description.className = 'description';
      const progress = document.createElement('progress');
      progress.max = 1;
      progress.setAttribute('aria-label', 'Download progress');
      const actions = document.createElement('div');
      actions.className = 'actions';
      const buttons = {};
      for (const [action, label] of [['open', 'Open'], ['reveal', 'Show in Finder'], ['pause', 'Pause'], ['resume', 'Resume'], ['cancel', 'Cancel']]) {
        const b = document.createElement('button');
        b.className = action;
        b.textContent = label;
        b.addEventListener('click', () => command(action, record.id));
        actions.append(b);
        buttons[action] = b;
      }
      name.addEventListener('dblclick', () => {
        if (!buttons.open.disabled && !buttons.open.hidden) command('open', record.id);
      });
      details.append(name, description, progress, actions);
      row.append(icon, details);
      n = { row, name, description, progress, buttons };
      nodes.set(record.id, n);
    }
    n.name.textContent = record.name;
    n.name.title = record.name;
    n.description.textContent = record.missing
      ? 'File moved or deleted'
      : record.state === 'completed'
        ? bytes(record.bytes) + ' · Complete'
        : `${record.state[0].toUpperCase() + record.state.slice(1)} · ${bytes(record.bytes)}${record.total ? ' of ' + bytes(record.total) : ''}`;
    n.progress.hidden = !record.active;
    if (record.total > 0) n.progress.value = Math.min(1, record.bytes / record.total);
    else n.progress.removeAttribute('value');
    for (const action of ['open', 'reveal']) {
      n.buttons[action].hidden = record.active;
      n.buttons[action].disabled = !record.canOpen;
    }
    n.buttons.pause.hidden = !record.active || record.state !== 'downloading';
    n.buttons.resume.hidden = !record.active || !['paused', 'interrupted'].includes(record.state);
    n.buttons.resume.disabled = !record.resumable;
    n.buttons.cancel.hidden = !record.active;
    if (list.children[index] !== n.row) list.insertBefore(n.row, list.children[index] || null);
  });
  document.getElementById('empty').hidden = records.length > 0;
  document.getElementById('clear').disabled = !records.some((r) => !r.active);
}
window.downloads.subscribe(render);
document.getElementById('clear').addEventListener('click', () => command('clear'));
document.getElementById('folder').addEventListener('click', () => command('folder'));
command('state');
