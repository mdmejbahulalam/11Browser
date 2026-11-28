// Page snapshot: readable text plus interactive elements with stable refs.
// Evaluated as a function expression with one argument:
//   { start, ref?, maxText, maxElements }
// Returns data for the Rust side to format, or { stale: true }.
//
// Refs ("e12") live in a registry on the page. A ref stays with its element
// across snapshots. It is stale once the element is gone from the document or
// the page was replaced (the registry starts at the session's running counter,
// so a number is never reissued to a different element).
function (a) {
  const SKIP = new Set(["SCRIPT", "STYLE", "NOSCRIPT", "TEMPLATE", "HEAD", "TITLE", "META", "LINK", "SVG"]);
  const BLOCK = new Set(["ADDRESS", "ARTICLE", "ASIDE", "BLOCKQUOTE", "BR", "DD", "DIV", "DL", "DT",
    "FIELDSET", "FIGCAPTION", "FIGURE", "FOOTER", "FORM", "H1", "H2", "H3", "H4", "H5", "H6",
    "HEADER", "HR", "LI", "MAIN", "NAV", "OL", "P", "PRE", "SECTION", "TABLE", "TR", "UL",
    "BUTTON", "SELECT", "TEXTAREA", "INPUT"]);
  const ROLES = new Set(["button", "link", "checkbox", "radio", "textbox", "searchbox", "combobox",
    "menuitem", "tab", "switch", "option", "slider"]);
  const MAX_REFS = 5000;

  let reg = globalThis.__mcpRefs;
  if (!reg) {
    reg = { n: a.start, byRef: new Map(), byEl: new WeakMap() };
    Object.defineProperty(globalThis, "__mcpRefs", { value: reg, enumerable: false, configurable: true });
  }
  for (const [r, el] of [...reg.byRef]) if (!el.isConnected) reg.byRef.delete(r);

  let root;
  if (a.ref) {
    root = reg.byRef.get(a.ref);
    if (!root || !root.isConnected) return { stale: true };
  } else {
    root = document.body || document.documentElement;
  }

  const attr = (el, n) => el.getAttribute(n);
  const clip = (s, n) => (s.length > n ? s.slice(0, n - 1) + "…" : s);
  const squash = (s) => String(s).replace(/\s+/g, " ").trim();

  const hidden = (el) => {
    for (let n = el; n && n.nodeType === 1; n = n.parentNode) {
      if (n.hasAttribute("hidden")) return true;
      if (n.localName === "input" && (attr(n, "type") || "").toLowerCase() === "hidden") return true;
      const st = attr(n, "style");
      if (st && /(^|;)\s*(display\s*:\s*none|visibility\s*:\s*hidden)/i.test(st)) return true;
    }
    return false;
  };

  const labels = new Map();
  for (const l of document.querySelectorAll("label")) {
    const f = attr(l, "for");
    if (f && !labels.has(f)) labels.set(f, squash(l.textContent));
  }
  const wrappingLabel = (el) => {
    for (let n = el.parentNode; n && n.nodeType === 1; n = n.parentNode) {
      if (n.localName === "label") return squash(n.textContent);
    }
    return "";
  };

  const typeOf = (el) => (attr(el, "type") || (el.localName === "input" ? "text" : "")).toLowerCase();

  const roleOf = (el) => {
    const explicit = (attr(el, "role") || "").toLowerCase();
    if (ROLES.has(explicit)) return explicit;
    switch (el.localName) {
      case "a": return "link";
      case "button": case "summary": return "button";
      case "select": return "combobox";
      case "textarea": return "textbox";
      case "input": {
        const t = typeOf(el);
        if (t === "checkbox" || t === "radio") return t;
        if (t === "submit" || t === "button" || t === "reset" || t === "image") return "button";
        if (t === "search") return "searchbox";
        return "textbox";
      }
      default: return explicit || "generic";
    }
  };

  const interactive = (el) => {
    const t = el.localName;
    if (t === "a") return el.hasAttribute("href");
    if (t === "input") return typeOf(el) !== "hidden";
    if (t === "button" || t === "select" || t === "textarea" || t === "summary") return true;
    if (ROLES.has((attr(el, "role") || "").toLowerCase())) return true;
    if (el.hasAttribute("onclick")) return true;
    const ce = attr(el, "contenteditable");
    return ce === "" || ce === "true";
  };

  const nameOf = (el) => {
    let s = attr(el, "aria-label");
    if (s && s.trim()) return clip(squash(s), 100);
    const lb = attr(el, "aria-labelledby");
    if (lb) {
      const parts = lb.split(/\s+/).map((id) => document.getElementById(id)).filter(Boolean)
        .map((n) => squash(n.textContent));
      if (parts.join("").length) return clip(parts.join(" "), 100);
    }
    const t = el.localName;
    if (t === "input" || t === "select" || t === "textarea") {
      const ty = typeOf(el);
      if (ty === "submit" || ty === "button" || ty === "reset") {
        const v = attr(el, "value");
        if (v) return clip(squash(v), 100);
      }
      const l = (el.id && labels.get(el.id)) || wrappingLabel(el);
      if (l) return clip(l, 100);
      return clip(squash(attr(el, "placeholder") || attr(el, "title") || attr(el, "name") || ""), 100);
    }
    s = squash(el.textContent);
    if (s) return clip(s, 100);
    return clip(squash(attr(el, "title") || attr(el, "alt") || ""), 100);
  };

  const refFor = (el) => {
    let r = reg.byEl.get(el);
    if (r) {
      if (!reg.byRef.has(r)) reg.byRef.set(r, el);
      return r;
    }
    if (reg.byRef.size >= MAX_REFS) return null;
    r = "e" + (++reg.n);
    reg.byEl.set(el, r);
    reg.byRef.set(r, el);
    return r;
  };

  const describe = (el, ref) => {
    const o = { ref, role: roleOf(el), name: nameOf(el) };
    const t = el.localName;
    if (t === "a") o.href = clip(attr(el, "href") || "", 200);
    if (t === "input") o.type = typeOf(el);
    if (el.hasAttribute("disabled")) o.disabled = true;
    if (t === "input" || t === "textarea") {
      const ty = typeOf(el);
      if (ty === "checkbox" || ty === "radio") {
        o.checked = el.checked !== undefined ? !!el.checked : el.hasAttribute("checked");
      } else if (ty !== "submit" && ty !== "button" && ty !== "reset") {
        const v = el.value !== undefined ? el.value : (t === "textarea" ? el.textContent : attr(el, "value"));
        o.value = clip(String(v ?? ""), 100);
      }
    }
    if (t === "select") {
      const opts = [];
      for (const op of el.querySelectorAll("option")) {
        if (opts.length >= 30) break;
        const v = op.hasAttribute("value") ? attr(op, "value") : squash(op.textContent);
        opts.push({ text: clip(squash(op.textContent), 60), value: clip(String(v), 60),
          selected: op.selected === true || op.hasAttribute("selected") });
      }
      o.options = opts;
    }
    return o;
  };

  let text = "";
  let truncated = false;
  const elements = [];
  const nl = () => { if (text && !text.endsWith("\n")) text += "\n"; };

  const walk = (n, depth) => {
    if (truncated) return;
    if (text.length > a.maxText) { truncated = true; return; }
    if (n.nodeType === 3) {
      let t = String(n.nodeValue).replace(/\s+/g, " ");
      if (text === "" || /[\n ]$/.test(text)) t = t.replace(/^ /, "");
      text += t;
      return;
    }
    if (n.nodeType !== 1) return;
    if (SKIP.has(n.nodeName) || hidden(n)) return;
    const block = BLOCK.has(n.nodeName);
    if (block) nl();
    if (interactive(n)) {
      if (elements.length >= a.maxElements) truncated = true;
      else {
        const r = refFor(n);
        if (r) elements.push(describe(n, r));
        else truncated = true;
      }
    }
    if (n.nodeName !== "SELECT" && depth < 600) {
      for (let c = n.firstChild; c; c = c.nextSibling) walk(c, depth + 1);
    }
    if (block) nl();
  };
  walk(root, 0);

  text = text.split("\n").map((l) => l.trim()).filter(Boolean).join("\n");
  if (text.length > a.maxText) { text = text.slice(0, a.maxText); truncated = true; }
  return {
    url: location.href,
    title: document.title,
    text,
    elements,
    truncated,
    last: reg.n,
  };
}
