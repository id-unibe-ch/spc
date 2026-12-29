// spc-gui frontend: sidebar of lists, paged ticket list, and the detail view. Ticket data
// and every write go through backend commands; this file only presents them.

import { imageUrl, invoke, listen, message } from './api.js';
import { $, h, replace, typing } from './dom.js';
import { groupHeading } from './grouping.js';
import * as dialogs from './prompts.js';

/** @typedef {{ keyword: string, label: string, marker: string }} Attention */
/** @typedef {{ kind: string, number: string, shortDescription: string, state: string, cells: Record<string, string>, attention: Attention | null }} Row */
/** @typedef {{ available: { id: string, label: string }[], shown: string[], defaults: string[] }} ColumnSetInfo */
/** @typedef {{ id: string, noun: string, plural: string, readOnly: boolean, create: boolean, reply: boolean, categorize: boolean, resolve: boolean, watchers: boolean, images: boolean, changeProcess: boolean, createChange: boolean, createIncident: boolean, createTask: boolean, sortColumns: string[] }} KindInfo */
/** @typedef {{ index: number, label: string, source: string, kind: string | null, saved: boolean, sort: { column: string, descending: boolean }, includeInactive: boolean }} SourceInfo */

const state = {
  /** @type {Map<string, KindInfo>} */
  kinds: new Map(),
  /** @type {SourceInfo[]} */
  sources: [],
  /** @type {SourceInfo | null} */
  source: null,
  /** @type {{ tickets: ColumnSetInfo, outages: ColumnSetInfo } | null} */
  columns: null,
  /** Per-source list parameters, kept while the app runs. */
  params: new Map(),
  /** @type {Row[]} */
  rows: [],
  exhausted: false,
  loading: false,
  listGeneration: 0,
  selected: -1,
  /** @type {any} */
  detail: null,
  detailCurrent: false,
  detailRequest: 0,
  view: localStorage.getItem('view') === 'full' ? 'full' : 'conversation',
  portal: '',
  actionRunning: '',
  lightbox: { index: 0 },
};

const COLUMN_LABELS = {
  number: 'Number',
  short_description: 'Short description',
  state: 'State',
  priority: 'Priority',
  assignment_group: 'Group',
  assigned_to: 'Assigned to',
};

/** Default widths in pixels; the short description takes the remaining room. */
const COLUMN_WIDTHS = {
  number: 115,
  type: 100,
  attention: 26,
  priority: 110,
  state: 110,
  requester: 160,
  caller: 140,
  'opened-by': 140,
  'created-by': 140,
  'assignment-group': 150,
  'assigned-to': 140,
  begin: 140,
  end: 140,
  'configuration-item': 160,
};

/**
 * Ticket actions: TUI key, label, and whether a kind offers it.
 * @type {{ id: string, key: string, label: string, needs?: (kind: KindInfo) => boolean, change?: boolean }[]}
 */
const ACTIONS = [
  { id: 'work-note', key: 'w', label: 'Work note' },
  { id: 'reply', key: 'R', label: 'Reply', needs: (k) => k.reply },
  { id: 'remind-me', key: 'M', label: 'Remind me' },
  { id: 'resolve', key: 'x', label: 'Resolve', needs: (k) => k.resolve },
  { id: 'categorize', key: 'c', label: 'Categorize', needs: (k) => k.categorize },
  { id: 'assignment-group', key: 'g', label: 'Group' },
  { id: 'assigned-to', key: 'a', label: 'Assignee' },
  { id: 'assign-to-me', key: 'A', label: 'Assign to me' },
  { id: 'watch', key: 'W', label: 'Watch lists', needs: (k) => k.watchers },
  { id: 'create-task', key: 'T', label: 'New task', needs: (k) => k.createTask },
  { id: 'create-incident', key: 'I', label: 'New incident', needs: (k) => k.createIncident },
  { id: 'create-change', key: 'C', label: 'New change', needs: (k) => k.createChange },
  { id: 'transition', key: 't', label: 'Transition', needs: (k) => k.changeProcess },
  { id: 'work-start', key: 'S', label: 'Start work', needs: (k) => k.changeProcess },
  { id: 'work-finish', key: 'F', label: 'Finish work', needs: (k) => k.changeProcess },
  { id: 'plan', key: 'p', label: 'Plans', needs: (k) => k.changeProcess },
  { id: 'schedule', key: 'd', label: 'Schedule', needs: (k) => k.changeProcess },
];

// ---------------------------------------------------------------------------------------
// Status, toasts, banners

function setStatus(text) {
  $('status').textContent = text;
}

function setActivity(text) {
  const activity = $('activity');
  if (text) replace(activity, h('span', { class: 'spinner' }), text);
  else replace(activity);
}

/**
 * @param {string} text
 * @param {'info' | 'warning' | 'error' | 'success'} [level]
 */
function toast(text, level = 'info') {
  const element = h('div', { class: `toast ${level}`, role: level === 'error' ? 'alert' : 'status' }, text);
  element.addEventListener('click', () => element.remove());
  $('toasts').append(element);
  setTimeout(() => element.remove(), level === 'error' ? 12000 : 6000);
}

const shownBanners = new Set();

/** Persistent message in the header until dismissed. */
function banner(text, level = 'warning') {
  if (!text || shownBanners.has(text)) return;
  shownBanners.add(text);
  const element = h(
    'div',
    { class: `banner ${level}`, title: text },
    h('span', null, text),
    h(
      'button',
      {
        class: 'ghost',
        title: 'Dismiss',
        onclick: () => {
          shownBanners.delete(text);
          element.remove();
        },
      },
      '✕',
    ),
  );
  $('banners').append(element);
}

// ---------------------------------------------------------------------------------------
// Session

async function bootstrap() {
  try {
    showSession(await invoke('bootstrap'));
  } catch (error) {
    showLogin(message(error));
  }
}

function showSession(session) {
  state.kinds = new Map(session.kinds.map((kind) => [kind.id, kind]));
  if (!session.loggedIn) {
    showLogin(session.warnings.join('\n'));
    return;
  }
  state.portal = session.portal ?? '';
  localStorage.setItem('portal', state.portal);
  $('login').hidden = true;
  $('app').hidden = false;
  $('user').textContent = session.user ?? '';
  const build = $('build');
  build.textContent = session.build ? `build ${session.build}` : `spc ${session.version}`;
  build.title = `spc-gui ${session.version}`;
  for (const warning of session.warnings) banner(warning);
  loadColumns().then(loadSources).catch((error) => toast(message(error), 'error'));
  checkUpdate();
}

