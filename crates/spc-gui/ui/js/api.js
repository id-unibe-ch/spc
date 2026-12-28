// Thin wrappers around the Tauri IPC (global API, no bundler).

const tauri = window.__TAURI__;

/**
 * Calls a backend command; errors arrive as strings.
 * @template T
 * @param {string} command
 * @param {Record<string, unknown>} [args]
 * @returns {Promise<T>}
 */
export function invoke(command, args) {
  return tauri.core.invoke(command, args);
}

/**
 * @param {string} event
 * @param {(payload: any) => void} handler
 */
export function listen(event, handler) {
  return tauri.event.listen(event, (message) => handler(message.payload));
}

// `spc-img://localhost/` (Linux, macOS) or `http://spc-img.localhost/` (Windows).
const imageBase = tauri.core.convertFileSrc('', 'spc-img');

/** URL of image `index` (0-based) of the detail loaded as `generation`. */
export function imageUrl(generation, index) {
  return `${imageBase}${generation}/${index}`;
}

/** Error text of a rejected invoke. */
export function message(error) {
  if (typeof error === 'string') return error;
  if (error && typeof error.message === 'string') return error.message;
  return String(error);
}
