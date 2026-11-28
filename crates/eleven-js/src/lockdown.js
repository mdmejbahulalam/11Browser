// Last init script. Page scripts must not reach the runtime's op table.
// bootstrap.js, browser.js and fetch.js captured `Deno.core.ops` in closures
// before this runs, so removing the global does not affect them.
(() => {
  "use strict";
  for (const name of ["Deno", "__bootstrap"]) {
    if (name in globalThis) {
      try {
        delete globalThis[name];
      } catch (_) { /* non-configurable: replaced below */ }
      if (name in globalThis) {
        Object.defineProperty(globalThis, name, { value: undefined, configurable: true });
      }
    }
  }
})();