function showLogin(error = '') {
  $('app').hidden = true;
  $('login').hidden = false;
  const url = /** @type {HTMLInputElement} */ ($('login-url'));
  url.value ||= localStorage.getItem('portal') ?? '';
  const errorBox = $('login-error');
  errorBox.textContent = error;
  errorBox.hidden = !error;
  url.focus();
}

function setupLogin() {
  const url = /** @type {HTMLInputElement} */ ($('login-url'));
  const portal = /** @type {HTMLButtonElement} */ ($('login-portal'));
  const errorBox = $('login-error');
  const busy = (on, text = '') => {
    portal.disabled = on;
    url.readOnly = on;
    errorBox.hidden = !text;
    errorBox.classList.toggle('error', !on);
    errorBox.classList.toggle('muted', on);
    errorBox.textContent = text;
  };
  // Enter in the URL field submits the form, like clicking the button.
  $('login-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    if (portal.disabled || !url.reportValidity()) return;
    busy(true, 'Sign in in the portal window; it closes by itself afterwards.');
    try {
      const session = await invoke('login_portal', { url: url.value });
      busy(false);
      showSession(session);
    } catch (error) {
      busy(false, message(error));
    }
  });
  $('logout').addEventListener('click', async () => {
    const ok = await dialogs.confirm({
      prompt: 'Sign out?',
      preview: 'The saved token and cookie are removed from the system keychain.',
    });
    if (!ok) return;
    try {
      dialogs.closeAll();
      const session = await invoke('logout');
      state.detail = null;
      state.rows = [];
      showSession(session);
    } catch (error) {
      toast(message(error), 'error');
    }
  });
}

async function checkUpdate() {
  try {
    const update = await invoke('check_update');
    if (update) banner(update, 'info');
  } catch {
    // Update checks are silent on failure.
  }
}

// ---------------------------------------------------------------------------------------
// Sources (sidebar)

async function loadSources() {
  try {
    const { sources, warning } = await invoke('sources');
    state.sources = sources;
    if (warning) banner(warning);
    renderSidebar();
    const remembered = sessionStorage.getItem('source');
    selectSource(sources.find((source) => source.key === remembered) ?? sources[0]);
  } catch (error) {
    toast(message(error), 'error');
  }
}

function renderSidebar() {
  const groups = [
    ['Ticket types', state.sources.filter((s) => !s.saved && s.source === 'single')],
    ['Attention', state.sources.filter((s) => s.source === 'queue')],
    ['My lists', state.sources.filter((s) => s.saved)],
  ];
  replace(
    $('sidebar'),
    groups
      .filter(([, sources]) => sources.length)
      .map(([title, sources]) => [
        h('h3', null, title),
        sources.map((source) =>
          h(
            'button',
            {
              class: state.source?.index === source.index ? 'active' : null,
              title: source.source === 'unsupported' ? 'This list’s table is not supported' : source.label,
              disabled: source.source === 'unsupported',
              onclick: () => selectSource(source),
            },
            source.label,
          ),
        ),
      ]),
  );
}

function paramsFor(source) {
  let params = state.params.get(source.key);
  if (!params) {
    params = {
      filter: '',
      search: '',
      includeInactive: source.includeInactive,
      sort: source.source === 'generic' ? null : source.sort,
      sortOverridden: false,
      ticketType: null,
    };
    state.params.set(source.key, params);
  }
  return params;
}

function selectSource(source) {
  if (!source || source.source === 'unsupported') return;
  state.source = source;
  sessionStorage.setItem('source', source.key);
  const params = paramsFor(source);
  /** @type {HTMLInputElement} */ ($('filter')).value = params.filter;
  /** @type {HTMLInputElement} */ ($('search')).value = params.search;
  /** @type {HTMLInputElement} */ ($('inactive')).checked = params.includeInactive;
  const queue = source.source === 'queue';
  for (const id of ['filter', 'search', 'inactive']) {
    /** @type {HTMLInputElement} */ ($(id)).disabled = queue;
  }
  const types = /** @type {HTMLSelectElement} */ ($('ticket-type'));
  types.hidden = source.source !== 'mixed';
  if (source.source === 'mixed') {
    replace(
      types,
      h('option', { value: '' }, 'All types'),
      [...state.kinds.values()].map((kind) => h('option', { value: kind.id }, kind.plural)),
    );
    types.value = params.ticketType ?? '';
  }
  renderSidebar();
  reloadList();
}

/** Kind whose columns, sorting, and filters apply to the current list. */
function listKind() {
  const source = state.source;
  if (!source) return null;
  if (source.kind) return state.kinds.get(source.kind) ?? null;
  const type = paramsFor(source).ticketType;
  return type ? state.kinds.get(type) ?? null : null;
}

// ---------------------------------------------------------------------------------------
// List

async function loadColumns() {
  const { warning, ...columns } = await invoke('columns');
  state.columns = columns;
  if (warning) banner(warning);
}

function columnSet() {
  return state.source?.kind === 'outage' ? 'outages' : 'tickets';
}

/** The configured columns of the current list. */
function columns() {
  const set = state.columns?.[columnSet()];
  if (!set) return [];
  const labels = new Map(set.available.map((column) => [column.id, column.label]));
  // The type of a single-kind ticket list would repeat one value.
  const hideType = columnSet() === 'tickets' && state.source?.source === 'single';
  return set.shown
    .filter((id) => !(hideType && id === 'type'))
    .map((id) => ({ id, label: labels.get(id), width: COLUMN_WIDTHS[id], sort: id.replaceAll('-', '_') }));
}

async function chooseColumns() {
  const name = columnSet();
  const set = state.columns?.[name];
  if (!set) return;
  const shown = await dialogs.columns(set);
  if (!shown) return;
  set.shown = shown;
  renderHeader();
  renderRows();
  markSelected(false);
  try {
    await invoke('save_columns', { set: name, columns: shown });
  } catch (error) {
    toast(`${message(error)}; the columns apply until you quit`, 'warning');
  }
}

function sortable(columnId) {
  if (!state.source || state.source.source === 'queue') return false;
  const kind = listKind();
  const allowed = kind ? kind.sortColumns : Object.keys(COLUMN_LABELS);
  return allowed.includes(columnId);
}

