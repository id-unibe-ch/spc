// Modal dialogs: picker, input, confirmation with preview, and the Markdown editor.
// Every dialog resolves `null` when cancelled (Esc, backdrop, Cancel).

import { invoke } from './api.js';
import { $, h, replace } from './dom.js';

/** @type {{ close: (value: any) => void }[]} */
const stack = [];

export function modalOpen() {
  return stack.length > 0;
}

/** Cancels every open dialog, e.g. after the backend dropped its questions. */
export function closeAll() {
  while (stack.length) stack[stack.length - 1].close(null);
}

/**
 * Opens a modal; `build` fills it and gets `done(value)` to close it.
 * @param {{ title: string, wide?: boolean, guardClose?: () => boolean | Promise<boolean> }} options
 * @param {(parts: { body: HTMLElement, footer: HTMLElement, done: (value: any) => void }) => HTMLElement | void} build
 * @returns {Promise<any>}
 */
function modal(options, build) {
  return new Promise((resolve) => {
    const previousFocus = document.activeElement;
    const body = h('div', { class: 'modal-body' });
    const footer = h('footer');
    const dialog = h(
      'div',
      { class: options.wide ? 'modal wide' : 'modal', role: 'dialog', 'aria-modal': 'true' },
      h('header', null, options.title),
      body,
      footer,
    );
    const backdrop = h('div', { class: 'modal-backdrop' }, dialog);
    const entry = {
      close(value) {
        const index = stack.indexOf(entry);
        if (index < 0) return;
        stack.splice(index, 1);
        backdrop.remove();
        if (previousFocus instanceof HTMLElement) previousFocus.focus();
        resolve(value);
      },
    };
    const cancel = async () => {
      if (!options.guardClose || (await options.guardClose())) entry.close(null);
    };
    backdrop.addEventListener('mousedown', (event) => {
      if (event.target === backdrop) cancel();
    });
    dialog.addEventListener('keydown', (event) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        cancel();
      }
    });
    stack.push(entry);
    $('modal-root').append(backdrop);
    const focus = build({ body, footer, done: entry.close });
    (focus ?? dialog.querySelector('input, textarea, button'))?.focus();
  });
}

/**
 * Terms of `query` that all have to occur in a label (case-insensitive).
 * @param {string} query
 */
function terms(query) {
  return query.toLowerCase().split(/\s+/).filter(Boolean);
}

/** Label with the matched terms highlighted. */
function highlight(label, words) {
  if (!words.length) return [label];
  const lower = label.toLowerCase();
  const marks = new Array(label.length).fill(false);
  for (const word of words) {
    let at = lower.indexOf(word);
    while (at >= 0) {
      marks.fill(true, at, at + word.length);
      at = lower.indexOf(word, at + word.length);
    }
  }
  const parts = [];
  let start = 0;
  for (let i = 1; i <= label.length; i++) {
    if (i === label.length || marks[i] !== marks[start]) {
      const text = label.slice(start, i);
      parts.push(marks[start] ? h('mark', null, text) : text);
      start = i;
    }
  }
  return parts;
}

/**
 * Searchable list; resolves the chosen index.
 * @param {{ prompt: string, labels: string[], default?: number }} question
 * @returns {Promise<number | null>}
 */
