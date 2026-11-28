// Runtime-domain helper, installed into a page after it loads. It keeps the
// remote-object registry and turns JavaScript values into CDP RemoteObjects.
// Everything crosses the boundary as JSON.
(() => {
  "use strict";
  const MAX_OBJECTS = 20000;
  const MAX_PROPS = 10000;
  const objs = new Map();
  const groups = new Map();
  const pending = new Map();
  let seq = 0, pseq = 0, eseq = 0;
  // Indirect eval runs the client's expression in the global scope. That is
  // the purpose of Runtime.evaluate; the CDP client is the trusted party.
  const gEval = eval;

  const reg = (v, group) => {
    if (objs.size >= MAX_OBJECTS) throw new Error("Too many remote objects");
    const id = String(++seq);
    objs.set(id, v);
    if (group) {
      if (!groups.has(group)) groups.set(group, new Set());
      groups.get(group).add(id);
    }
    return id;
  };
  const get = (id) => {
    if (!objs.has(String(id))) throw new Error("Could not find object with given id");
    return objs.get(String(id));
  };
  const ctorName = (v) => {
    try {
      const c = v.constructor;
      return typeof c === "function" && c.name ? c.name : "Object";
    } catch (_) {
      return "Object";
    }
  };
  const subtypeOf = (v) => {
    if (Array.isArray(v)) return "array";
    if (v instanceof Error) return "error";
    if (v instanceof RegExp) return "regexp";
    if (v instanceof Date) return "date";
    if (v instanceof Map) return "map";
    if (v instanceof Set) return "set";
    if (v instanceof WeakMap) return "weakmap";
    if (v instanceof WeakSet) return "weakset";
    if (v instanceof Promise) return "promise";
    if (ArrayBuffer.isView(v)) return "typedarray";
    if (v instanceof ArrayBuffer) return "arraybuffer";
    if (typeof Node === "function" && v instanceof Node) return "node";
    return undefined;
  };
  const describe = (v, sub) => {
    try {
      if (sub === "error") return String(v.stack || v);
      if (sub === "array") return `Array(${v.length})`;
      if (sub === "regexp") return String(v);
      if (sub === "date") return String(v);
      if (sub === "map" || sub === "set") return `${ctorName(v)}(${v.size})`;
      if (sub === "node") return v.nodeName ? `${v.nodeName.toLowerCase()}` : ctorName(v);
    } catch (_) { /* fall through */ }
    return ctorName(v);
  };

  const wrap = (v, byValue, group) => {
    switch (typeof v) {
      case "undefined": return { type: "undefined" };
      case "boolean": return { type: "boolean", value: v };
      case "string": return { type: "string", value: v };
      case "number":
        if (Number.isNaN(v) || !Number.isFinite(v) || Object.is(v, -0)) {
          const u = Number.isNaN(v) ? "NaN" : Object.is(v, -0) ? "-0" : v > 0 ? "Infinity" : "-Infinity";
          return { type: "number", unserializableValue: u, description: u };
        }
        return { type: "number", value: v, description: String(v) };
      case "bigint": return { type: "bigint", unserializableValue: `${v}n`, description: `${v}n` };
      case "symbol": return { type: "symbol", description: v.toString(), objectId: reg(v, group) };
      case "function":
        return {
          type: "function", className: "Function",
          description: Function.prototype.toString.call(v), objectId: reg(v, group),
        };
      default:
    }
    if (v === null) return { type: "object", subtype: "null", value: null };
    if (byValue) {
      let text;
      try { text = JSON.stringify(v); } catch (_) { throw new Error("Object couldn't be returned by value"); }
      if (text === undefined) return { type: "undefined" };
      return { type: "object", value: JSON.parse(text) };
    }
    const sub = subtypeOf(v);
    const o = { type: "object", className: ctorName(v), description: describe(v, sub), objectId: reg(v, group) };
    if (sub) o.subtype = sub;
    return o;
  };

  const exceptionDetails = (e, group) => ({
    exceptionId: ++eseq,
    text: "Uncaught",
    lineNumber: 0,
    columnNumber: 0,
    exception: wrap(e, false, group),
  });

  const decodeArg = (a) => {
    if (a && a.objectId !== undefined) return get(a.objectId);
    if (a && a.unserializableValue !== undefined) {
      const u = a.unserializableValue;
      if (u === "NaN") return NaN;
      if (u === "Infinity") return Infinity;
      if (u === "-Infinity") return -Infinity;
      if (u === "-0") return -0;
      if (/^-?\d+n$/.test(u)) return BigInt(u.slice(0, -1));
      throw new Error("Invalid unserializableValue");
    }
    return a ? a.value : undefined;
  };

  const settle = (value, p) => {
    if (p.awaitPromise && value && typeof value.then === "function") {
      const id = ++pseq;
      const slot = { state: "pending", p };
      pending.set(id, slot);
      Promise.resolve(value).then(
        (r) => { slot.state = "ok"; slot.v = r; },
        (e) => { slot.state = "err"; slot.v = e; },
      );
      return { pending: id };
    }
    return { result: wrap(value, p.returnByValue, p.group) };
  };

  const run = (p) => {
    try {
      let value;
      if (p.kind === "evaluate") {
        value = gEval(p.expression);
      } else {
        const fn = gEval(`(${p.functionDeclaration})`);
        if (typeof fn !== "function") throw new TypeError("functionDeclaration is not a function");
        const self = p.objectId !== undefined ? get(p.objectId) : globalThis;
        value = fn.apply(self, (p.args || []).map(decodeArg));
      }
      return settle(value, p);
    } catch (e) {
      return { exceptionDetails: exceptionDetails(e, p.group) };
    }
  };

  const poll = (id) => {
    const slot = pending.get(id);
    if (!slot) return { exceptionDetails: exceptionDetails(new Error("Promise was collected")) };
    if (slot.state === "pending") return { pending: id };
    pending.delete(id);
    try {
      if (slot.state === "err") return { exceptionDetails: exceptionDetails(slot.v, slot.p.group) };
      return { result: wrap(slot.v, slot.p.returnByValue, slot.p.group) };
    } catch (e) {
      return { exceptionDetails: exceptionDetails(e, slot.p.group) };
    }
  };

  const props = (p) => {
    const o = get(p.objectId);
    if (o === null || (typeof o !== "object" && typeof o !== "function")) {
      throw new Error("Object is not an object");
    }
    const result = [];
    for (const name of Object.getOwnPropertyNames(o).slice(0, MAX_PROPS)) {
      const d = Object.getOwnPropertyDescriptor(o, name);
      const e = { name, configurable: !!d.configurable, enumerable: !!d.enumerable, isOwn: true };
      if ("value" in d) {
        e.value = wrap(d.value, false, p.group);
        e.writable = !!d.writable;
      } else {
        e.get = d.get ? wrap(d.get, false, p.group) : { type: "undefined" };
        e.set = d.set ? wrap(d.set, false, p.group) : { type: "undefined" };
      }
      result.push(e);
    }
    return { result };
  };

  const release = (id) => { objs.delete(String(id)); };
  const releaseGroup = (g) => {
    for (const id of groups.get(g) || []) objs.delete(id);
    groups.delete(g);
  };

  // ---- DOM and Input domains ----
  const MAX_NODES = 100000;
  const nodes = new Map();
  const ids = new WeakMap();
  let nseq = 0;
  const focusedNow = () => {
    const a = document.activeElement;
    return a && a.nodeType === 1 && a !== document.body ? a : null;
  };
  const nid = (n) => {
    if (ids.has(n)) return ids.get(n);
    if (nodes.size >= MAX_NODES) throw new Error("Too many DOM nodes referenced");
    const id = ++nseq;
    nodes.set(id, n);
    ids.set(n, id);
    return id;
  };
  const bad = (m) => Object.assign(new Error(m), { invalid: true });
  const nodeOf = (p) => {
    if (p.nodeId !== undefined) {
      const n = nodes.get(p.nodeId);
      if (!n) throw new Error("Could not find node with given id");
      return n;
    }
    if (p.objectId !== undefined) return get(p.objectId);
    if (p.backendNodeId !== undefined) {
      const n = nodes.get(p.backendNodeId);
      if (!n) throw new Error("No node with given id found");
      return n;
    }
    throw bad("Either nodeId, backendNodeId or objectId must be specified");
  };
  const describeNode = (n, depth, budget) => {
    const id = nid(n);
    const d = {
      nodeId: id, backendNodeId: id, nodeType: n.nodeType, nodeName: n.nodeName,
      localName: n.nodeType === 1 ? String(n.localName || n.nodeName).toLowerCase() : "",
      nodeValue: n.nodeType === 1 || n.nodeType === 9 ? "" : String(n.nodeValue ?? ""),
      childNodeCount: n.childNodes ? n.childNodes.length : 0,
    };
    if (n.nodeType === 1) {
      d.attributes = attrList(n);
    }
    if (n.nodeType === 9) {
      d.documentURL = String(n.URL || location.href);
      d.baseURL = d.documentURL;
    }
    if (depth !== 0 && n.childNodes && n.childNodes.length) {
      d.children = [];
      for (const c of Array.from(n.childNodes)) {
        if (budget.left-- <= 0) break;
        d.children.push(describeNode(c, depth - 1, budget));
      }
    }
    return d;
  };
  const fire = (el, type, props) => {
    const e = new Event(type, { bubbles: true, cancelable: true });
    for (const [k, v] of Object.entries(props || {})) {
      Object.defineProperty(e, k, { value: v, configurable: true });
    }
    el.dispatchEvent(e);
    return e;
  };
  const attrList = (n) => {
    const out = [];
    for (const name of (n.getAttributeNames ? n.getAttributeNames() : [])) out.push(name, n.getAttribute(name));
    return out;
  };
  const typeOf = (el) => String(el.getAttribute("type") || "text").toLowerCase();
  const isCheck = (el) => el.nodeName === "INPUT" && /^(checkbox|radio)$/.test(typeOf(el));
  const textual = (el) =>
    el && (el.nodeName === "TEXTAREA" ||
      (el.nodeName === "INPUT" && !/^(checkbox|radio|button|submit|reset|file|image)$/.test(typeOf(el))));
  const typeInto = (text) => {
    const el = focusedNow();
    if (!textual(el)) return;
    el.value = String(el.value ?? el.getAttribute("value") ?? "") + text;
    fire(el, "input", { data: text, inputType: "insertText" });
  };
  // ---- synthetic layout -----------------------------------------------------
  // There is no layout engine yet. Every element gets its own 780x16 slot,
  // stacked in document order, 20 px apart. That is enough for clients that
  // click by coordinates (a quad for an element, hit-testing a point back to
  // one element). Real geometry comes with the render feature.
  const SLOT_H = 20, BOX_H = 16, BOX_X = 10, BOX_W = 780, MAX_ELEMENTS = 50000;
  const allElements = () => Array.from(document.querySelectorAll("*")).slice(0, MAX_ELEMENTS);
  // Real geometry when the host installed a layout hook (see `__elevenLayout`
  // in the engine bootstrap); the synthetic slots otherwise.
  const L = globalThis.__elevenLayout;
  let hasLayoutCache = null;
  const hasLayout = () => {
    if (hasLayoutCache === null) hasLayoutCache = !!L && L.metrics() !== null;
    return hasLayoutCache;
  };
  const slotOf = (el) => {
    if (hasLayout()) {
      const b = L.box(el);
      return b ? { x: b[0], y: b[1], w: b[2], h: b[3] } : { x: 0, y: 0, w: 0, h: 0 };
    }
    const i = allElements().indexOf(el);
    if (i < 0) throw new Error("Node is detached from document");
    return { x: BOX_X, y: i * SLOT_H, w: BOX_W, h: BOX_H };
  };
  const quadOf = (el) => {
    const s = slotOf(el);
    return [s.x, s.y, s.x + s.w, s.y, s.x + s.w, s.y + s.h, s.x, s.y + s.h];
  };
  const hitTest = (x, y) => {
    if (hasLayout()) return L.hit(x, y);
    if (x < BOX_X || x >= BOX_X + BOX_W || y < 0) return null;
    const i = Math.floor(y / SLOT_H);
    if (y - i * SLOT_H >= BOX_H) return null;
    return allElements()[i] ?? null;
  };
  if (typeof Element.prototype.getBoundingClientRect !== "function") {
    Element.prototype.getBoundingClientRect = function getBoundingClientRect() {
      const s = slotOf(this);
      return { x: s.x, y: s.y, left: s.x, top: s.y, width: s.w, height: s.h, right: s.x + s.w, bottom: s.y + s.h };
    };
  }
  const viewH = () => (hasLayout() ? L.metrics()[1] : Math.max(600, allElements().length * SLOT_H));
  const viewW = () => (hasLayout() ? L.metrics()[0] : 800);
  const isRoot = (el) => el === document.documentElement;
  const sizeProps = {
    clientWidth() { return isRoot(this) ? viewW() : hasLayout() ? slotOf(this).w : 800; },
    clientHeight() { return isRoot(this) ? viewH() : hasLayout() ? slotOf(this).h : viewH(); },
    offsetWidth() { return hasLayout() ? slotOf(this).w : 800; },
    offsetHeight() { return hasLayout() ? slotOf(this).h : BOX_H; },
    offsetLeft() { return hasLayout() ? slotOf(this).x : BOX_X; },
    offsetTop() { return hasLayout() ? slotOf(this).y : 0; },
    scrollWidth() { return hasLayout() ? Math.max(slotOf(this).w, isRoot(this) ? viewW() : 0) : 800; },
    scrollHeight() { return hasLayout() ? (isRoot(this) ? Math.max(L.metrics()[2], viewH()) : slotOf(this).h) : viewH(); },
  };
  for (const [name, get] of Object.entries(sizeProps)) {
    if (!(name in Element.prototype)) {
      Object.defineProperty(Element.prototype, name, { configurable: true, get });
    }
  }
  if (typeof Element.prototype.getClientRects !== "function") {
    Element.prototype.getClientRects = function getClientRects() {
      return [this.getBoundingClientRect()];
    };
  }
  if (typeof Element.prototype.scrollIntoView !== "function") {
    Element.prototype.scrollIntoView = function scrollIntoView() {};
  }
  if (typeof globalThis.getComputedStyle !== "function") {
    // No CSS engine: defaults overlaid with the element's inline style only.
    const DEFAULTS = {
      display: "block", visibility: "visible", opacity: "1", "pointer-events": "auto",
      position: "static", cursor: "auto", "overflow-x": "visible", "overflow-y": "visible",
    };
    globalThis.getComputedStyle = function getComputedStyle(el) {
      const props = { ...DEFAULTS };
      const inline = (el && el.getAttribute && el.getAttribute("style")) || "";
      for (const part of inline.split(";")) {
        const i = part.indexOf(":");
        if (i > 0) props[part.slice(0, i).trim().toLowerCase()] = part.slice(i + 1).trim();
      }
      const camel = (k) => k.replace(/-([a-z])/g, (_, c) => c.toUpperCase());
      const out = {
        getPropertyValue: (k) => props[String(k).toLowerCase()] ?? "",
        getPropertyPriority: () => "",
      };
      for (const [k, v] of Object.entries(props)) { out[camel(k)] = v; out[k] = v; }
      return out;
    };
  }
  for (const [name, get] of [["innerWidth", viewW], ["innerHeight", viewH]]) {
    if (!(name in globalThis)) Object.defineProperty(globalThis, name, { configurable: true, get });
  }
  // Hit testing on the synthetic layout: the element under a point, innermost first.
  if (typeof document.elementsFromPoint !== "function") {
    const chain = (x, y) => {
      const out = [];
      for (let n = hitTest(x, y); n && n.nodeType === 1; n = n.parentElement) out.push(n);
      return out;
    };
    Object.defineProperty(Object.getPrototypeOf(document), "elementsFromPoint", {
      configurable: true, value: function elementsFromPoint(x, y) { return chain(x, y); },
    });
    Object.defineProperty(Object.getPrototypeOf(document), "elementFromPoint", {
      configurable: true, value: function elementFromPoint(x, y) { return chain(x, y)[0] ?? null; },
    });
  }
  for (const m of ["select", "setSelectionRange"]) {
    if (typeof Element.prototype[m] !== "function") {
      Element.prototype[m] = function () {}; // no text selection model
    }
  }
  if (!("type" in Element.prototype)) {
    // Reflects the attribute for form controls; undefined for other tags.
    Object.defineProperty(Element.prototype, "type", {
      configurable: true,
      get() {
        const t = this.localName;
        if (t === "input") return (this.getAttribute("type") || "text").toLowerCase();
        if (t === "button") return (this.getAttribute("type") || "submit").toLowerCase();
        if (t === "select") return this.hasAttribute("multiple") ? "select-multiple" : "select-one";
        if (t === "textarea") return "textarea";
        return this.getAttribute("type") ?? undefined;
      },
      set(v) { this.setAttribute("type", String(v)); },
    });
  }
  if (typeof Element.prototype.checkVisibility !== "function") {
    // Inline-style only: display:none on the element or an ancestor hides it.
    Element.prototype.checkVisibility = function checkVisibility(opts) {
      for (let n = this; n && n.nodeType === 1; n = n.parentElement) {
        const s = globalThis.getComputedStyle(n);
        if (s.display === "none") return false;
        if (n === this && opts && (opts.checkVisibilityCSS || opts.visibilityProperty) &&
            (s.visibility === "hidden" || s.visibility === "collapse")) return false;
        if (n === this && opts && (opts.checkOpacity || opts.opacityProperty) && s.opacity === "0") return false;
      }
      return true;
    };
  }
  if (typeof globalThis.MutationObserver !== "function") {
    // Inert: accepts observe/disconnect but never reports records.
    globalThis.MutationObserver = class MutationObserver {
      constructor(cb) { this.cb = cb; }
      observe() {}
      disconnect() {}
      takeRecords() { return []; }
    };
  }
  if (typeof globalThis.IntersectionObserver !== "function") {
    // Everything counts as fully visible.
    globalThis.IntersectionObserver = class IntersectionObserver {
      constructor(cb) { this.cb = cb; this.els = []; }
      observe(el) {
        this.els.push(el);
        Promise.resolve().then(() => this.cb([{ target: el, isIntersecting: true, intersectionRatio: 1 }], this));
      }
      unobserve() {}
      disconnect() { this.els = []; }
      takeRecords() { return []; }
    };
  }

  const mouse = (p) => {
    if (p.nodeId === undefined && typeof p.x === "number" && typeof p.y === "number") {
      const hit = hitTest(p.x, p.y);
      if (!hit) return {};
      p = { ...p, nodeId: nid(hit) };
    }
    if (p.nodeId === undefined) throw bad("x and y (or nodeId) expected");
    const el = nodeOf(p);
    if (el.nodeType !== 1) throw bad("nodeId is not an element");
    const props = { button: 0, clientX: p.x || 0, clientY: p.y || 0, detail: p.clickCount || 1 };
    if (p.type === "mousePressed") {
      fire(el, "mousedown", props);
      el.focus();
    } else if (p.type === "mouseReleased") {
      fire(el, "mouseup", props);
      if (isCheck(el)) el.checked = typeOf(el) === "radio" ? true : !el.checked;
      const c = fire(el, "click", props);
      if (isCheck(el) && !c.defaultPrevented) {
        fire(el, "input", {});
        fire(el, "change", {});
      }
    } else if (p.type !== "mouseMoved" && p.type !== "mouseWheel") {
      throw bad("Unknown mouse event type: " + p.type);
    }
    return {};
  };
  const key = (p) => {
    const focused = focusedNow();
    const target = focused || document.body;
    const props = { key: p.key || "", code: p.code || "" };
    if (p.type === "keyDown" || p.type === "rawKeyDown") {
      fire(target, "keydown", props);
      if (p.key === "Backspace" && textual(focused)) {
        focused.value = String(focused.value ?? focused.getAttribute("value") ?? "").slice(0, -1);
        fire(focused, "input", { inputType: "deleteContentBackward" });
      } else if (p.text) typeInto(p.text);
    } else if (p.type === "keyUp") fire(target, "keyup", props);
    else if (p.type === "char") { if (p.text) typeInto(p.text); }
    else throw bad("Unknown key event type: " + p.type);
    return {};
  };
  const dom = (m, p) => {
    switch (m) {
      case "DOM.getDocument": {
        const depth = p.depth === undefined ? 1 : p.depth;
        return { root: describeNode(document, depth < 0 ? 1e9 : depth, { left: 50000 }) };
      }
      case "DOM.describeNode": {
        const depth = p.depth === undefined ? 1 : p.depth;
        return { node: describeNode(nodeOf(p), depth < 0 ? 1e9 : depth, { left: 50000 }) };
      }
      case "DOM.querySelector": {
        if (typeof p.selector !== "string") throw bad("selector: string value expected");
        const r = nodeOf(p).querySelector(p.selector);
        return { nodeId: r ? nid(r) : 0 };
      }
      case "DOM.querySelectorAll": {
        if (typeof p.selector !== "string") throw bad("selector: string value expected");
        return { nodeIds: Array.from(nodeOf(p).querySelectorAll(p.selector)).slice(0, 10000).map(nid) };
      }
      case "DOM.getOuterHTML": {
        const n = nodeOf(p);
        const el = n.nodeType === 9 ? n.documentElement : n;
        return { outerHTML: el ? (el.outerHTML ?? String(el.nodeValue)) : "" };
      }
      case "DOM.getAttributes": {
        return { attributes: attrList(nodeOf(p)) };
      }
      case "DOM.resolveNode":
        return { object: wrap(nodeOf(p), false, p.objectGroup) };
      case "DOM.requestNode": {
        const n = get(p.objectId);
        if (!n || typeof n.nodeType !== "number") throw new Error("Object is not a node");
        return { nodeId: nid(n) };
      }
      case "DOM.focus": {
        const n = nodeOf(p);
        if (typeof n.focus === "function") n.focus();
        return {};
      }
      case "DOM.getContentQuads": {
        const n = nodeOf(p);
        const s = slotOf(n);
        if (hasLayout() && s.w === 0 && s.h === 0) return { quads: [] };
        return { quads: [quadOf(n)] };
      }
      case "DOM.getBoxModel": {
        const n = nodeOf(p);
        const q = quadOf(n);
        const s = slotOf(n);
        return { model: { content: q, padding: q, border: q, margin: q, width: s.w, height: s.h } };
      }
      case "DOM.scrollIntoViewIfNeeded": nodeOf(p); return {};
      case "Page.getLayoutMetrics": {
        const h = viewH();
        const ch = hasLayout() ? Math.max(L.metrics()[2], h) : h;
        const vp = { pageX: 0, pageY: 0, clientWidth: viewW(), clientHeight: h };
        return {
          layoutViewport: vp, visualViewport: { ...vp, offsetX: 0, offsetY: 0, scale: 1, zoom: 1 },
          contentSize: { x: 0, y: 0, width: viewW(), height: ch },
          cssLayoutViewport: vp, cssVisualViewport: { ...vp, offsetX: 0, offsetY: 0, scale: 1, zoom: 1 },
          cssContentSize: { x: 0, y: 0, width: viewW(), height: ch },
        };
      }
      case "Input.dispatchMouseEvent": return mouse(p);
      case "Input.dispatchKeyEvent": return key(p);
      case "Input.insertText":
        if (typeof p.text !== "string") throw bad("text: string value expected");
        typeInto(p.text);
        return {};
      default: throw new Error(`'${m}' wasn't found`);
    }
  };
  const domCall = (a) => {
    try {
      return { result: dom(a.method, a.params || {}) };
    } catch (e) {
      return { error: String(e && e.message || e), invalid: !!(e && e.invalid) };
    }
  };

  Object.defineProperty(globalThis, "__cdp", {
    value: Object.freeze({ run, poll, props, release, releaseGroup, dom: domCall }),
    enumerable: false, configurable: true,
  });
})();