function columnWidths() {
  try {
    const key = `widths-${columnSet() === 'outages' ? 'outage' : 'ticket'}`;
    const saved = JSON.parse(localStorage.getItem(key) ?? '{}');
    return Object.fromEntries(Object.entries(saved).map(([id, width]) => [id.replaceAll('_', '-'), width]));
  } catch {
    return {};
  }
}

function renderHeader() {
  const params = state.source ? paramsFor(state.source) : null;
  const widths = columnWidths();
  const cells = columns().map((column) => {
    if (column.id === 'attention') return h('th', { class: 'marker', title: column.label });
    const sorted = params?.sort?.column === column.sort && state.source?.source !== 'queue';
    const th = h(
      'th',
      {
        class: sortable(column.sort) ? 'sortable' : null,
        title: sortable(column.sort) ? 'Click to sort' : null,
        dataset: { column: column.id },
        onclick: (event) => {
          if (event.target instanceof Element && event.target.classList.contains('col-resize')) return;
          if (sortable(column.sort)) sortBy(column.sort);
        },
      },
      column.label,
      sorted ? h('span', { class: 'arrow' }, params.sort.descending ? ' ▼' : ' ▲') : null,
      h('span', { class: 'col-resize', onmousedown: (event) => resizeColumn(event, th, column.id) }),
    );
    th.style.position = 'sticky';
    const width = widths[column.id] ?? column.width;
    if (width) th.style.width = `${width}px`;
    return th;
  });
  // Fixed widths plus room for the flexible short description; wider tables scroll.
  const fixed = columns().reduce((sum, column) => sum + (widths[column.id] ?? column.width ?? 0), 0);
  const flexible =
    !widths['short-description'] && columns().some((column) => column.id === 'short-description');
  $('list').style.minWidth = `${fixed + (flexible ? 260 : 0)}px`;
  replace(/** @type {HTMLElement} */ ($('list').querySelector('thead')), h('tr', null, cells));
}

function resizeColumn(event, th, columnId) {
  event.preventDefault();
  event.stopPropagation();
  const start = event.clientX;
  const initial = th.getBoundingClientRect().width;
  const move = (moveEvent) => {
    th.style.width = `${Math.max(50, initial + moveEvent.clientX - start)}px`;
  };
  const up = () => {
    window.removeEventListener('mousemove', move);
    window.removeEventListener('mouseup', up);
    const key = `widths-${columnSet() === 'outages' ? 'outage' : 'ticket'}`;
    const widths = columnWidths();
    widths[columnId] = Math.round(th.getBoundingClientRect().width);
    localStorage.setItem(key, JSON.stringify(widths));
    renderHeader();
  };
  window.addEventListener('mousemove', move);
  window.addEventListener('mouseup', up);
}

function sortBy(columnId) {
  const params = paramsFor(state.source);
  const descending =
    params.sort?.column === columnId ? !params.sort.descending : columnId === 'number';
  params.sort = { column: columnId, descending };
  params.sortOverridden = true;
  reloadList();
}

async function chooseSort() {
  if (!state.source || state.source.source === 'queue') return;
  const options = Object.keys(COLUMN_LABELS).filter(sortable);
  const labels = options.flatMap((id) => [
    `${COLUMN_LABELS[id]} ↓ descending`,
    `${COLUMN_LABELS[id]} ↑ ascending`,
  ]);
  const params = paramsFor(state.source);
  const current = options.indexOf(params.sort?.column ?? 'number') * 2 + (params.sort?.descending ? 0 : 1);
  const choice = await dialogs.pick({ prompt: 'Sort by', labels, default: Math.max(current, 0) });
  if (choice == null) return;
  params.sort = { column: options[Math.floor(choice / 2)], descending: choice % 2 === 0 };
  params.sortOverridden = true;
  reloadList();
}

function rowCells(row) {
  return columns().map((column) =>
    column.id === 'attention'
      ? h('td', { class: 'marker' }, marker(row.attention))
      : h('td', { title: row.cells[column.id] || null }, row.cells[column.id] ?? ''),
  );
}

function marker(attention) {
  return attention
    ? h('span', { class: `att att-${attention.keyword}`, title: attention.label }, attention.marker)
    : '';
}

function rowElement(row, index) {
  return h(
    'tr',
    {
      class: index === state.selected ? 'selected' : null,
      dataset: { index: String(index) },
      onclick: () => select(index),
      oncontextmenu: (event) => {
        event.preventDefault();
        select(index);
        showContextMenu(event, row);
      },
    },
    rowCells(row),
  );
}

function renderRows() {
  const body = /** @type {HTMLElement} */ ($('list').querySelector('tbody'));
  replace(body, state.rows.flatMap((row, index) => rowElements(row, index)));
  updateListStatus();
}

function rowElements(row, index) {
  const previous = state.rows[index - 1]?.groups ?? [];
  const groups = row.groups ?? [];
  const label = groupHeading(groups, previous);
  const heading = label
    ? h('tr', { class: 'group-heading' }, h('td', { colspan: columns().length },
      label))
    : null;
  return [heading, rowElement(row, index)];
}

function appendRows(rows, offset) {
  const body = /** @type {HTMLElement} */ ($('list').querySelector('tbody'));
  rows.forEach((row, i) => rowElements(row, offset + i).forEach((element) => {
    if (element) body.append(element);
  }));
  updateListStatus();
}

function updateListStatus() {
  const status = $('list-status');
  if (state.loading) replace(status, h('span', { class: 'spinner' }), 'Loading…');
  else if (!state.rows.length) status.textContent = 'No tickets.';
  else status.textContent = state.exhausted ? `${state.rows.length} tickets` : '';
  const flagged = state.rows.filter((row) => row.attention);
  setStatus(
    state.source
      ? `${state.source.label} · ${state.rows.length}${state.exhausted ? '' : '+'} tickets${flagged.length ? ` · ${flagged.length} need attention` : ''}`
      : '',
  );
}

/**
 * Reloads the list; keeps the selected ticket selected when it is still listed.
 * @param {{ keepSelection?: boolean }} [options]
 */
async function reloadList({ keepSelection = false } = {}) {
  clearTimeout(selectTimer);
  state.detailRequest++;
  const keep = keepSelection ? state.rows[state.selected]?.number : null;
  state.rows = [];
  state.exhausted = false;
  state.selected = -1;
  state.listGeneration++;
  renderHeader();
  renderRows();
  await loadPage();
  if (keep) {
    const index = state.rows.findIndex((row) => row.number === keep);
    if (index >= 0) {
      state.selected = index;
      markSelected(false);
    }
  }
}

