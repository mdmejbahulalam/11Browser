// Page actions on snapshot refs. Evaluated as a function expression taking
//   { op, ref?, value?, text?, submit?, key?, values?, textGone?, seconds?, timeout? }
// and returning { ok, summary }, { stale: true } or { error: { code, message, hint } }.
// `wait` returns a promise of the same shape (the host drives timers and network
// while it is pending). Navigations the action causes are recorded by the page
// (location changes, link clicks, form submissions) and followed by the host.
function (a) {
  const fail = (code, message, hint) => ({ error: { code, message, hint: hint || "" } });
  const attr = (el, n) => el.getAttribute(n);
  const squash = (s) => String(s).replace(/\s+/g, " ").trim();
  const typeOf = (el) => (attr(el, "type") || (el.localName === "input" ? "text" : "")).toLowerCase();
  const NON_TEXT = /^(checkbox|radio|button|submit|reset|file|image|hidden|range|color)$/;
  const isText = (el) => el.localName === "textarea" || (el.localName === "input" && !NON_TEXT.test(typeOf(el)));
  const isEditable = (el) => isText(el) || attr(el, "contenteditable") === "" || attr(el, "contenteditable") === "true";
  const getText = (el) => {
    if (!isText(el)) return el.textContent;
    if (el.value !== undefined) return String(el.value);
    return el.localName === "textarea" ? el.textContent : (attr(el, "value") ?? "");
  };
  const setText = (el, v) => { if (isText(el)) el.value = v; else el.textContent = v; };
  const fire = (el, type, props) => {
    const e = new Event(type, { bubbles: true, cancelable: true });
    for (const [k, v] of Object.entries(props || {})) Object.defineProperty(e, k, { value: v, configurable: true });
    el.dispatchEvent(e);
    return e;
  };
  const hidden = (el) => {
    for (let n = el; n && n.nodeType === 1; n = n.parentNode) {
      if (n.hasAttribute("hidden")) return true;
      const st = attr(n, "style");
      if (st && /(^|;)\s*(display\s*:\s*none|visibility\s*:\s*hidden)/i.test(st)) return true;
    }
    return false;
  };
  const label = (el) => {
    const s = attr(el, "aria-label") || (el.localName === "input" ? (attr(el, "value") || attr(el, "placeholder") || attr(el, "name")) : "") ||
      squash(el.textContent) || attr(el, "title") || attr(el, "name") || "";
    const t = squash(s);
    return t.length > 60 ? t.slice(0, 59) + "…" : t;
  };
  const describe = (el, ref) => `${ref ?? "focused element"} (${el.localName}${label(el) ? " " + JSON.stringify(label(el)) : ""})`;
  const SKIP = new Set(["SCRIPT", "STYLE", "NOSCRIPT", "TEMPLATE", "HEAD", "TITLE"]);
  const pageText = () => {
    let out = "";
    const walk = (n) => {
      if (n.nodeType === 3) { out += n.nodeValue + " "; return; }
      if (n.nodeType !== 1 || SKIP.has(n.nodeName) || hidden(n)) return;
      for (let c = n.firstChild; c; c = c.nextSibling) walk(c);
    };
    walk(document.body || document.documentElement);
    return squash(out);
  };

  if (a.op === "wait") {
    const limit = Math.min(Math.max(Number(a.timeout ?? 10), 0), 30) * 1000;
    if (a.seconds !== undefined) {
      const s = Math.min(Math.max(Number(a.seconds), 0), 30);
      return new Promise((resolve) => setTimeout(() => resolve({ ok: true, summary: `Waited ${s} s` }), s * 1000));
    }
    const met = () => {
      const t = pageText();
      return (a.text === undefined || t.includes(a.text)) && (a.textGone === undefined || !t.includes(a.textGone));
    };
    return new Promise((resolve) => {
      let waited = 0;
      const tick = () => {
        if (met()) { resolve({ ok: true, summary: "Wait condition met" }); return; }
        if (waited >= limit) {
          resolve(fail("wait_timeout", `the condition was not met within ${limit / 1000} s`,
            "check the text with browser_snapshot, or raise timeout (max 30)"));
          return;
        }
        waited += 100;
        setTimeout(tick, 100);
      };
      tick();
    });
  }

  const key = (k) => {
    if (k === "Space") return { key: " ", code: "Space" };
    if (k.length === 1) {
      return { key: k, code: /[a-z]/i.test(k) ? "Key" + k.toUpperCase() : /[0-9]/.test(k) ? "Digit" + k : "" };
    }
    return { key: k, code: k };
  };
  const focusables = () => [...document.querySelectorAll("a[href],button,input,select,textarea,[tabindex]")]
    .filter((e) => !e.hasAttribute("disabled") && typeOf(e) !== "hidden" && attr(e, "tabindex") !== "-1" && !hidden(e));
  const enter = (el) => {
    const t = el.localName;
    if (t === "textarea") { setText(el, getText(el) + "\n"); fire(el, "input", { inputType: "insertLineBreak" }); return; }
    if (t === "input" && isText(el)) {
      const form = el.form;
      if (!form) return;
      const submit = form.elements.find((c) => !c.hasAttribute("disabled") &&
        ((c.localName === "button" && typeOf(c) === "submit") || (c.localName === "input" && /^(submit|image)$/.test(typeOf(c)))));
      if (submit) { submit.click(); return; }
      if (form.elements.filter((c) => c.localName === "input" && isText(c)).length <= 1) form.requestSubmit();
      return;
    }
    if (t === "button" || t === "summary" || (t === "a" && el.hasAttribute("href")) || (t === "input" && /^(submit|button|image)$/.test(typeOf(el)))) el.click();
  };
  const pressKey = (el, k) => {
    const info = key(k);
    const down = fire(el, "keydown", info);
    if (!down.defaultPrevented) {
      if (info.key.length === 1 && isEditable(el)) {
        setText(el, getText(el) + info.key);
        fire(el, "input", { data: info.key, inputType: "insertText" });
      } else if (info.key === "Backspace" && isEditable(el)) {
        setText(el, getText(el).slice(0, -1));
        fire(el, "input", { inputType: "deleteContentBackward" });
      } else if (info.key === "Enter") {
        fire(el, "keypress", info);
        enter(el);
      } else if (info.key === "Tab") {
        const list = focusables();
        const next = list[(list.indexOf(document.activeElement) + 1) % (list.length || 1)];
        if (next) next.focus();
      }
    }
    fire(el, "keyup", info);
    if (info.key === " " && !down.defaultPrevented &&
        (el.localName === "button" || /^(checkbox|radio)$/.test(typeOf(el)))) el.click();
  };

  // Everything below acts on an element, except a key press with no ref.
  const reg = globalThis.__mcpRefs;
  let el = null;
  if (a.ref !== undefined) {
    el = reg && reg.byRef.get(a.ref);
    if (!el || !el.isConnected) return { stale: true };
    if (el.hasAttribute("disabled")) return fail("element_disabled", `${a.ref} is disabled`, "it cannot be used until the page enables it");
    if (hidden(el)) return fail("element_not_visible", `${a.ref} is hidden`, "make it visible first or pick another element");
  } else if (a.op === "press") {
    el = document.activeElement || document.body;
  }

  switch (a.op) {
    case "click": {
      fire(el, "mousedown", { button: 0, detail: 1 });
      if (typeof el.focus === "function") el.focus();
      fire(el, "mouseup", { button: 0, detail: 1 });
      el.click();
      return { ok: true, summary: `Clicked ${describe(el, a.ref)}` };
    }
    case "fill": {
      if (!isEditable(el)) {
        const hint = el.localName === "select" ? "use browser_select_option" :
          /^(checkbox|radio)$/.test(typeOf(el)) ? "use browser_click" : "pick a text field";
        return fail("wrong_element_type", `${a.ref} is not a text field`, hint);
      }
      if (el.hasAttribute("readonly")) return fail("element_readonly", `${a.ref} is read-only`, "pick another field");
      el.focus();
      setText(el, String(a.value));
      fire(el, "input", { inputType: "insertText", data: String(a.value) });
      fire(el, "change", {});
      return { ok: true, summary: `Filled ${describe(el, a.ref)}` };
    }
    case "type": {
      if (!isEditable(el)) return fail("wrong_element_type", `${a.ref} is not a text field`, "pick a text field");
      if (el.hasAttribute("readonly")) return fail("element_readonly", `${a.ref} is read-only`, "pick another field");
      el.focus();
      for (const ch of String(a.text)) pressKey(el, ch);
      fire(el, "change", {});
      if (a.submit) pressKey(el, "Enter");
      return { ok: true, summary: `Typed into ${describe(el, a.ref)}${a.submit ? " and pressed Enter" : ""}` };
    }
    case "press": {
      pressKey(el, a.key);
      return { ok: true, summary: `Pressed ${a.key} on ${describe(el, a.ref)}` };
    }
    case "select": {
      if (el.localName !== "select") return fail("wrong_element_type", `${a.ref} is not a select`, "use browser_click or browser_fill");
      const opts = [...el.querySelectorAll("option")];
      const chosen = [];
      for (const want of a.values) {
        const o = opts.find((x) => (x.hasAttribute("value") ? attr(x, "value") : squash(x.textContent)) === want) ||
          opts.find((x) => squash(x.textContent) === want);
        if (!o) {
          return fail("option_not_found", `no option ${JSON.stringify(want)} in ${a.ref}`,
            "options: " + opts.slice(0, 20).map((x) => {
              const v = x.hasAttribute("value") ? attr(x, "value") : squash(x.textContent);
              return JSON.stringify(v) + (squash(x.textContent) === v ? "" : " (" + squash(x.textContent) + ")");
            }).join(", "));
        }
        if (o.hasAttribute("disabled")) return fail("option_disabled", `option ${JSON.stringify(want)} is disabled`, "pick another option");
        chosen.push(o);
      }
      if (chosen.length > 1 && !el.hasAttribute("multiple")) {
        return fail("invalid_argument", `${a.ref} does not allow several values`, "pass one value");
      }
      el.focus();
      for (const o of opts) o.selected = chosen.includes(o);
      el.value = chosen.length ? (chosen[0].hasAttribute("value") ? attr(chosen[0], "value") : squash(chosen[0].textContent)) : "";
      fire(el, "input", {});
      fire(el, "change", {});
      return { ok: true, summary: `Selected ${a.values.map((v) => JSON.stringify(v)).join(", ")} in ${describe(el, a.ref)}` };
    }
    default:
      return fail("invalid_argument", "unknown action " + a.op, "");
  }
}