export function pick({ prompt, labels, default: initial = 0 }) {
  return modal({ title: prompt }, ({ body, footer, done }) => {
    const search = h('input', { type: 'text', placeholder: 'Type to filter…', 'aria-label': 'Filter' });
    const list = h('ul', { class: 'choices', role: 'listbox' });
    /** @type {number[]} */
    let visible = [];
    let active = 0;

    const render = () => {
      const words = terms(search.value);
      visible = labels
        .map((label, index) => ({ label, index }))
        .filter(({ label }) => words.every((word) => label.toLowerCase().includes(word)))
        .map(({ index }) => index);
      active = Math.min(active, Math.max(visible.length - 1, 0));
      replace(
        list,
        visible.length
          ? visible.map((index, position) =>
              h(
                'li',
                {
                  role: 'option',
                  class: position === active ? 'active' : null,
                  'aria-selected': position === active ? 'true' : 'false',
                  onmousedown: (event) => event.preventDefault(),
                  onclick: () => done(index),
                  onmousemove: () => {
                    if (active !== position) {
                      active = position;
                      mark();
                    }
                  },
                },
                highlight(labels[index], words),
              ),
            )
          : h('li', { class: 'none' }, 'No matches'),
      );
    };
    const mark = () => {
      [...list.children].forEach((item, position) => {
        item.classList.toggle('active', position === active);
        item.setAttribute('aria-selected', position === active ? 'true' : 'false');
      });
      list.children[active]?.scrollIntoView({ block: 'nearest' });
    };

    search.addEventListener('input', () => {
      active = 0;
      render();
    });
    search.addEventListener('keydown', (event) => {
      const page = 10;
      const moves = { ArrowDown: 1, ArrowUp: -1, PageDown: page, PageUp: -page };
      if (event.key in moves) {
        event.preventDefault();
        active = Math.max(0, Math.min(visible.length - 1, active + moves[event.key]));
        mark();
      } else if (event.key === 'Enter') {
        event.preventDefault();
        if (visible.length) done(visible[active]);
      }
    });

    body.append(search, list);
    footer.append(
      h('span', { class: 'hint' }, `${labels.length} choices · ↑↓ Enter`),
      h('button', { onclick: () => done(null) }, 'Cancel'),
      h(
        'button',
        { class: 'primary', onclick: () => visible.length && done(visible[active]) },
        'Select',
      ),
    );
    render();
    active = Math.max(0, visible.indexOf(initial));
    mark();
    return search;
  });
}

/**
 * Single-line text.
 * @param {{ prompt: string, initial?: string }} question
 * @returns {Promise<string | null>}
 */
export function input({ prompt, initial = '' }) {
  return modal({ title: prompt }, ({ body, footer, done }) => {
    const field = h('input', { type: 'text', value: initial });
    field.addEventListener('keydown', (event) => {
      if (event.key === 'Enter') {
        event.preventDefault();
        done(field.value);
      }
    });
    body.append(field);
    footer.append(
      h('button', { onclick: () => done(null) }, 'Cancel'),
      h('button', { class: 'primary', onclick: () => done(field.value) }, 'OK'),
    );
    setTimeout(() => field.select());
    return field;
  });
}

/**
 * Shows what will be sent; resolves `true` only when confirmed.
 * @param {{ prompt: string, preview?: string }} question
 * @returns {Promise<boolean>}
 */
export function confirm({ prompt, preview = '' }) {
  return modal({ title: prompt }, ({ body, footer, done }) => {
    if (preview.trim()) body.append(h('pre', { class: 'preview' }, preview));
    const yes = h('button', { class: 'primary', onclick: () => done(true) }, 'Yes');
    body.parentElement?.addEventListener('keydown', (event) => {
      if (event.target instanceof HTMLButtonElement && event.key === 'Enter') return;
      if (event.key === 'y' || event.key === 'Y') done(true);
      if (event.key === 'n' || event.key === 'N') done(false);
    });
    footer.append(
      h('span', { class: 'hint' }, 'y / n'),
      h('button', { onclick: () => done(false) }, 'No'),
      yes,
    );
    return yes;
  }).then((value) => value === true);
}

/**
 * Markdown editor with live preview and the ticket context beside it. An empty text aborts,
 * like the external editor of the CLI.
 * @param {{ initial?: string, context?: [string, string][], title?: string }} question
 * @returns {Promise<string | null>}
 */