async function loadPage() {
  if (!state.source || state.loading || state.exhausted) return;
  const generation = state.listGeneration;
  const source = state.source;
  const params = paramsFor(source);
  const offset = state.rows.length;
  state.loading = true;
  updateListStatus();
  const filter = $('filter');
  try {
    const page = await invoke('list_page', {
      source: source.index,
      params: { ...params, ticketType: params.ticketType || null },
      offset,
    });
    if (generation !== state.listGeneration) return;
    filter.classList.remove('invalid');
    filter.title = filter.dataset.help ?? '';
    state.rows.push(...page.rows);
    state.exhausted = page.exhausted;
    state.loading = false;
    appendRows(page.rows, offset);
    fillViewport();
  } catch (error) {
    if (generation !== state.listGeneration) return;
    state.exhausted = true;
    const text = message(error);
    if (params.filter) {
      filter.classList.add('invalid');
      filter.title = text;
    }
    toast(text, 'error');
  } finally {
    if (generation === state.listGeneration) {
      state.loading = false;
      updateListStatus();
    }
  }
}

/** Loads more rows while the list does not fill the pane yet. */
function fillViewport() {
  const scroll = $('list-scroll');
  if (!state.exhausted && scroll.scrollHeight <= scroll.clientHeight + 200) loadPage();
}

function setupList() {
  const scroll = $('list-scroll');
  scroll.addEventListener('scroll', () => {
    if (scroll.scrollTop + scroll.clientHeight >= scroll.scrollHeight - 400) loadPage();
  });
  const filter = /** @type {HTMLInputElement} */ ($('filter'));
  filter.dataset.help = filter.title;
  const applyFilter = () => {
    if (!state.source) return;
    const params = paramsFor(state.source);
    if (params.filter === filter.value.trim()) return;
    params.filter = filter.value.trim();
    reloadList();
  };
  filter.addEventListener('keydown', (event) => {
    if (event.key === 'Enter') applyFilter();
    if (event.key === 'Escape') {
      filter.value = state.source ? paramsFor(state.source).filter : '';
      $('list-scroll').focus();
    }
  });
  filter.addEventListener('change', applyFilter);

  const search = /** @type {HTMLInputElement} */ ($('search'));
  let timer = 0;
  search.addEventListener('input', () => {
    clearTimeout(timer);
    timer = setTimeout(() => {
      if (!state.source) return;
      paramsFor(state.source).search = search.value.trim();
      reloadList();
    }, 450);
  });
  search.addEventListener('keydown', (event) => {
    if (event.key === 'Escape' || event.key === 'Enter') $('list-scroll').focus();
  });

  $('inactive').addEventListener('change', (event) => {
    if (!state.source) return;
    paramsFor(state.source).includeInactive = /** @type {HTMLInputElement} */ (event.target).checked;
    reloadList();
  });
  $('ticket-type').addEventListener('change', (event) => {
    if (!state.source) return;
    paramsFor(state.source).ticketType = /** @type {HTMLSelectElement} */ (event.target).value || null;
    reloadList();
  });
  $('refresh').addEventListener('click', () => reloadList({ keepSelection: true }));
  $('next-attention').addEventListener('click', nextAttention);
  $('new-record').addEventListener('click', createRecord);
  $('columns').addEventListener('click', chooseColumns);
  $('list').querySelector('thead')?.addEventListener('contextmenu', chooseColumns);
}

function markSelected(scroll = true) {
  for (const row of $('list').querySelectorAll('tbody tr')) {
    const selected = Number(/** @type {HTMLElement} */ (row).dataset.index) === state.selected;
    row.classList.toggle('selected', selected);
    if (selected && scroll) row.scrollIntoView({ block: 'nearest' });
  }
}

let selectTimer = 0;

/** Selects a row and loads its detail (debounced for keyboard navigation). */
function select(index, delay = 0) {
  if (index < 0 || index >= state.rows.length) return;
  state.detailCurrent = false;
  state.detailRequest++;
  state.selected = index;
  markSelected();
  if (index >= state.rows.length - 10) loadPage();
  clearTimeout(selectTimer);
  const row = state.rows[index];
  selectTimer = setTimeout(() => openRow(row), delay);
}

function navigate(step) {
  if (!state.rows.length) return;
  const next = state.selected < 0 ? 0 : Math.max(0, Math.min(state.rows.length - 1, state.selected + step));
  select(next, 180);
}

function nextAttention() {
  const count = state.rows.length;
  for (let step = 1; step <= count; step++) {
    const index = (Math.max(state.selected, -1) + step) % count;
    if (state.rows[index]?.attention) {
      select(index);
      return;
    }
  }
  toast(state.exhausted ? 'No ticket in this list needs attention.' : 'No loaded ticket needs attention.');
}

// ---------------------------------------------------------------------------------------
// Detail

async function openRow(row) {
  if (row.kind !== 'generic') return openTicket(row.kind, row.number);
  clearTimeout(selectTimer);
  state.detailCurrent = false;
  const request = ++state.detailRequest;
  setActivity(`Loading ${row.number}…`);
  try {
    const metadata = await invoke('load_generic_detail', { table: row.table, sysId: row.sysId });
    if (request !== state.detailRequest) return;
    showDetail({
      generation: 0, kind: 'generic', number: row.number, title: `${row.number} · ${row.shortDescription}`,
      metadata, related: [], relatedLabels: [], html: '', sections: [], entries: 0,
      attachments: [], images: [], warnings: ['This record is read-only in spc.'], attention: null, row,
    });
  } catch (error) {
    if (request === state.detailRequest) toast(message(error), 'error');
  } finally {
    if (request === state.detailRequest) setActivity('');
  }
}

/** Loads and shows a ticket; later requests win. */
async function openTicket(kind, number, { keepScroll = false } = {}) {
  clearTimeout(selectTimer);
  state.detailCurrent = false;
  const request = ++state.detailRequest;
  setActivity(`Loading ${number}…`);
  try {
    const detail = await invoke('load_detail', { kind, number, view: state.view });
    if (request !== state.detailRequest) return;
    showDetail(detail, keepScroll);
    clearUpdatedMarker(detail);
  } catch (error) {
    if (request === state.detailRequest) toast(message(error), 'error');
  } finally {
    if (request === state.detailRequest) setActivity('');
  }
}

