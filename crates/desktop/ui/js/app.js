import { activityView } from './activity.js';
import { api, message } from './api.js';
import {
  addHostDialog, confirmDialog, credentialDialog, editHostDialog,
} from './dialogs.js';
import { closeMenu, h, icon, replace, toast } from './dom.js';
import { emptyHostsView, hostsView } from './hosts.js';
import { setLanguage, t, windows } from './i18n.js';
import { importView } from './import.js';
import { environmentReady, settingsView } from './settings.js';

const state = {
  view: 'hosts',
  overview: null,
  settings: null,
  loadError: null,
  selected: null,
  filter: { tag: null, query: '' },
  checking: new Set(),
  opening: new Set(),
  checkResults: {},
  running: new Map(),
  history: [],
  activity: { filter: 'all', caller: null, host: null },
  // Each source keeps its own preview and selection, so switching between them loses nothing.
  import: {
    source: 'openssh',
    path: '',
    sources: Object.fromEntries(['openssh', 'tailscale'].map((s) => [s, { preview: null, selected: new Set(), error: null }])),
    applying: false,
  },
  // Background reachability per host: { reachable, via_jump, at, failures }.
  reach: {},
};

// The last theme is cached so the window does not flash light before settings load.
function cachedTheme(theme) {
  try {
    if (theme) localStorage.setItem('theme', theme);
    return localStorage.getItem('theme') ?? 'system';
  } catch {
    return theme ?? 'system';
  }
}
function applyTheme(theme) {
  if (theme === 'system') delete document.documentElement.dataset.theme;
  else document.documentElement.dataset.theme = theme;
  cachedTheme(theme);
  api.setTheme(theme === 'system' ? null : theme).catch(() => {});
}
function applySettings(settings) {
  setLanguage(settings.language);
  applyTheme(settings.theme);
}

async function refresh() {
  try {
    state.overview = await api.overview();
    state.loadError = null;
    if (!state.overview.hosts.some((v) => v.id === state.selected)) state.selected = state.overview.hosts[0]?.id ?? null;
  } catch (e) {
    state.loadError = message(e);
  }
  render();
}

async function loadSettings() {
  try {
    state.settings = await api.settingsGet();
    applySettings(state.settings.settings);
  } catch (e) {
    toast(message(e));
  }
}

// Every host is probed when the window opens or comes back, then every 5 minutes while it is in front.
// A host that keeps failing is probed less often, up to every 40 minutes, until it answers again.
const PROBE_EVERY = 5 * 60 * 1000;
let probing = false;
async function probe(force = false) {
  const hosts = state.overview?.hosts ?? [];
  if (probing || document.hidden || !hosts.length) return;
  const now = Date.now();
  const due = hosts.filter((v) => {
    const r = state.reach[v.id];
    return force || !r || now - new Date(r.at).getTime() >= PROBE_EVERY * 2 ** Math.min(r.failures, 3);
  }).map((v) => v.id);
  if (!due.length) return;
  probing = true;
  try {
    const at = new Date().toISOString();
    for (const r of await api.probe(due)) {
      const before = state.reach[r.host_id];
      state.reach[r.host_id] = { ...r, at, failures: r.reachable ? 0 : (before?.failures ?? 0) + 1 };
    }
  } catch {
    // The probe only reads the catalog; a failure here leaves the last known states in place.
  } finally {
    probing = false;
  }
  if (idle()) render();
}
setInterval(() => probe(), 60 * 1000);
document.addEventListener('visibilitychange', () => probe(true));
window.addEventListener('online', () => probe(true));

async function loadHistory() {
  try {
    state.history = await api.history(300);
  } catch (e) {
    toast(message(e));
  }
}

