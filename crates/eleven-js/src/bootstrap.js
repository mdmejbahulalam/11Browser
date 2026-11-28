// DOM core shim. Runs once per engine before any page script.
// Nodes are thin wrappers over [index, generation] handles into the Rust DOM.
(() => {
  "use strict";
  const op = Deno.core.ops.op_eleven_dom;
  // Rust DomError messages -> DOMException names (DOMException is defined in
  // browser.js, so it is looked up when an error actually happens).
  const DOM_ERRORS = [
    ["cannot insert a node into itself", "HierarchyRequestError"],
    ["node cannot have children", "HierarchyRequestError"],
    ["reference node is not a child", "NotFoundError"],
    ["node was removed", "InvalidStateError"],
  ];
  const call = (method, ...args) => {
    try {
      return op(method, args);
    } catch (e) {
      const msg = e && e.message ? String(e.message) : "";
      for (const [prefix, name] of DOM_ERRORS) {
        if (msg.includes(prefix) && typeof globalThis.DOMException === "function") {
          throw new globalThis.DOMException(msg, name);
        }
      }
      throw e;
    }
  };
  const REF = Symbol("ref");
  let cache = new Map();

  const ref = (n) => {
    if (!n || !n[REF]) throw new TypeError("argument is not a Node");
    return n[REF];
  };
  const wrap = (r) => {
    if (r === null) return null;
    const [i, g] = r;
    const hit = cache.get(i);
    if (hit && hit.g === g) return hit.n;
    const t = call("info", r).t;
    const Cls = { 1: Element, 3: Text, 8: Comment, 9: Document, 11: DocumentFragment }[t] || Node;
    const n = Object.create(Cls.prototype);
    Object.defineProperty(n, REF, { value: r });
    cache.set(i, { g, n });
    return n;
  };
  const wrapAll = (rs) => rs.map(wrap);
  const info = (n) => call("info", ref(n));

  // ---- errors, events -------------------------------------------------------
  const errors = [];
  const reportError = (e) => { errors.push(String((e && e.stack) || e)); };
  const LISTENERS = Symbol("listeners");
  const STATE = Symbol("state");
  let clock = 0; // virtual milliseconds

  class Event {
    constructor(type, init = {}) {
      if (arguments.length === 0) throw new TypeError("Event type is required");
      Object.defineProperty(this, STATE, { value: { stop: false, stopImm: false, busy: false } });
      this.type = String(type);
      this.bubbles = !!init.bubbles;
      this.cancelable = !!init.cancelable;
      this.composed = !!init.composed;
      this.defaultPrevented = false;
      this.target = null;
      this.currentTarget = null;
      this.eventPhase = 0;
      this.isTrusted = false;
      this.timeStamp = clock;
    }
    stopPropagation() { this[STATE].stop = true; }
    stopImmediatePropagation() { this[STATE].stop = this[STATE].stopImm = true; }
    preventDefault() { if (this.cancelable) this.defaultPrevented = true; }
  }
  Event.NONE = 0; Event.CAPTURING_PHASE = 1; Event.AT_TARGET = 2; Event.BUBBLING_PHASE = 3;
  class CustomEvent extends Event {
    constructor(type, init = {}) { super(type, init); this.detail = init.detail ?? null; }
  }

  // UI event family: plain data holders (the engine dispatches them like any Event).
  const withInit = (defaults) => (self, init) => {
    for (const [k, v] of Object.entries(defaults)) self[k] = init[k] ?? v;
  };
  const uiInit = withInit({ detail: 0, view: null });
  const mouseInit = withInit({
    screenX: 0, screenY: 0, clientX: 0, clientY: 0, button: 0, buttons: 0,
    ctrlKey: false, shiftKey: false, altKey: false, metaKey: false, relatedTarget: null,
  });
  const keyInit = withInit({
    key: "", code: "", location: 0, repeat: false, isComposing: false,
    ctrlKey: false, shiftKey: false, altKey: false, metaKey: false,
  });
  class UIEvent extends Event {
    constructor(type, init = {}) { super(type, init); uiInit(this, init); }
  }
  class MouseEvent extends UIEvent {
    constructor(type, init = {}) { super(type, init); mouseInit(this, init); }
  }
  class PointerEvent extends MouseEvent {
    constructor(type, init = {}) {
      super(type, init);
      this.pointerId = init.pointerId ?? 0;
      this.pointerType = init.pointerType ?? "mouse";
    }
  }
  class KeyboardEvent extends UIEvent {
    constructor(type, init = {}) { super(type, init); keyInit(this, init); }
    getModifierState(k) { return !!this[{ Control: "ctrlKey", Shift: "shiftKey", Alt: "altKey", Meta: "metaKey" }[k]]; }
  }
  class FocusEvent extends UIEvent {
    constructor(type, init = {}) { super(type, init); this.relatedTarget = init.relatedTarget ?? null; }
  }
  class InputEvent extends UIEvent {
    constructor(type, init = {}) {
      super(type, init);
      this.data = init.data ?? null;
      this.inputType = init.inputType ?? "";
      this.isComposing = !!init.isComposing;
    }
  }

  const removeListener = (target, type, l) => {
    l.removed = true;
    const list = target[LISTENERS]?.get(type);
    if (list) {
      const i = list.indexOf(l);
      if (i >= 0) list.splice(i, 1);
    }
  };
  // Inline `on<event>="..."` attributes: compiled on first use and cached per
  // element and source text. Runs before addEventListener listeners. Scope is
  // global (no document/form/element with-scopes).
  const INLINE = new WeakMap();
  const inlineHandler = (target, ev, phase) => {
    if (phase === "capture" || target.nodeType !== 1 || !/^[a-z]+$/.test(ev.type)) return;
    const src = target.getAttribute("on" + ev.type);
    if (src == null) return;
    let cache = INLINE.get(target);
    if (!cache) INLINE.set(target, (cache = new Map()));
    let fn = cache.get(ev.type);
    if (!fn || fn.src !== src) {
      try {
        fn = { src, call: new Function("event", src) };
      } catch (e) {
        fn = { src, call: null };
        reportError(e);
      }
      cache.set(ev.type, fn);
    }
    if (!fn.call) return;
    ev.currentTarget = target;
    try {
      if (fn.call.call(target, ev) === false) ev.preventDefault();
    } catch (e) { reportError(e); }
  };
  const invoke = (target, ev, phase) => {
    inlineHandler(target, ev, phase);
    if (ev[STATE].stopImm) return;
    const list = target[LISTENERS]?.get(ev.type);
    if (!list) return;
    ev.currentTarget = target;
    for (const l of [...list]) {
      if (l.removed) continue;
      if (phase === "capture" && !l.capture) continue;
      if (phase === "bubble" && l.capture) continue;
      if (l.once) removeListener(target, ev.type, l);
      try {
        if (typeof l.cb === "function") l.cb.call(target, ev);
        else l.cb.handleEvent(ev);
      } catch (e) { reportError(e); }
      if (ev[STATE].stopImm) break;
    }
  };

  class EventTarget {
    addEventListener(type, cb, opts) {
      const t = this ?? globalThis;
      if (cb == null) return;
      const o = typeof opts === "object" && opts !== null ? opts : { capture: !!opts };
      const capture = !!o.capture;
      type = String(type);
      const map = (t[LISTENERS] ??= new Map());
      const list = map.get(type) ?? [];
      if (list.some((l) => l.cb === cb && l.capture === capture)) return;
      list.push({ cb, capture, once: !!o.once, passive: !!o.passive, removed: false });
      map.set(type, list);
      if (o.signal) o.signal.addEventListener("abort", () => t.removeEventListener(type, cb, { capture }));
    }
    removeEventListener(type, cb, opts) {
      const t = this ?? globalThis;
      const capture = typeof opts === "object" && opts !== null ? !!opts.capture : !!opts;
      type = String(type);
      const l = t[LISTENERS]?.get(type)?.find((x) => x.cb === cb && x.capture === capture);
      if (l) removeListener(t, type, l);
    }
    dispatchEvent(ev) {
      const t = this ?? globalThis;
      if (!(ev instanceof Event)) throw new TypeError("argument is not an Event");
      const st = ev[STATE];
      if (st.busy) throw new Error("InvalidStateError: event is already being dispatched");
      st.busy = true; st.stop = st.stopImm = false;
      ev.target = t;
      const anc = [];
      if (t instanceof Node) {
        for (let n = t.parentNode; n; n = n.parentNode) anc.push(n);
        const top = anc.length ? anc[anc.length - 1] : t;
        if (top.nodeType === 9) anc.push(globalThis);
      }
      ev.eventPhase = 1;
      for (let i = anc.length - 1; i >= 0 && !st.stop; i--) invoke(anc[i], ev, "capture");
      if (!st.stop) { ev.eventPhase = 2; invoke(t, ev, "target"); }
      if (ev.bubbles) {
        ev.eventPhase = 3;
        for (let i = 0; i < anc.length && !st.stop; i++) invoke(anc[i], ev, "bubble");
      }
      ev.eventPhase = 0; ev.currentTarget = null; st.busy = false;
      return !ev.defaultPrevented;
    }
  }

  class Node extends EventTarget {
    constructor() {
      throw new TypeError("Illegal constructor");
    }
    get nodeType() { return info(this).t; }
    get nodeName() {
      const i = info(this);
      return i.t === 1 ? i.name.toUpperCase() : i.name;
    }
    get parentNode() { return wrap(info(this).parent); }
    get parentElement() {
      const p = this.parentNode;
      return p && p.nodeType === 1 ? p : null;
    }
    get firstChild() { return wrap(info(this).first); }
    get lastChild() { return wrap(info(this).last); }
    get previousSibling() { return wrap(info(this).prev); }
    get nextSibling() { return wrap(info(this).next); }
    get childNodes() { return wrapAll(call("children", ref(this))); }
    get ownerDocument() { return this.nodeType === 9 ? null : document; }
    hasChildNodes() { return info(this).first !== null; }
    get textContent() {
      const t = this.nodeType;
      return t === 9 || t === 10 ? null : call("textContent", ref(this));
    }
    set textContent(v) { call("setTextContent", ref(this), String(v ?? "")); }
    get isConnected() {
      for (let n = this; n; n = n.parentNode) if (n.nodeType === 9) return true;
      return false;
    }
    cloneNode(deep = false) {
      const t = this.nodeType;
      let c;
      if (t === 1) {
        c = document.createElement(this.localName);
        for (const a of this.attributes) c.setAttribute(a.name, a.value);
      } else if (t === 3) c = document.createTextNode(this.data);
      else if (t === 8) c = document.createComment(this.data);
      else if (t === 11) c = document.createDocumentFragment();
      else throw new TypeError("cloneNode: unsupported node type");
      if (deep) for (const k of this.childNodes) c.appendChild(k.cloneNode(true));
      return c;
    }
    contains(other) {
      for (let n = other; n; n = n.parentNode) if (n === this) return true;
      return false;
    }
    appendChild(child) {
      const added = child.nodeType === 11 ? [...child.childNodes] : [child];
      for (const c of added) call("append", ref(this), ref(c));
      mutated(this, { type: "childList", addedNodes: added, removedNodes: [] });
      return child;
    }
    insertBefore(child, before) {
      const b = before ? ref(before) : null;
      const added = child.nodeType === 11 ? [...child.childNodes] : [child];
      for (const c of added) call("insertBefore", ref(this), ref(c), b);
      mutated(this, { type: "childList", addedNodes: added, removedNodes: [] });
      return child;
    }
    removeChild(child) {
      call("removeChild", ref(this), ref(child));
      mutated(this, { type: "childList", addedNodes: [], removedNodes: [child] });
      return child;
    }
    remove() {
      const p = this.parentNode;
      call("detach", ref(this));
      if (p) mutated(p, { type: "childList", addedNodes: [], removedNodes: [this] });
    }
  }

  // ---- MutationObserver (childList/attributes/characterData, microtask delivery)
  const observers = new Set();
  const mutated = (target, rec) => {
    if (observers.size === 0) return;
    for (const o of observers) {
      for (const [t, opts] of o.targets) {
        const hit = t === target || (opts.subtree && t.contains(target));
        const want = rec.type === "childList" ? opts.childList
          : rec.type === "attributes"
            ? opts.attributes && (!opts.attributeFilter || opts.attributeFilter.includes(rec.attributeName))
            : opts.characterData;
        if (!hit || !want) continue;
        o.queue.push({
          type: rec.type, target, addedNodes: rec.addedNodes || [], removedNodes: rec.removedNodes || [],
          attributeName: rec.attributeName ?? null,
          oldValue: opts.attributeOldValue || opts.characterDataOldValue ? rec.oldValue ?? null : null,
          previousSibling: null, nextSibling: null,
        });
        if (!o.scheduled) {
          o.scheduled = true;
          queueMicrotask(() => {
            o.scheduled = false;
            const q = o.queue;
            o.queue = [];
            if (q.length) { try { o.cb(q, o.api); } catch (e) { reportError(e); } }
          });
        }
        break;
      }
    }
  };
  class MutationObserver {
    constructor(cb) {
      const st = { cb, targets: new Map(), queue: [], scheduled: false, api: this };
      Object.defineProperty(this, STATE, { value: st });
    }
    observe(target, opts = {}) {
      const o = { ...opts };
      if (o.attributes === undefined && (o.attributeFilter || o.attributeOldValue)) o.attributes = true;
      if (o.characterData === undefined && o.characterDataOldValue) o.characterData = true;
      if (!o.childList && !o.attributes && !o.characterData) {
        throw new TypeError("MutationObserver.observe: childList, attributes or characterData must be true");
      }
      const st = this[STATE];
      st.targets.set(target, o);
      observers.add(st);
    }
    disconnect() { const st = this[STATE]; st.targets.clear(); st.queue = []; observers.delete(st); }
    takeRecords() { const st = this[STATE]; const q = st.queue; st.queue = []; return q; }
  }
  globalThis.MutationObserver = MutationObserver;

  class DOMTokenList {
    #el;
    constructor(el) { this.#el = el; }
    #list() { return (this.#el.getAttribute("class") ?? "").split(/\s+/).filter(Boolean); }
    #save(l) { this.#el.setAttribute("class", l.join(" ")); }
    get length() { return this.#list().length; }
    get value() { return this.#el.getAttribute("class") ?? ""; }
    set value(v) { this.#el.setAttribute("class", String(v)); }
    item(i) { return this.#list()[i] ?? null; }
    contains(t) { return this.#list().includes(String(t)); }
    add(...ts) {
      const l = this.#list();
      for (const t of ts) if (!l.includes(String(t))) l.push(String(t));
      this.#save(l);
    }
    remove(...ts) {
      const s = new Set(ts.map(String));
      this.#save(this.#list().filter((x) => !s.has(x)));
    }
    toggle(t, force) {
      t = String(t);
      const has = this.contains(t);
      if (force === undefined ? has : !force) { this.remove(t); return false; }
      if (!has) this.add(t);
      return true;
    }
    replace(a, b) {
      const l = this.#list();
      const i = l.indexOf(String(a));
      if (i < 0) return false;
      l[i] = String(b);
      this.#save([...new Set(l)]);
      return true;
    }
    forEach(cb, t) { this.#list().forEach((x, i) => cb.call(t, x, i, this)); }
    [Symbol.iterator]() { return this.#list()[Symbol.iterator](); }
    toString() { return this.value; }
  }
  globalThis.DOMTokenList = DOMTokenList;

  class CharacterData extends Node {
    get data() { return call("data", ref(this)); }
    set data(v) {
      const old = call("data", ref(this));
      call("setData", ref(this), String(v));
      mutated(this, { type: "characterData", oldValue: old });
    }
    get nodeValue() { return this.data; }
    set nodeValue(v) { this.data = v; }
    get length() { return this.data.length; }
  }
  class Text extends CharacterData {}
  class Comment extends CharacterData {}

  class DocumentFragment extends Node {}

  const SHADOWS = new WeakMap();
  class ShadowRoot {
    #box;
    constructor(host, mode) {
      this.#box = document.createElement("div");
      Object.defineProperty(this, "host", { value: host });
      Object.defineProperty(this, "mode", { value: mode });
    }
    get nodeType() { return 11; }
    get innerHTML() { return this.#box.innerHTML; }
    set innerHTML(v) { this.#box.innerHTML = v; }
    get childNodes() { return this.#box.childNodes; }
    get children() { return this.#box.children; }
    get textContent() { return this.#box.textContent; }
    appendChild(n) { return this.#box.appendChild(n); }
    append(...n) { this.#box.append(...n); }
    querySelector(s) { return this.#box.querySelector(s); }
    querySelectorAll(s) { return this.#box.querySelectorAll(s); }
    getElementById(id) { return this.#box.querySelector("[id=" + JSON.stringify(String(id)) + "]"); }
  }
  globalThis.ShadowRoot = ShadowRoot;

  // A parsed, detached document (DOMParser results and <iframe srcdoc>). The
  // markup is parsed as a fragment inside a scratch element: `body` and
  // `documentElement` are that element, scripts do not run, and there is no
  // separate window or event loop.
  class MiniDocument {
    #box;
    constructor(html) {
      this.#box = document.createElement("div");
      this.#box.innerHTML = String(html);
    }
    get nodeType() { return 9; }
    get body() { return this.#box; }
    get documentElement() { return this.#box; }
    get head() { return this.#box.querySelector("title,meta,link,style") ? this.#box : null; }
    get title() { return (this.#box.querySelector("title")?.textContent ?? "").trim(); }
    get textContent() { return this.#box.textContent; }
    get childNodes() { return this.#box.childNodes; }
    get defaultView() { return null; }
    querySelector(s) { return this.#box.querySelector(s); }
    querySelectorAll(s) { return this.#box.querySelectorAll(s); }
    getElementById(id) { return this.#box.querySelector("[id=" + JSON.stringify(String(id)) + "]"); }
    createElement(t) { return document.createElement(t); }
    createTextNode(t) { return document.createTextNode(t); }
  }
  globalThis.DOMParser = class DOMParser {
    parseFromString(html, type) {
      if (!/html/.test(String(type))) throw new TypeError("DOMParser: only HTML is supported");
      return new MiniDocument(html);
    }
  };
  const FRAMES = new WeakMap();
  // <iframe src>: the page's own fetch (SSRF policy, cookies, interception) loads
  // the document after DOMContentLoaded and load; it is then a MiniDocument.
  const FRAME_HTML = new WeakMap();
  const loadFrames = () => {
    for (const el of document.querySelectorAll("iframe[src]")) {
      if (FRAME_HTML.has(el) || el.getAttribute("srcdoc") !== null) continue;
      FRAME_HTML.set(el, null);
      let url;
      try { url = new URL(el.getAttribute("src"), document.baseURI).href; } catch { continue; }
      if (!/^https?:/.test(url)) continue;
      fetch(url).then((r) => r.text()).then((t) => FRAME_HTML.set(el, { url, doc: new MiniDocument(t) }), () => {});
    }
  };
  globalThis.__elevenLoadFrames = loadFrames;
  const frameDoc = (el) => {
    if (el.localName === "iframe" && el.getAttribute("srcdoc") === null) {
      loadFrames();
      return FRAME_HTML.get(el)?.doc ?? null;
    }
    if (el.localName !== "iframe") return null;
    let f = FRAMES.get(el);
    if (!f || f.src !== el.getAttribute("srcdoc")) {
      f = { src: el.getAttribute("srcdoc"), doc: new MiniDocument(el.getAttribute("srcdoc")) };
      FRAMES.set(el, f);
    }
    return f.doc;
  };
  const defineFrameProps = () => Object.defineProperties(Element.prototype, {
    contentDocument: { get() { return frameDoc(this); }, configurable: true },
    contentWindow: {
      get() {
        const doc = frameDoc(this);
        return doc ? { document: doc, location: { href: FRAME_HTML.get(this)?.url ?? "about:srcdoc" }, parent: globalThis } : null;
      },
      configurable: true,
    },
  });

  const elementsOf = (n) => n.childNodes.filter((c) => c.nodeType === 1);

  const ParentNode = {
    querySelector(sel) { return wrap(call("query", ref(this), String(sel))); },
    querySelectorAll(sel) { return wrapAll(call("queryAll", ref(this), String(sel))); },
  };

  class Element extends Node {
    get tagName() { return this.nodeName; }
    get localName() { return info(this).name; }
    get namespaceURI() { return info(this).ns || null; }
    get id() { return this.getAttribute("id") ?? ""; }
    set id(v) { this.setAttribute("id", v); }
    get className() { return this.getAttribute("class") ?? ""; }
    set className(v) { this.setAttribute("class", v); }
    getAttribute(name) { return call("getAttr", ref(this), String(name)); }
    setAttribute(name, value) {
      const old = this.getAttribute(name);
      call("setAttr", ref(this), String(name), String(value));
      mutated(this, { type: "attributes", attributeName: String(name), oldValue: old });
    }
    removeAttribute(name) {
      const old = this.getAttribute(name);
      call("removeAttr", ref(this), String(name));
      if (old !== null) mutated(this, { type: "attributes", attributeName: String(name), oldValue: old });
    }
    get classList() { return new DOMTokenList(this); }
    get dataset() {
      const el = this;
      const key = (k) => "data-" + String(k).replace(/[A-Z]/g, (c) => "-" + c.toLowerCase());
      return new Proxy({}, {
        get: (_, k) => (typeof k === "string" ? el.getAttribute(key(k)) ?? undefined : undefined),
        set: (_, k, v) => { el.setAttribute(key(k), String(v)); return true; },
        has: (_, k) => typeof k === "string" && el.hasAttribute(key(k)),
        deleteProperty: (_, k) => { el.removeAttribute(key(k)); return true; },
        ownKeys: () => el.getAttributeNames().filter((n) => n.startsWith("data-"))
          .map((n) => n.slice(5).replace(/-([a-z])/g, (_m, c) => c.toUpperCase())),
        getOwnPropertyDescriptor: (_, k) => (typeof k === "string" && el.hasAttribute(key(k))
          ? { value: el.getAttribute(key(k)), enumerable: true, configurable: true, writable: true } : undefined),
      });
    }
    hasAttribute(name) { return this.getAttribute(name) !== null; }
    getAttributeNames() { return call("attrNames", ref(this)); }
    // A snapshot array of {name, value, localName} (not a live NamedNodeMap).
    get attributes() {
      return this.getAttributeNames().map((name) => ({
        name, localName: name, value: this.getAttribute(name),
      }));
    }
    get children() { return elementsOf(this); }
    get firstElementChild() { return elementsOf(this)[0] ?? null; }
    get lastElementChild() { return elementsOf(this).at(-1) ?? null; }
    get childElementCount() { return elementsOf(this).length; }
    get innerHTML() { return call("innerHTML", ref(this)); }
    set innerHTML(v) {
      const removed = [...this.childNodes];
      call("setInnerHTML", ref(this), String(v));
      mutated(this, { type: "childList", addedNodes: [...this.childNodes], removedNodes: removed });
    }
    get outerHTML() { return call("outerHTML", ref(this)); }
    matches(sel) { return call("matches", ref(this), String(sel)); }
    closest(sel) { return wrap(call("closest", ref(this), String(sel))); }
    // Parsed as plain markup in a scratch div (no context-sensitive parsing).
    insertAdjacentHTML(pos, html) {
      const box = document.createElement("div");
      box.innerHTML = String(html);
      const kids = [...box.childNodes];
      const where = String(pos).toLowerCase();
      for (const k of kids) {
        if (where === "beforeend") this.appendChild(k);
        else if (where === "afterbegin") this.insertBefore(k, this.firstChild);
        else if (where === "beforebegin") this.parentNode.insertBefore(k, this);
        else if (where === "afterend") this.parentNode.insertBefore(k, this.nextSibling);
        else throw new SyntaxError("insertAdjacentHTML: bad position");
      }
    }
    // <template>.content: the parser's template contents fragment.
    get content() {
      return this.localName === "template" ? wrap(call("templateContent", ref(this))) : undefined;
    }
    // A minimal shadow root: its own tree, not part of the light DOM, so
    // document-level queries do not see inside it and it is not rendered.
    attachShadow(init = {}) {
      if (SHADOWS.has(this)) throw new DOMException("Shadow root already attached", "InvalidStateError");
      const root = new ShadowRoot(this, init.mode === "closed" ? "closed" : "open");
      SHADOWS.set(this, root);
      return root;
    }
    get shadowRoot() {
      const r = SHADOWS.get(this);
      return r && r.mode === "open" ? r : null;
    }
    append(...nodes) {
      for (const n of nodes) {
        this.appendChild(typeof n === "string" ? document.createTextNode(n) : n);
      }
    }
    prepend(...nodes) {
      const first = this.firstChild;
      for (const n of nodes) {
        this.insertBefore(typeof n === "string" ? document.createTextNode(n) : n, first);
      }
    }
    before(...nodes) {
      const p = this.parentNode;
      if (!p) return;
      for (const n of nodes) {
        p.insertBefore(typeof n === "string" ? document.createTextNode(n) : n, this);
      }
    }
    after(...nodes) {
      const p = this.parentNode;
      if (!p) return;
      const next = this.nextSibling;
      for (const n of nodes) {
        p.insertBefore(typeof n === "string" ? document.createTextNode(n) : n, next);
      }
    }
    replaceWith(...nodes) {
      const p = this.parentNode;
      if (!p) return;
      const next = this.nextSibling;
      p.removeChild(this);
      for (const n of nodes) {
        p.insertBefore(typeof n === "string" ? document.createTextNode(n) : n, next);
      }
    }
    replaceChildren(...nodes) {
      while (this.firstChild) this.removeChild(this.firstChild);
      this.append(...nodes);
    }
  }
  Object.assign(Element.prototype, ParentNode);
  defineFrameProps();
  Object.assign(DocumentFragment.prototype, ParentNode);
  for (const [k, v] of Object.entries({
    ELEMENT_NODE: 1, ATTRIBUTE_NODE: 2, TEXT_NODE: 3, CDATA_SECTION_NODE: 4,
    PROCESSING_INSTRUCTION_NODE: 7, COMMENT_NODE: 8, DOCUMENT_NODE: 9,
    DOCUMENT_TYPE_NODE: 10, DOCUMENT_FRAGMENT_NODE: 11,
  })) {
    Object.defineProperty(Node, k, { value: v, enumerable: true });
    Object.defineProperty(Node.prototype, k, { value: v, enumerable: true });
  }

  // HTML element interfaces: constructors usable with `instanceof` (matched by
  // tag name; there is no per-tag prototype chain).
  const HTML_TAGS = {
    HTMLIFrameElement: "iframe", HTMLInputElement: "input", HTMLTextAreaElement: "textarea",
    HTMLSelectElement: "select", HTMLOptionElement: "option", HTMLButtonElement: "button",
    HTMLAnchorElement: "a", HTMLFormElement: "form", HTMLImageElement: "img",
    HTMLScriptElement: "script", HTMLBodyElement: "body", HTMLDivElement: "div",
    HTMLSpanElement: "span", HTMLLabelElement: "label", HTMLTableElement: "table",
    HTMLCanvasElement: "canvas", HTMLLinkElement: "link", HTMLStyleElement: "style",
    HTMLTemplateElement: "template", HTMLHeadElement: "head", HTMLHtmlElement: "html",
    HTMLParagraphElement: "p", HTMLUListElement: "ul", HTMLLIElement: "li",
  };
  const isHtmlEl = (o) => o instanceof Element && o.namespaceURI !== "http://www.w3.org/2000/svg";
  const htmlIface = (name, tag) => {
    const C = class {
      constructor() { throw new TypeError("Illegal constructor"); }
      static [Symbol.hasInstance](o) {
        return isHtmlEl(o) && (tag === null || o.localName === tag);
      }
    };
    Object.defineProperty(C, "name", { value: name });
    return C;
  };
  globalThis.__eleven_html_ifaces = { HTMLElement: htmlIface("HTMLElement", null) };
  for (const [n, t] of Object.entries(HTML_TAGS)) globalThis.__eleven_html_ifaces[n] = htmlIface(n, t);
  {
    const S = class {
      constructor() { throw new TypeError("Illegal constructor"); }
      static [Symbol.hasInstance](o) {
        return o instanceof Element && o.namespaceURI === "http://www.w3.org/2000/svg";
      }
    };
    Object.defineProperty(S, "name", { value: "SVGElement" });
    globalThis.__eleven_html_ifaces.SVGElement = S;
  }

  // Minimal inline `style`: a live view of the style attribute. There is no
  // CSS engine; names are not validated, values are kept as written.
  const parseStyle = (text) => {
    const m = new Map();
    for (const part of String(text ?? "").split(";")) {
      const i = part.indexOf(":");
      if (i > 0) m.set(part.slice(0, i).trim().toLowerCase(), part.slice(i + 1).trim());
    }
    return m;
  };
  const writeStyle = (el, m) => {
    const text = [...m].map(([k, v]) => `${k}: ${v};`).join(" ");
    if (text) el.setAttribute("style", text); else el.removeAttribute("style");
  };
  const kebab = (s) => (s === "cssFloat" ? "float" : s.replace(/[A-Z]/g, (c) => "-" + c.toLowerCase()));
  Object.defineProperty(Element.prototype, "style", {
    configurable: true,
    get() {
      const el = this;
      const api = {
        getPropertyValue: (n) => parseStyle(el.getAttribute("style")).get(String(n).toLowerCase()) ?? "",
        setProperty: (n, v) => {
          const m = parseStyle(el.getAttribute("style"));
          if (v === null || v === undefined || v === "") m.delete(String(n).toLowerCase());
          else m.set(String(n).toLowerCase(), String(v));
          writeStyle(el, m);
        },
        removeProperty: (n) => {
          const m = parseStyle(el.getAttribute("style"));
          const old = m.get(String(n).toLowerCase()) ?? "";
          m.delete(String(n).toLowerCase());
          writeStyle(el, m);
          return old;
        },
        item: (i) => [...parseStyle(el.getAttribute("style")).keys()][i] ?? "",
      };
      return new Proxy(api, {
        get(t, k) {
          if (k === "cssText") return el.getAttribute("style") ?? "";
          if (k === "length") return parseStyle(el.getAttribute("style")).size;
          if (typeof k !== "string") return undefined;
          if (k in t) return t[k];
          return t.getPropertyValue(kebab(k));
        },
        set(t, k, v) {
          if (k === "cssText") { el.setAttribute("style", String(v)); return true; }
          if (typeof k === "string") t.setProperty(kebab(k), v);
          return true;
        },
        has: (t, k) => k in t || k === "cssText" || k === "length",
      });
    },
    set(v) { this.setAttribute("style", String(v)); },
  });

  class Document extends Node {
    createElement(tag) { return wrap(call("createElement", String(tag))); }
    createTextNode(s) { return wrap(call("createText", String(s))); }
    createComment(s) { return wrap(call("createComment", String(s))); }
    createDocumentFragment() { return wrap(call("createFragment")); }
    get documentElement() { return elementsOf(this)[0] ?? null; }
    get head() { return this.querySelector("head"); }
    get body() { return this.querySelector("body"); }
    get title() {
      const t = this.querySelector("title");
      return t ? t.textContent.trim() : "";
    }
    getElementById(id) { return this.querySelector(`[id=${JSON.stringify(String(id))}]`); }
  }
  Object.assign(Document.prototype, ParentNode);

  // ---- focus ------------------------------------------------------------------
  // There is no layout, so any connected element can take focus.
  let focusedEl = null;
  Object.defineProperty(Document.prototype, "activeElement", {
    configurable: true,
    get() {
      return focusedEl && focusedEl.isConnected ? focusedEl : this.body;
    },
  });
  Element.prototype.focus = function focus() {
    if (!this.isConnected || focusedEl === this) return;
    const prev = focusedEl;
    focusedEl = this;
    if (prev) prev.dispatchEvent(new Event("blur"));
    this.dispatchEvent(new Event("focus"));
  };
  Element.prototype.blur = function blur() {
    if (focusedEl !== this) return;
    focusedEl = null;
    this.dispatchEvent(new Event("blur"));
  };

  // ---- timers (virtual clock; the host advances time) -----------------------
  const timers = new Map();
  let timerSeq = 0;
  let timerId = 0;
  const schedule = (cb, delay, args, repeat) => {
    if (typeof cb !== "function") throw new TypeError("timer callback must be a function");
    let ms = Math.max(0, Number(delay) || 0);
    if (repeat) ms = Math.max(1, ms);
    const id = ++timerId;
    timers.set(id, { id, at: clock + ms, seq: ++timerSeq, cb, args, every: repeat ? ms : 0 });
    return id;
  };
  const nextDue = () => {
    let best = null;
    for (const t of timers.values()) {
      if (!best || t.at < best.at || (t.at === best.at && t.seq < best.seq)) best = t;
    }
    return best;
  };
  const runNext = (limit) => {
    const t = nextDue();
    if (!t || t.at > limit) return { ran: false, pending: timers.size > 0 };
    clock = Math.max(clock, t.at);
    if (t.every) { t.at = clock + t.every; t.seq = ++timerSeq; } else timers.delete(t.id);
    try { t.cb(...t.args); } catch (e) { reportError(e); }
    return { ran: true, pending: timers.size > 0 };
  };

  const define = (name, value) =>
    Object.defineProperty(globalThis, name, { value, writable: true, configurable: true });
  // Named access: an element's id is readable as a global when nothing else
  // has that name (window.someId and bare someId), via the prototype chain.
  Object.setPrototypeOf(globalThis, new Proxy(EventTarget.prototype, {
    has(t, k) {
      if (k in t) return true;
      return typeof k === "string" && k !== "document" && typeof globalThis.document === "object"
        && globalThis.document !== null && globalThis.document.getElementById(k) !== null;
    },
    get(t, k, receiver) {
      if (k in t) return Reflect.get(t, k, receiver);
      if (typeof k === "string" && typeof globalThis.document === "object" && globalThis.document !== null) {
        return globalThis.document.getElementById(k) ?? undefined;
      }
      return undefined;
    },
  }));
  for (const [k, v] of Object.entries({
    Node, Element, Text, Comment, Document, DocumentFragment, EventTarget, Event, CustomEvent,
    UIEvent, MouseEvent, PointerEvent, KeyboardEvent, FocusEvent, InputEvent,
    setTimeout: (cb, d, ...a) => schedule(cb, d, a, false),
    setInterval: (cb, d, ...a) => schedule(cb, d, a, true),
    clearTimeout: (id) => { timers.delete(id); },
    clearInterval: (id) => { timers.delete(id); },
    requestAnimationFrame: (cb) => schedule((...a) => cb(clock), 16 - (clock % 16), [], false),
    cancelAnimationFrame: (id) => { timers.delete(id); },
    queueMicrotask: (cb) => {
      if (typeof cb !== "function") throw new TypeError("callback must be a function");
      Promise.resolve().then(() => { try { cb(); } catch (e) { reportError(e); } });
    },
    reportError,
  })) {
    define(k, v);
  }
  for (const [k, v] of Object.entries(globalThis.__eleven_html_ifaces)) define(k, v);
  delete globalThis.__eleven_html_ifaces;
  // Page lifecycle hooks used by the host (script loading, DOMContentLoaded, load).
  let currentScript = null;
  Object.defineProperty(Document.prototype, "currentScript", {
    get: () => currentScript,
    configurable: true,
  });
  define("__eleven_set_current_script", (r) => { currentScript = r === null ? null : wrap(r); });
  define("__eleven_fire", (target, type, bubbles) => {
    const t = target === null ? globalThis : target === "document" ? document : wrap(target);
    t.dispatchEvent(new Event(type, { bubbles: !!bubbles }));
  });
  define("__eleven_report", (msg) => { errors.push(String(msg)); });
  define("window", globalThis);
  define("self", globalThis);
  define("__eleven_next", runNext);
  define("__eleven_now", () => clock);
  define("__eleven_advance", (to) => { clock = Math.max(clock, to); });
  define("__eleven_take_errors", () => errors.splice(0));
  Object.defineProperty(globalThis, "document", {
    get: () => wrap(call("doc")),
    configurable: true,
  });
  // Geometry from the host's layout hook; every call is null without one.
  Object.defineProperty(globalThis, "__elevenLayout", {
    configurable: true,
    value: Object.freeze({
      metrics: () => call("layoutMetrics"),
      box: (n) => call("layoutBox", ref(n)),
      hit: (x, y) => wrap(call("layoutHit", Number(x), Number(y))),
    }),
  });
  // Called by the host after it replaces the page DOM.
  define("__eleven_reset", () => { cache = new Map(); });
})();