/** A loaded ticket is seen now, so only its "updated" marker goes away. */
function clearUpdatedMarker(detail) {
  const index = state.rows.findIndex((row) => row.number === detail.number);
  if (index < 0) return;
  const row = state.rows[index];
  if (row.attention?.keyword === 'updated') {
    row.attention = null;
    const cell = $('list').querySelector(`tbody tr[data-index="${index}"] td.marker`);
    if (cell) replace(cell);
    updateListStatus();
  }
}

function showDetail(detail, keepScroll = false) {
  const scroll = $('detail-scroll');
  const top = scroll.scrollTop;
  state.detail = detail;
  state.detailCurrent = true;
  $('detail-empty').hidden = true;
  $('detail').hidden = false;
  replace($('detail-title'), marker(detail.attention), detail.attention ? ' ' : '', detail.title);
  renderActions();
  replace(
    $('detail-warnings'),
    detail.warnings.map((warning) => h('div', { class: 'notice' }, warning)),
  );
  replace(
    $('metadata'),
    detail.metadata.map(([key, value]) => h('tr', null, h('th', null, key), h('td', null, value))),
  );
  renderRelated(detail);
  renderAttachments(detail);
  renderGallery(detail);
  renderDocument(detail);
  $('view-conversation').classList.toggle('on', state.view === 'conversation');
  $('view-full').classList.toggle('on', state.view === 'full');
  scroll.scrollTop = keepScroll ? top : 0;
  updateOutline();
}

function renderActions() {
  const detail = state.detail;
  const kind = state.kinds.get(detail.kind);
  if (!kind) {
    replace($('detail-actions'));
    return;
  }
  const buttons = ACTIONS.filter((action) => !action.needs || (kind && action.needs(kind))).map(
    (action) =>
      h(
        'button',
        {
          title: kind?.readOnly ? `${kind.plural} are read-only in spc` : `${action.label} (${action.key})`,
          disabled: kind?.readOnly || Boolean(state.actionRunning),
          onclick: () => runAction(action.id),
        },
        action.label,
        h('kbd', null, action.key),
      ),
  );
  replace($('detail-actions'), buttons);
}

function renderRelated(detail) {
  const box = $('related');
  if (!detail.related.length) {
    replace(box);
    return;
  }
  replace(
    box,
    h('h4', null, 'Related'),
    h(
      'ul',
      null,
      detail.related.map((row, i) =>
        h(
          'li',
          null,
          h('span', { class: 'muted' }, detail.relatedLabels[i]),
          h(
            'a',
            { class: 'link', title: `Open ${row.number}`, onclick: () => openTicket(row.kind, row.number) },
            row.number,
          ),
          h('span', { class: 'grow' }, row.shortDescription),
          h('span', { class: 'muted' }, row.state),
        ),
      ),
    ),
  );
}

function renderAttachments(detail) {
  const box = $('attachments');
  if (!detail.attachments.length) {
    replace(box);
    return;
  }
  replace(
    box,
    h('h4', null, `Attachments (${detail.attachments.length})`),
    h(
      'ul',
      null,
      detail.attachments.map((attachment) =>
        h(
          'li',
          null,
          h('span', { class: 'grow', title: attachment.label }, attachment.label),
          h('button', { onclick: () => openAttachment(attachment.index) }, 'Open'),
          h('button', { onclick: () => downloadAttachment(attachment.index) }, 'Download…'),
        ),
      ),
    ),
  );
}

async function openAttachment(index) {
  const generation = state.detail.generation;
  setActivity('Opening attachment…');
  try {
    await invoke('open_attachment', { generation, index });
  } catch (error) {
    toast(message(error), 'error');
  } finally {
    setActivity('');
  }
}

async function downloadAttachment(index) {
  const generation = state.detail.generation;
  try {
    setActivity('Downloading…');
    const path = await invoke('download_attachment', { generation, index });
    if (path) toast(`Saved ${path}`, 'success');
  } catch (error) {
    toast(message(error), 'error');
  } finally {
    setActivity('');
  }
}

async function chooseAttachment() {
  const detail = state.detail;
  if (!detail?.attachments.length) {
    toast('This ticket has no attachments.');
    return;
  }
  const index = await dialogs.pick({
    prompt: 'Attachment',
    labels: detail.attachments.map((attachment) => attachment.label),
  });
  if (index == null) return;
  const how = await dialogs.pick({ prompt: detail.attachments[index].name, labels: ['Open', 'Download…'] });
  if (how === 0) openAttachment(index);
  if (how === 1) downloadAttachment(index);
}

function renderGallery(detail) {
  replace(
    $('gallery'),
    detail.images.map((image) => {
      const img = h('img', {
        src: imageUrl(detail.generation, image.index),
        alt: image.name,
        loading: 'lazy',
      });
      img.addEventListener('error', () => {
        img.classList.add('broken');
        img.title = 'The image could not be loaded';
      });
      return h(
        'figure',
        { title: image.label, onclick: () => openLightbox(image.index) },
        img,
        h('figcaption', null, image.label),
      );
    }),
  );
}

function renderDocument(detail) {
  const article = $('document');
  // Sanitized by the backend (`Document::to_html`): text is escaped, only web/mail links.
  article.innerHTML = detail.html;
  linkImageMarkers(article, detail.images.length);
  const outline = $('outline');
  const entries = detail.entries;
  replace(
    outline,
    detail.sections.map((title, i) =>
      h('a', { dataset: { target: `section-${i}` }, title }, title || `Section ${i + 1}`),
    ),
    entries ? h('a', { dataset: { target: 'entry-0' }, title: 'First timeline entry' }, `Timeline (${entries})`) : null,
  );
  outline.hidden = detail.sections.length + entries === 0;
}