const actions = {
  render,
  async navigate(view) {
    // A menu belongs to the page it was opened on.
    closeMenu();
    // The page arrives with its records instead of drawing empty first, unless reading them is slow.
    const loading = { activity: loadHistory, settings: loadSettings }[view]?.();
    if (loading) await Promise.race([loading, new Promise((done) => { setTimeout(done, 250); })]);
    state.view = view;
    render();
    if (loading) { await loading; render(); }
    if (view === 'import') {
      for (const [source, s] of Object.entries(state.import.sources)) if (!s.preview) actions.loadImport(source);
    }
    if (view === 'hosts') refresh();
  },
  select(id) { state.selected = id; render(); },
  async check(view) {
    state.checking.add(view.id);
    state.running.set(view.id, { kind: 'check', hostName: view.name, startedAt: new Date().toISOString() });
    delete state.checkResults[view.id];
    render();
    try {
      const result = await api.check(view.id);
      state.checkResults[view.id] = result;
      if (result.status === 'succeeded') toast(t('{name} 可以连接', { name: view.name }));
    } catch (e) {
      state.checkResults[view.id] = { status: 'needs_interaction', error: message(e), stderr: '' };
    } finally {
      state.checking.delete(view.id);
      state.running.delete(view.id);
    }
    await refresh();
  },
  async terminal(view) {
    state.opening.add(view.id);
    render();
    try {
      await api.openTerminal(view.id);
    } catch (e) {
      toast(message(e));
    } finally {
      state.opening.delete(view.id);
      render();
    }
  },
  async trust(view) {
    const ok = await confirmDialog({
      title: t('信任 {name} 的新身份？', { name: view.name }),
      body: t('只在你知道服务器重装过系统、换过机器或地址时这样做。之后会记录它现在的密钥。'),
      confirmLabel: t('信任新身份'),
    });
    if (!ok) return;
    try {
      await api.trustReset(view.id);
    } catch (e) {
      toast(message(e));
      return;
    }
    await actions.check(view);
  },
  credential: (view, purpose) => credentialDialog(view, purpose, refresh),
  edit: (view) => editHostDialog(view, async () => { delete state.reach[view.id]; await refresh(); probe(); }),
  add: () => addHostDialog(async (host) => { state.selected = host.id; state.view = 'hosts'; await refresh(); probe(); }),
  copyCommand: (view) => navigator.clipboard.writeText(`ssh-manager connect ${view.name}`)
    .then(() => toast(t('已复制连接命令'))),
  async clearIssues(view) {
    const ok = await confirmDialog({ title: t('确认已处理这些配置？'), body: t('确认后可以连接。如果配置仍不完整，连接可能失败。'), confirmLabel: t('确认') });
    if (!ok) return;
    await api.hostClearIssues(view.id).catch((e) => toast(message(e)));
    refresh();
  },
  async remove(view) {
    const ok = await confirmDialog({
      title: t('删除 {name}？', { name: view.name }),
      body: t('会同时删除为它保存的密码和密钥密码。操作记录会保留。'),
      confirmLabel: t('删除'),
    });
    if (!ok) return;
    try {
      await api.hostRemove(view.id);
      toast(t('已删除 {name}', { name: view.name }));
    } catch (e) {
      toast(message(e));
    }
    refresh();
  },
  selectImportSource(source) {
    state.import.source = source;
    render();
  },
  async loadImport(source) {
    const imp = state.import;
    const s = imp.sources[source];
    s.error = null;
    s.preview = null;
    render();
    try {
      s.preview = await api.importPreview(source, source === 'openssh' ? imp.path || null : null);
      const existing = new Set(s.preview.existing);
      s.selected = new Set(s.preview.plan.hosts.map((x) => x.name).filter((name) => !existing.has(name)));
    } catch (e) {
      s.error = message(e);
    }
    render();
  },
  async applyImport() {
    const imp = state.import;
    const s = imp.sources[imp.source];
    imp.applying = true;
    render();
    try {
      const count = await api.importApply(imp.source, imp.source === 'openssh' ? imp.path || null : null, [...s.selected]);
      toast(t('已导入 {n} 台主机', { n: count }));
      // The other source may list the same names, so both read the catalog again next time.
      for (const other of Object.values(imp.sources)) other.preview = null;
      state.view = 'hosts';
      await refresh();
    } catch (e) {
      s.error = message(e);
    } finally {
      imp.applying = false;
      render();
    }
  },
  async saveSettings(next) {
    state.settings.settings = next;
    applySettings(next);
    render();
    try {
      await api.settingsSet(next);
    } catch (e) {
      toast(message(e));
      await loadSettings();
      render();
    }
  },
  revealDataDir: () => api.revealDataDir().catch((e) => toast(message(e))),
};