export function compose({ initial = '', context = [], title = 'Compose' }) {
  let area;
  const mayDiscard = async () =>
    area.value === initial || area.value.trim() === '' || confirm({ prompt: 'Discard the text you wrote?' });
  return modal(
    { title, wide: true, guardClose: mayDiscard },
    ({ body, footer, done }) => {
      area = h('textarea', { spellcheck: 'true', 'aria-label': 'Text (Markdown)' });
      area.value = initial;
      const preview = h('div', { class: 'preview-pane document' });
      let timer = 0;
      let rendered = 0;
      const update = () => {
        clearTimeout(timer);
        timer = setTimeout(async () => {
          const request = ++rendered;
          try {
            const html = await invoke('preview_markdown', { text: area.value });
            if (request === rendered) preview.innerHTML = html;
          } catch {
            // The preview is optional.
          }
        }, 150);
      };
      area.addEventListener('input', update);
      const submit = () => done(area.value);
      area.addEventListener('keydown', (event) => {
        if (event.key === 'Enter' && (event.ctrlKey || event.metaKey)) {
          event.preventDefault();
          submit();
        }
        if (event.key === 'Tab' && !event.shiftKey && !event.ctrlKey) {
          event.preventDefault();
          area.setRangeText('    ', area.selectionStart, area.selectionEnd, 'end');
          update();
        }
      });
      preview.addEventListener('click', (event) => {
        if (event.target instanceof Element && event.target.closest('a')) event.preventDefault();
      });

      const editor = h('div', { class: 'editor-col' }, h('div', { class: 'col-title' }, 'Markdown'), area);
      const previewCol = h('div', { class: 'editor-col' }, h('div', { class: 'col-title' }, 'Preview'), preview);
      const columns = [editor, previewCol];
      if (context.length) {
        columns.push(
          h(
            'div',
            { class: 'editor-col context-col' },
            h('div', { class: 'col-title' }, 'Ticket'),
            h(
              'dl',
              { class: 'context' },
              context.map(([key, value]) => [h('dt', null, key), h('dd', null, value)]),
            ),
          ),
        );
      }
      body.append(h('div', { class: 'compose' }, columns));
      footer.append(
        h('span', { class: 'hint' }, 'Markdown · Ctrl+Enter sends · an empty text aborts'),
        h('button', { onclick: async () => (await mayDiscard()) && done(null) }, 'Cancel'),
        h('button', { class: 'primary', onclick: submit }, 'Continue'),
      );
      update();
      return area;
    },
  );
}

/**
 * Shows, hides, and reorders list columns; resolves the shown ids in order.
 * @param {{ available: { id: string, label: string }[], shown: string[], defaults: string[] }} set
 * @returns {Promise<string[] | null>}
 */
export function columns({ available, shown, defaults }) {
  return modal({ title: 'Columns' }, ({ body, footer, done }) => {
    const labels = new Map(available.map((column) => [column.id, column.label]));
    const list = h('ul', { class: 'column-list' });
    let rows = [];
    const arrange = (ids) => {
      rows = [
        ...ids.map((id) => ({ id, shown: true })),
        ...available.filter((column) => !ids.includes(column.id)).map(({ id }) => ({ id, shown: false })),
      ];
    };
    const move = (from, step) => {
      const to = from + step;
      if (to < 0 || to >= rows.length) return;
      [rows[from], rows[to]] = [rows[to], rows[from]];
      render();
      const buttons = list.children[to].querySelectorAll('button');
      const button = buttons[step < 0 ? 0 : 1];
      (button.disabled ? buttons[step < 0 ? 1 : 0] : button).focus();
    };
    const render = () => {
      replace(
        list,
        rows.map((row, index) => {
          const box = h('input', {
            type: 'checkbox',
            checked: row.shown,
            disabled: row.id === 'number',
            onchange: () => (row.shown = box.checked),
          });
          return h(
            'li',
            null,
            h('label', { class: 'grow' }, box, ` ${labels.get(row.id)}`),
            h('button', { title: 'Move up', disabled: index === 0, onclick: () => move(index, -1) }, '↑'),
            h('button', { title: 'Move down', disabled: index === rows.length - 1, onclick: () => move(index, 1) }, '↓'),
          );
        }),
      );
    };
    arrange(shown);
    render();
    body.append(list);
    footer.append(
      h(
        'button',
        {
          onclick: () => {
            arrange(defaults);
            render();
          },
        },
        'Defaults',
      ),
      h('button', { onclick: () => done(null) }, 'Cancel'),
      h('button', { class: 'primary', onclick: () => done(rows.filter((row) => row.shown).map((row) => row.id)) }, 'Save'),
    );
  });
}

/**
 * Read-only information.
 * @param {string} title
 * @param {Node} content
 */
export function info(title, content) {
  return modal({ title }, ({ body, footer, done }) => {
    body.append(content);
    const close = h('button', { class: 'primary', onclick: () => done(null) }, 'Close');
    footer.append(close);
    return close;
  });
}