/** Turns `[image N: name]` markers into links to the lightbox. */
function linkImageMarkers(root, count) {
  const pattern = /\[image (\d+)(?::[^\]]*)?\]/g;
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  const nodes = [];
  while (walker.nextNode()) {
    if (pattern.test(walker.currentNode.nodeValue ?? '')) nodes.push(walker.currentNode);
    pattern.lastIndex = 0;
  }
  for (const node of nodes) {
    const text = node.nodeValue ?? '';
    const parts = [];
    let last = 0;
    for (const match of text.matchAll(pattern)) {
      const index = Number(match[1]) - 1;
      parts.push(text.slice(last, match.index));
      parts.push(
        index < count
          ? h('span', { class: 'image-marker', dataset: { image: String(index) }, title: 'Show image' }, match[0])
          : match[0],
      );
      last = (match.index ?? 0) + match[0].length;
    }
    parts.push(text.slice(last));
    node.replaceWith(...parts);
  }
}

function setupDetail() {
  const article = $('document');
  article.addEventListener('click', (event) => {
    if (!(event.target instanceof Element)) return;
    const link = event.target.closest('a');
    if (link) {
      event.preventDefault();
      openLink(link.getAttribute('href') ?? '');
      return;
    }
    const imageMarker = event.target.closest('.image-marker');
    if (imageMarker instanceof HTMLElement) openLightbox(Number(imageMarker.dataset.image));
  });
  article.addEventListener('auxclick', (event) => {
    if (event.target instanceof Element && event.target.closest('a')) event.preventDefault();
  });
  $('outline').addEventListener('click', (event) => {
    if (!(event.target instanceof HTMLElement)) return;
    const target = event.target.closest('a')?.dataset.target;
    if (target) document.getElementById(target)?.scrollIntoView({ block: 'start', behavior: 'smooth' });
  });
  $('detail-scroll').addEventListener('scroll', updateOutline, { passive: true });
  $('view-conversation').addEventListener('click', () => setView('conversation'));
  $('view-full').addEventListener('click', () => setView('full'));
}

async function openLink(url) {
  try {
    await invoke('open_link', { url });
  } catch (error) {
    toast(message(error), 'error');
  }
}

async function chooseLink() {
  const links = [...$('document').querySelectorAll('a[href]')];
  const unique = [...new Map(links.map((link) => [link.getAttribute('href'), link.textContent])).entries()];
  if (!unique.length) {
    toast('This ticket has no links.');
    return;
  }
  const index = await dialogs.pick({
    prompt: 'Open link',
    labels: unique.map(([url, text]) => (text && text !== url ? `${text} — ${url}` : url)),
  });
  if (index != null) openLink(unique[index][0] ?? '');
}

async function setView(view) {
  if (state.view === view) return;
  state.view = view;
  localStorage.setItem('view', view);
  if (!state.detail || state.detail.kind === 'generic') return;
  try {
    showDetail(await invoke('render_detail', { generation: state.detail.generation, view }), true);
  } catch {
    // The rendered detail was evicted; load it again.
    openTicket(state.detail.kind, state.detail.number, { keepScroll: true });
  }
}

/** Anchors in document order: `section` headings or timeline `entry` blocks. */
function anchors(type) {
  return [...$('document').querySelectorAll(type === 'section' ? '[id^="section-"]' : '.entry')];
}

/** Jumps to the next/previous section or entry like `}`/`{` and `]`/`[` in the TUI. */
function jump(type, forward) {
  const scroll = $('detail-scroll');
  const top = scroll.getBoundingClientRect().top;
  const list = anchors(type);
  const offsets = list.map((element) => element.getBoundingClientRect().top - top);
  const target = forward
    ? list.find((_, i) => offsets[i] > 4)
    : [...list].reverse().find((_, i) => offsets[list.length - 1 - i] < -4);
  if (target) target.scrollIntoView({ block: 'start' });
  else toast(`No ${forward ? 'next' : 'previous'} ${type === 'section' ? 'section' : 'timeline entry'}.`);
}

function updateOutline() {
  const scroll = $('detail-scroll');
  const top = scroll.getBoundingClientRect().top + 30;
  let current = null;
  for (const element of [...anchors('section'), ...anchors('entry').slice(0, 1)]) {
    if (element.getBoundingClientRect().top <= top) current = element.id;
  }
  for (const link of $('outline').querySelectorAll('a')) {
    link.classList.toggle('current', /** @type {HTMLElement} */ (link).dataset.target === current);
  }
  const entries = anchors('entry');
  let entry = null;
  for (const element of entries) if (element.getBoundingClientRect().top <= top) entry = element;
  entries.forEach((element) => element.classList.toggle('current', element === entry));
}

// ---------------------------------------------------------------------------------------
// Lightbox

function openLightbox(index) {
  const detail = state.detail;
  if (!detail?.images.length) {
    toast('This ticket has no images.');
    return;
  }
  state.lightbox.index = Math.max(0, Math.min(index, detail.images.length - 1));
  $('lightbox').hidden = false;
  showLightboxImage();
}

function showLightboxImage() {
  const detail = state.detail;
  const image = detail.images[state.lightbox.index];
  const box = $('lightbox');
  const img = /** @type {HTMLImageElement} */ (box.querySelector('img'));
  img.src = imageUrl(detail.generation, image.index);
  img.alt = image.name;
  /** @type {HTMLElement} */ (box.querySelector('figcaption')).textContent =
    `${image.label}  (${state.lightbox.index + 1}/${detail.images.length})`;
  const multiple = detail.images.length > 1;
  /** @type {HTMLElement} */ (box.querySelector('.lb-prev')).hidden = !multiple;
  /** @type {HTMLElement} */ (box.querySelector('.lb-next')).hidden = !multiple;
}

function stepLightbox(step) {
  const count = state.detail.images.length;
  state.lightbox.index = (state.lightbox.index + step + count) % count;
  showLightboxImage();
}

function closeLightbox() {
  $('lightbox').hidden = true;
}

async function openImageExternally(index) {
  try {
    setActivity('Opening image…');
    await invoke('open_image', { generation: state.detail.generation, index });
  } catch (error) {
    toast(message(error), 'error');
  } finally {
    setActivity('');
  }
}

async function chooseImageToOpen() {
  const detail = state.detail;
  if (!detail?.images.length) {
    toast('This ticket has no images.');
    return;
  }
  const index = await dialogs.pick({ prompt: 'Open image', labels: detail.images.map((image) => image.label) });
  if (index != null) openImageExternally(index);
}