function navItem(view, label, iconName, extra) {
  const current = state.view === view;
  return h('button', {
    type: 'button', class: 'nav-item', title: label, 'aria-current': current ? 'page' : null,
    onclick: () => { if (!current) actions.navigate(view); },
  },
  // The selection is an element of its own so it can slide from the previous page's item (see render).
  current && h('span', { class: 'nav-selection', 'aria-hidden': 'true' }),
  icon(iconName, 15), h('span', { class: 'grow label ellipsis' }, label), extra);
}

function hostFilters() {
  const tags = [...new Set((state.overview?.hosts ?? []).flatMap((v) => v.tags))].sort();
  if (!tags.length) return null;
  return h('div', { class: 'stack nav-filters', style: 'gap: 6px' },
    h('div', { class: 'nav-label', style: 'padding-bottom: 0' }, t('标签')),
    h('div', { class: 'tag-list' }, tags.map((tag) => h('button', {
      type: 'button', class: 'tag', 'aria-pressed': String(state.filter.tag === tag),
      onclick: () => { state.filter.tag = state.filter.tag === tag ? null : tag; render(); },
    }, tag))));
}

// In a narrow window the sidebar floats over the content: hovering the toolbar button opens it,
// leaving both closes it, and clicking the button toggles it for keyboard and trackpad users.
let closeTimer;
let openedAt = 0;
function setSidebar(open) {
  clearTimeout(closeTimer);
  const app = document.querySelector('.app');
  if (open && !app?.classList.contains('nav-open')) openedAt = Date.now();
  app?.classList.toggle('nav-open', open);
}
const closeSoon = () => { clearTimeout(closeTimer); closeTimer = setTimeout(() => setSidebar(false), 250); };
window.addEventListener('sidebar', (e) => {
  const open = !!document.querySelector('.app.nav-open');
  // Moving onto the button already opened it; the click that follows must not close it again.
  if (e.detail === 'toggle') setSidebar(!open || Date.now() - openedAt < 800);
  if (e.detail === 'hover') setSidebar(true);
  if (e.detail === 'leave') closeSoon();
});
document.addEventListener('keydown', (e) => { if (e.key === 'Escape') setSidebar(false); });
document.addEventListener('pointerdown', (e) => {
  if (document.querySelector('.app.nav-open') && !e.target.closest('.nav, .sidebar-toggle')) setSidebar(false);
});

function nav() {
  const o = state.overview;
  const running = state.running.size;
  const healthy = o ? !!o.ssh_version && o.credential_helper_available : true;
  return h('nav', {
    class: 'nav', 'aria-label': t('主导航'),
    onmouseenter: () => clearTimeout(closeTimer), onmouseleave: closeSoon,
  },
  // The window's traffic lights sit here on macOS; Windows shows the app's name, as its title bar would.
  // Either way the strip also drags the window.
  h('div', { class: 'nav-top', 'data-tauri-drag-region': true },
    windows && h('span', { class: 'brand-mark', 'data-tauri-drag-region': true }, icon('terminal', 12, 2.4)),
    windows && h('span', { class: 'brand-name', 'data-tauri-drag-region': true }, 'ssh-manager')),
  h('div', { class: 'nav-group' },
    navItem('hosts', t('主机'), 'server', o && h('span', { class: 'nav-count' }, o.hosts.length)),
    navItem('activity', t('活动'), 'activity', running > 0 && h('span', { class: 'nav-badge' }, running)),
    navItem('import', t('导入'), 'import')),
  state.view === 'hosts' && hostFilters(),
  h('div', { class: 'nav-group nav-bottom' },
    !(healthy && environmentReady(state.settings)) && h('button', {
      type: 'button', class: 'nav-item warn', title: t('环境需要处理'), onclick: () => actions.navigate('settings'),
    }, icon('alert', 15), h('span', { class: 'grow label ellipsis' }, t('环境需要处理'))),
    navItem('settings', t('设置'), 'settings')));
}

