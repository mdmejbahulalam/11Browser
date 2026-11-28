// Recording canvas 2D context. There is no bitmap in the page: drawing calls
// are recorded as vector ops (paths already transformed by the current
// matrix) and the screenshot renderer replays them (eleven-render canvas.rs).
// Not supported, and throwing a clear error: gradients, patterns, drawImage,
// getImageData/putImageData, toDataURL/toBlob. clip() and shadows are no-ops.
(() => {
  "use strict";
  const E = globalThis.Element.prototype;
  const MAX_OPS = 100000;
  const state = new WeakMap();
  const unsupported = (what) => () => {
    throw new Error(`canvas ${what} is not supported by this renderer`);
  };
  const dim = (el, name, def) => {
    const n = parseInt(el.getAttribute(name), 10);
    return Number.isFinite(n) && n >= 0 ? n : def;
  };

  class Ctx2D {
    constructor(el) {
      this.canvas = el;
      this._ops = [];
      this._path = [];
      this._stack = [];
      this._s = {
        fillStyle: "#000000", strokeStyle: "#000000", lineWidth: 1, lineCap: "butt",
        lineJoin: "miter", globalAlpha: 1, font: "10px sans-serif", textAlign: "start",
        textBaseline: "alphabetic", lineDash: [], lineDashOffset: 0,
        m: [1, 0, 0, 1, 0, 0],
      };
      for (const k of ["fillStyle", "strokeStyle", "lineWidth", "lineCap", "lineJoin",
        "globalAlpha", "font", "textAlign", "textBaseline", "lineDashOffset"]) {
        Object.defineProperty(this, k, {
          get: () => this._s[k],
          set: (v) => {
            if (k === "fillStyle" || k === "strokeStyle") {
              if (typeof v !== "string") unsupported("gradient or pattern styles")();
            } else if (k === "lineWidth") {
              v = Number(v);
              if (!(v > 0) || !Number.isFinite(v)) return;
            } else if (k === "globalAlpha") {
              v = Number(v);
              if (!(v >= 0 && v <= 1)) return;
            }
            this._s[k] = v;
          },
          enumerable: true,
        });
      }
    }
    _push(op) { if (this._ops.length < MAX_OPS) this._ops.push(op); }
    _pt(x, y) {
      const m = this._s.m;
      return [m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]];
    }
    _scale() {
      const m = this._s.m;
      return Math.sqrt(Math.abs(m[0] * m[3] - m[1] * m[2])) || 1;
    }
    save() { this._stack.push(JSON.parse(JSON.stringify(this._s))); }
    restore() { const s = this._stack.pop(); if (s) this._s = s; }
    translate(x, y) { this.transform(1, 0, 0, 1, x, y); }
    scale(x, y) { this.transform(x, 0, 0, y, 0, 0); }
    rotate(a) { const c = Math.cos(a), s = Math.sin(a); this.transform(c, s, -s, c, 0, 0); }
    transform(a, b, c, d, e, f) {
      const m = this._s.m;
      this._s.m = [
        m[0] * a + m[2] * b, m[1] * a + m[3] * b,
        m[0] * c + m[2] * d, m[1] * c + m[3] * d,
        m[0] * e + m[2] * f + m[4], m[1] * e + m[3] * f + m[5],
      ];
    }
    setTransform(a, b, c, d, e, f) {
      if (typeof a === "object" && a) { ({ a, b, c, d, e, f } = a); }
      this._s.m = [a, b, c, d, e, f].map(Number);
    }
    resetTransform() { this._s.m = [1, 0, 0, 1, 0, 0]; }
    getTransform() {
      const [a, b, c, d, e, f] = this._s.m;
      return { a, b, c, d, e, f };
    }
    setLineDash(d) { this._s.lineDash = Array.from(d, Number); }
    getLineDash() { return this._s.lineDash.slice(); }
    beginPath() { this._path = []; }
    closePath() { this._path.push(["Z"]); }
    moveTo(x, y) { this._path.push(["M", ...this._pt(x, y)]); this._start = [x, y]; this._cur = [x, y]; }
    lineTo(x, y) {
      if (!this._path.length) return this.moveTo(x, y);
      this._path.push(["L", ...this._pt(x, y)]);
      this._cur = [x, y];
    }
    bezierCurveTo(x1, y1, x2, y2, x, y) {
      if (!this._path.length) this.moveTo(x1, y1);
      this._path.push(["C", ...this._pt(x1, y1), ...this._pt(x2, y2), ...this._pt(x, y)]);
      this._cur = [x, y];
    }
    quadraticCurveTo(qx, qy, x, y) {
      if (!this._path.length) this.moveTo(qx, qy);
      const [x0, y0] = this._cur;
      this.bezierCurveTo(
        x0 + (2 / 3) * (qx - x0), y0 + (2 / 3) * (qy - y0),
        x + (2 / 3) * (qx - x), y + (2 / 3) * (qy - y), x, y);
    }
    arcTo(x1, y1, x2, y2, r) {
      // Approximation: a straight line to the first control point.
      this.lineTo(x1, y1);
      void x2; void y2; void r;
    }
    rect(x, y, w, h) {
      this.moveTo(x, y); this.lineTo(x + w, y); this.lineTo(x + w, y + h);
      this.lineTo(x, y + h); this.closePath();
    }
    roundRect(x, y, w, h) { this.rect(x, y, w, h); }
    ellipse(cx, cy, rx, ry, rot, a0, a1, ccw) {
      const TAU = Math.PI * 2;
      let da = a1 - a0;
      if (!ccw) da = da >= TAU ? TAU : ((da % TAU) + TAU) % TAU;
      else da = da <= -TAU ? -TAU : -((((-da) % TAU) + TAU) % TAU);
      const n = Math.max(1, Math.ceil(Math.abs(da) / (Math.PI / 2)));
      const step = da / n, k = (4 / 3) * Math.tan(step / 4);
      const cr = Math.cos(rot), sr = Math.sin(rot);
      const P = (t) => [cx + cr * rx * Math.cos(t) - sr * ry * Math.sin(t),
        cy + sr * rx * Math.cos(t) + cr * ry * Math.sin(t)];
      const D = (t) => [-cr * rx * Math.sin(t) - sr * ry * Math.cos(t),
        -sr * rx * Math.sin(t) + cr * ry * Math.cos(t)];
      let t = a0;
      const p0 = P(t);
      if (this._path.length && this._path[this._path.length - 1][0] !== "Z") this.lineTo(p0[0], p0[1]);
      else this.moveTo(p0[0], p0[1]);
      for (let i = 0; i < n; i++) {
        const t2 = t + step, a = P(t), b = P(t2), da0 = D(t), db = D(t2);
        this.bezierCurveTo(a[0] + k * da0[0], a[1] + k * da0[1], b[0] - k * db[0], b[1] - k * db[1], b[0], b[1]);
        t = t2;
      }
    }
    arc(x, y, r, a0, a1, ccw) {
      if (r < 0) throw new DOMException("The radius provided is negative.", "IndexSizeError");
      this.ellipse(x, y, r, r, 0, a0, a1, !!ccw);
    }
    fill(rule) {
      if (!this._path.length) return;
      this._push(["f", this._s.fillStyle, this._s.globalAlpha, this._path.slice(), rule === "evenodd"]);
    }
    stroke() {
      if (!this._path.length) return;
      const s = this._s;
      this._push(["s", s.strokeStyle, s.globalAlpha, s.lineWidth * this._scale(), this._path.slice(),
        s.lineCap, s.lineJoin, s.lineDash.map((d) => d * this._scale()), s.lineDashOffset * this._scale()]);
    }
    clip() { /* not supported: ignored */ }
    _rectPath(x, y, w, h) {
      const keep = this._path, keepCur = this._cur, keepStart = this._start;
      this._path = [];
      this.rect(x, y, w, h);
      const p = this._path;
      this._path = keep; this._cur = keepCur; this._start = keepStart;
      return p;
    }
    fillRect(x, y, w, h) {
      this._push(["f", this._s.fillStyle, this._s.globalAlpha, this._rectPath(x, y, w, h), false]);
    }
    strokeRect(x, y, w, h) {
      const s = this._s;
      this._push(["s", s.strokeStyle, s.globalAlpha, s.lineWidth * this._scale(), this._rectPath(x, y, w, h),
        s.lineCap, s.lineJoin, s.lineDash.map((d) => d * this._scale()), s.lineDashOffset * this._scale()]);
    }
    clearRect(x, y, w, h) { this._push(["c", this._rectPath(x, y, w, h)]); }
    _fontSize() {
      const m = /(\d+(?:\.\d+)?)px/.exec(this._s.font);
      return m ? parseFloat(m[1]) : 10;
    }
    _text(text, x, y, style) {
      const size = this._fontSize() * this._scale();
      const f = this._s.font;
      const fam = f.slice(f.search(/px/) + 2).trim();
      const top = { top: 0, hanging: 0, middle: 0.582, ideographic: 1.1641, bottom: 1.1641 }[this._s.textBaseline];
      const [px, py] = this._pt(x, y);
      const oy = py - size * (top === undefined ? 0.928 : top);
      this._push(["t", style, this._s.globalAlpha, px, oy, String(text), size, fam,
        /\bbold\b|\b[6-9]00\b/.test(f), this._s.textAlign]);
    }
    fillText(text, x, y) { this._text(text, x, y, this._s.fillStyle); }
    strokeText(text, x, y) { this._text(text, x, y, this._s.strokeStyle); }
    measureText(text) {
      // DejaVu-like average advance; exact metrics are not available here.
      return { width: String(text).length * this._fontSize() * 0.6 };
    }
    isPointInPath() { return false; }
  }
  for (const n of ["createLinearGradient", "createRadialGradient", "createConicGradient",
    "createPattern", "drawImage", "getImageData", "putImageData", "createImageData"]) {
    Ctx2D.prototype[n] = unsupported(n);
  }

  const ctxOf = (el) => {
    let s = state.get(el);
    if (!s) { s = new Ctx2D(el); state.set(el, s); }
    return s;
  };
  Object.defineProperties(E, {
    getContext: {
      value(type) {
        if (this.localName !== "canvas") throw new TypeError("getContext is not a function");
        return String(type) === "2d" ? ctxOf(this) : null;
      },
      configurable: true, writable: true,
    },
    toDataURL: { value: unsupported("toDataURL"), configurable: true, writable: true },
    toBlob: { value: unsupported("toBlob"), configurable: true, writable: true },
  });
  for (const [name, def] of [["width", 300], ["height", 150]]) {
    Object.defineProperty(E, name, {
      get() {
        return this.localName === "canvas" ? dim(this, name, def) : undefined;
      },
      set(v) {
        if (this.localName === "canvas") {
          this.setAttribute(name, String(Math.max(0, Math.trunc(Number(v)) || 0)));
          const s = state.get(this);
          if (s) { s._ops.length = 0; s._path = []; s._stack = []; s.resetTransform(); }
        } else {
          Object.defineProperty(this, name, { value: v, writable: true, configurable: true, enumerable: true });
        }
      },
      configurable: true,
    });
  }
  // Recordings of every canvas in document order, as JSON strings.
  Object.defineProperty(globalThis, "__elevenCanvases", {
    value() {
      const out = [];
      for (const el of document.querySelectorAll("canvas")) {
        const s = state.get(el);
        out.push(JSON.stringify({
          w: dim(el, "width", 300), h: dim(el, "height", 150), ops: s ? s._ops : [],
        }));
      }
      return out;
    },
    configurable: true,
  });
})();