function setupLightbox() {
  const box = $('lightbox');
  box.querySelector('.lb-close')?.addEventListener('click', closeLightbox);
  box.querySelector('.lb-prev')?.addEventListener('click', () => stepLightbox(-1));
  box.querySelector('.lb-next')?.addEventListener('click', () => stepLightbox(1));
  box.querySelector('.lb-open')?.addEventListener('click', () => openImageExternally(state.lightbox.index));
  box.addEventListener('click', (event) => {
    if (event.target === box) closeLightbox();
  });
  box.addEventListener('wheel', (event) => {
    if (state.detail?.images.length > 1) stepLightbox(event.deltaY > 0 ? 1 : -1);
  }, { passive: true });
}

function lightboxKey(event) {
  const keys = {
    Escape: closeLightbox,
    q: closeLightbox,
    i: closeLightbox,
    ArrowRight: () => stepLightbox(1),
    l: () => stepLightbox(1),
    n: () => stepLightbox(1),
    ' ': () => stepLightbox(1),
    ArrowLeft: () => stepLightbox(-1),
    h: () => stepLightbox(-1),
    p: () => stepLightbox(-1),
    o: () => openImageExternally(state.lightbox.index),
    Enter: () => openImageExternally(state.lightbox.index),
  };
  const handler = keys[event.key];
  if (handler) {
    event.preventDefault();
    handler();
  }
}

// ---------------------------------------------------------------------------------------
// Actions and prompts

/** Kind and number an action applies to: the shown ticket. */
function target() {
  const detail = state.detail;
  return detail ? { kind: detail.kind, number: detail.number } : null;
}

async function runAction(actionId, ticket = target()) {
  if (!ticket) {
    toast('Select a ticket first.');
    return;
  }
  const action = ACTIONS.find((candidate) => candidate.id === actionId);
  const kind = state.kinds.get(ticket.kind);
  if (!kind) {
    toast('This record is read-only in spc.', 'warning');
    return;
  }
  if (kind?.readOnly) {
    toast(`${kind.plural} are read-only in spc`, 'warning');
    return;
  }
  if (action?.needs && kind && !action.needs(kind)) {
    toast(`${kind.plural} do not support “${action.label}”.`, 'warning');
    return;
  }
  await start(actionId, ticket.kind, ticket.number, `${action?.label ?? actionId} ${ticket.number}`);
}

async function start(action, kind, number, label) {
  if (state.actionRunning) {
    toast(`Wait until “${state.actionRunning}” has finished.`, 'warning');
    return;
  }
  // Set first: the flow's first question may arrive before `start_action` returns.
  state.actionRunning = label;
  setActivity(label);
  if (state.detail) renderActions();
  try {
    await invoke('start_action', { action, kind, number });
  } catch (error) {
    state.actionRunning = '';
    setActivity('');
    if (state.detail) renderActions();
    toast(message(error), 'warning');
  }
}

async function createRecord() {
  const kinds = [...state.kinds.values()].filter((kind) => kind.create);
  if (!kinds.length) return;
  const current = listKind();
  const index = await dialogs.pick({
    prompt: 'Create',
    labels: kinds.map((kind) => `New ${kind.noun.toLowerCase()}`),
    default: Math.max(0, kinds.findIndex((kind) => kind.id === current?.id)),
  });
  if (index == null) return;
  await start('create', kinds[index].id, null, `Create ${kinds[index].noun.toLowerCase()}`);
}

async function answerPrompt(event) {
  let answer = null;
  if (event.type === 'pick') {
    answer = await dialogs.pick(event);
  } else if (event.type === 'input') {
    answer = await dialogs.input(event);
  } else if (event.type === 'confirm') {
    answer = await dialogs.confirm(event);
  } else if (event.type === 'compose') {
    answer = await dialogs.compose({
      initial: event.initial,
      context: event.context,
      title: state.actionRunning || 'Compose',
    });
  }
  try {
    await invoke('answer_prompt', { id: event.id, answer });
  } catch (error) {
    toast(message(error), 'error');
  }
}

async function actionDone(done) {
  state.actionRunning = '';
  setActivity('');
  for (const note of done.notes) toast(note.text, note.level === 'warning' ? 'warning' : 'info');
  if (done.error) {
    toast(done.error, 'error');
  }
  if (state.detail) renderActions();
  if (done.created) {
    const [number, kind] = done.created;
    toast(`Created ${number}.`, 'success');
    reloadList({ keepSelection: true });
    openTicket(kind, number);
    return;
  }
  if (done.error) return;
  if (done.number && state.detail?.number === done.number) {
    openTicket(done.kind, done.number, { keepScroll: true });
  }
  reloadList({ keepSelection: true });
}

// ---------------------------------------------------------------------------------------
// Context menu

function showContextMenu(event, row) {
  const menu = $('context-menu');
  const kind = state.kinds.get(row.kind);
  const ticket = { kind: row.kind, number: row.number };
  const item = (label, key, run, disabled = false, title = null) =>
    h(
      'li',
      {
        role: 'menuitem',
        class: disabled ? 'disabled' : null,
        title,
        onclick: () => {
          if (disabled) return;
          hideContextMenu();
          run();
        },
      },
      h('span', null, label),
      key ? h('kbd', null, key) : null,
    );
  const actions = kind ? ACTIONS.filter((action) => !action.needs || action.needs(kind)) : [];
  replace(
    menu,
    item('Open', 'Enter', () => openRow(row)),
    item('Copy number', null, () => copy(row.number)),
    h('li', { class: 'separator' }),
    actions.map((action) =>
      item(
        action.label,
        action.key,
        () => runAction(action.id, ticket),
        Boolean(kind?.readOnly || state.actionRunning),
        kind?.readOnly ? `${kind.plural} are read-only in spc` : null,
      ),
    ),
  );
  menu.hidden = false;
  const { innerWidth, innerHeight } = window;
  const rect = menu.getBoundingClientRect();
  menu.style.left = `${Math.min(event.clientX, innerWidth - rect.width - 4)}px`;
  menu.style.top = `${Math.min(event.clientY, innerHeight - rect.height - 4)}px`;
}

function hideContextMenu() {
  $('context-menu').hidden = true;
}

async function copy(text) {
  try {
    await navigator.clipboard.writeText(text);
    toast(`Copied ${text}.`);
  } catch {
    toast('Could not access the clipboard.', 'warning');
  }
}

// ---------------------------------------------------------------------------------------
// Layout