function content() {
  if (state.loadError) {
    return h('div', { class: 'main' }, h('div', { class: 'empty', style: 'margin: auto' },
      h('div', { class: 'empty-title' }, t('无法读取主机库')),
      h('p', null, state.loadError),
      h('button', { type: 'button', class: 'btn', onclick: refresh }, t('重试'))));
  }
  if (!state.overview) return h('div', { class: 'main' });
  switch (state.view) {
    case 'activity': return activityView(state, actions);
    case 'import': return importView(state, actions);
    case 'settings': return state.settings ? settingsView(state, actions) : h('div', { class: 'main' });
    default: return state.overview.hosts.length ? hostsView(state, actions) : emptyHostsView(actions);
  }
}

// Each pane scrolls on its own; a refresh must not jump any of them back to the top.
const PANES = ['.nav', '.host-list', '.host-detail', '.main-body'];
// Motion follows Windows 11: a new page rises into place while the old one is simply gone, the sidebar's
// selection slides to the new item, and another host's details fade in. A redraw of the same page and
// the same host stays still, and nothing moves when the system asks for reduced motion.
const EASE = 'cubic-bezier(0.1, 0.9, 0.2, 1)';
const still = () => matchMedia('(prefers-reduced-motion: reduce)').matches;
function render() {
  const app = document.getElementById('app');
  const sameView = app.dataset.view === state.view;
  const sameHost = app.dataset.host === String(state.selected);
  const scroll = PANES.map((selector) => app.querySelector(selector)?.scrollTop ?? 0);
  const selection = app.querySelector('.nav-selection')?.getBoundingClientRect();
  replace(app, h('div', { class: 'app' }, nav(), content()));
  const firstDraw = !app.dataset.view;
  app.dataset.view = state.view;
  app.dataset.host = String(state.selected);
  PANES.forEach((selector, i) => {
    const pane = app.querySelector(selector);
    if (pane && (sameView || selector === '.nav')) pane.scrollTop = scroll[i];
  });
  if (firstDraw || still()) return;
  if (!sameView) {
    app.querySelector('.main')?.animate(
      [{ opacity: 0, transform: 'translateY(16px)' }, { opacity: 1, transform: 'none' }],
      { duration: 260, easing: EASE },
    );
    const moved = app.querySelector('.nav-selection');
    if (selection && moved) {
      const now = moved.getBoundingClientRect();
      moved.animate(
        [{ transform: `translateY(${selection.top - now.top}px)` }, { transform: 'none' }],
        { duration: 280, easing: EASE },
      );
    }
  } else if (!sameHost && state.view === 'hosts') {
    app.querySelector('.host-detail')?.animate(
      [{ opacity: 0, transform: 'translateY(6px)' }, { opacity: 1, transform: 'none' }],
      { duration: 180, easing: EASE },
    );
  }
}

// Agents and the CLI change the same catalog; pick up their work while the window is idle.
function idle() {
  // A redraw replaces the focused field, which would also close an open dropdown and drop the choice.
  return !document.querySelector('dialog[open], .app.nav-open, .menu')
    && !(document.activeElement instanceof HTMLInputElement || document.activeElement instanceof HTMLSelectElement);
}
setInterval(async () => {
  if (!idle() || document.hidden) return;
  if (state.view === 'activity') { await loadHistory(); render(); }
  if (state.view === 'hosts') refresh();
}, 10000);
window.addEventListener('focus', () => { if (idle()) refresh(); probe(); });

// The two systems lay out the title bar and controls differently; styles.css keys on this.
document.documentElement.dataset.platform = windows ? 'windows' : 'mac';
applyTheme(cachedTheme());
await loadSettings();
await refresh();
probe(true);