function setupSplitters() {
  for (const splitter of document.querySelectorAll('.splitter')) {
    const pane = $(/** @type {HTMLElement} */ (splitter).dataset.target ?? '');
    const key = `width-${pane.id}`;
    const saved = Number(localStorage.getItem(key));
    if (saved) pane.style.width = `${saved}px`;
    splitter.addEventListener('mousedown', (event) => {
      event.preventDefault();
      const start = /** @type {MouseEvent} */ (event).clientX;
      const initial = pane.getBoundingClientRect().width;
      splitter.classList.add('dragging');
      document.body.style.cursor = 'col-resize';
      const move = (moveEvent) => {
        pane.style.width = `${Math.max(120, initial + moveEvent.clientX - start)}px`;
      };
      const up = () => {
        splitter.classList.remove('dragging');
        document.body.style.cursor = '';
        window.removeEventListener('mousemove', move);
        window.removeEventListener('mouseup', up);
        localStorage.setItem(key, String(Math.round(pane.getBoundingClientRect().width)));
        fillViewport();
      };
      window.addEventListener('mousemove', move);
      window.addEventListener('mouseup', up);
    });
    splitter.addEventListener('dblclick', () => {
      pane.style.width = '';
      localStorage.removeItem(key);
    });
  }
}

const SHORTCUTS = [
  ['j / k, ↓ / ↑', 'Next / previous ticket'],
  ['u', 'Next ticket needing attention'],
  ['r', 'Reload the list'],
  ['f', 'Filter'],
  ['/', 'Full-text search'],
  ['s', 'Sort'],
  ['V', 'Choose and order columns'],
  ['n', 'Create an incident, case, or change'],
];

const DETAIL_SHORTCUTS = [
  ['] / [', 'Next / previous timeline entry'],
  ['} / {', 'Next / previous section'],
  ['v', 'Conversation / full timeline'],
  ['i', 'Image viewer'],
  ['o', 'Open an image in the default viewer'],
  ['L', 'Open a link'],
  ['D', 'Open or download an attachment'],
];

const ACTION_GROUPS = [
  ['Writable tickets', ['work-note', 'remind-me', 'assignment-group', 'assigned-to', 'assign-to-me']],
  ['Incident, case, change, and change task', ['watch']],
  ['Incident and case', ['reply', 'categorize', 'create-change']],
  ['Incident, case, and tasks', ['resolve']],
  ['Incident and change', ['create-task']],
  ['Case', ['create-incident']],
  ['Change', ['transition', 'work-start', 'work-finish', 'plan', 'schedule']],
];

function showHelp() {
  const sections = [
    ['Navigation and lists', SHORTCUTS],
    ['Ticket details', DETAIL_SHORTCUTS],
    ...ACTION_GROUPS.map(([title, ids]) => [
      title, ACTIONS.filter((action) => ids.includes(action.id)).map((action) => [action.key, action.label]),
    ]),
    ['General', [['?', 'This help']]],
  ];
  dialogs.info(
    'Keyboard shortcuts',
    h(
      'table',
      { class: 'help-table' },
      sections.flatMap(([title, rows]) => [
        h('tr', null, h('th', { colspan: '2', scope: 'colgroup' }, title)),
        ...rows.map(([key, text]) => h('tr', null, h('td', null, h('kbd', null, key)), h('td', null, text))),
      ]),
    ),
  );
}

function setupKeys() {
  const keys = {
    j: () => navigate(1),
    ArrowDown: () => navigate(1),
    k: () => navigate(-1),
    ArrowUp: () => navigate(-1),
    PageDown: () => navigate(15),
    PageUp: () => navigate(-15),
    Home: () => select(0),
    End: () => select(state.rows.length - 1),
    Enter: () => state.selected >= 0 && select(state.selected),
    u: nextAttention,
    r: () => reloadList({ keepSelection: true }),
    f: () => $('filter').focus(),
    '/': () => $('search').focus(),
    s: chooseSort,
    V: chooseColumns,
    n: createRecord,
    ']': () => jump('entry', true),
    '[': () => jump('entry', false),
    '}': () => jump('section', true),
    '{': () => jump('section', false),
    v: () => setView(state.view === 'full' ? 'conversation' : 'full'),
    i: () => openLightbox(0),
    o: chooseImageToOpen,
    L: chooseLink,
    D: chooseAttachment,
    '?': showHelp,
  };
  for (const action of ACTIONS) keys[action.key] = () => {
    const ticket = state.detailCurrent ? target() : null;
    const kind = ticket && state.kinds.get(ticket.kind);
    if (!kind || kind.readOnly || (action.needs && !action.needs(kind))) return;
    runAction(action.id, ticket);
  };

  window.addEventListener('keydown', (event) => {
    if (event.key === 'F5' || ((event.ctrlKey || event.metaKey) && event.key === 'r')) {
      // A webview reload would drop the running action's questions.
      event.preventDefault();
      if (!$('app').hidden) reloadList({ keepSelection: true });
      return;
    }
    if ($('app').hidden || dialogs.modalOpen()) return;
    if (!$('lightbox').hidden) {
      lightboxKey(event);
      return;
    }
    if (event.key === 'Escape') {
      hideContextMenu();
      if (typing()) /** @type {HTMLElement} */ (document.activeElement).blur();
      return;
    }
    if (typing() || event.ctrlKey || event.metaKey || event.altKey) return;
    const focused = document.activeElement;
    if ((focused instanceof HTMLButtonElement || focused instanceof HTMLAnchorElement) && ['Enter', ' '].includes(event.key)) return;
    const handler = keys[event.key];
    if (handler) {
      event.preventDefault();
      handler();
    }
  });
  $('help-button').addEventListener('click', showHelp);
  window.addEventListener('mousedown', (event) => {
    if (!(event.target instanceof Element) || !event.target.closest('#context-menu')) hideContextMenu();
  });
  window.addEventListener('blur', hideContextMenu);
  window.addEventListener('contextmenu', (event) => {
    if (!typing(/** @type {Element} */ (event.target))) event.preventDefault();
  });
  window.addEventListener('resize', fillViewport);
}

// ---------------------------------------------------------------------------------------

async function main() {
  setupLogin();
  setupList();
  setupDetail();
  setupLightbox();
  setupSplitters();
  setupKeys();
  await listen('prompt', answerPrompt);
  await listen('action-done', actionDone);
  await listen('warning', (text) => banner(text));
  // Questions of a flow started before a reload can no longer be answered.
  await invoke('cancel_prompts');
  await bootstrap();
}

main().catch((error) => {
  document.body.textContent = `spc-gui failed to start: ${message(error)}`;
});
