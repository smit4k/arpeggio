const bundledFonts = new WeakMap();
let fontId = 0;

const css = `
  .dom-lyrics {
    position: absolute;
    inset: 0;
    overflow: clip;
    background: var(--dom-background);
    color: var(--dom-inactive);
    font: var(--arpeggio-font-weight, 600) var(--arpeggio-font-size, var(--dom-size)) /
      var(--arpeggio-line-spacing, var(--dom-line-spacing))
      var(--arpeggio-font-family, var(--dom-font));
    pointer-events: none;
  }
  .dom-lyrics[data-stage] { background: transparent; }
  .dom-track { position: absolute; inset: 0; }
  .dom-lyrics .dom-cue {
    position: absolute;
    display: block;
    top: 0;
    left: 10%;
    inline-size: max-content;
    max-inline-size: 80%;
    box-sizing: border-box;
    padding: 0;
    border: 0;
    background: transparent;
    color: inherit;
    font: inherit;
    text-align: start;
    overflow-wrap: anywhere;
    white-space: pre-wrap;
  }
  .dom-lyrics .dom-cue:disabled { opacity: 1; }
  .dom-cue[aria-current], .dom-cue[data-bright] { color: var(--dom-active); }
  .dom-lyrics button.dom-cue:not(:disabled):hover { background: #ffffff12; }
  .dom-line { display: block; }
  .dom-line[data-timed] { font-variant-ligatures: no-common-ligatures; }
  .dom-run {
    --direction: to right;
    --ink: var(--arpeggio-highlight-color, var(--dom-active));
    color: var(--dom-inactive);
    direction: inherit;
    unicode-bidi: normal;
  }
  .dom-run:dir(rtl) { --direction: to left; }
  .dom-run[data-fill="full"] { color: var(--ink); }
  .dom-run[data-fill="sweep"] {
    background-image: linear-gradient(var(--direction),
      var(--ink) var(--progress), var(--dom-inactive) var(--progress));
    background-clip: text;
    color: transparent;
  }
  .dom-run[data-fill="fade"] {
    color: color-mix(in srgb, var(--ink) var(--progress), var(--dom-inactive));
  }
  .dom-run[data-fill] {
    position: relative;
    top: calc(-1em * var(--lift));
    text-shadow: 0 0 calc(0.28em * var(--glow))
      color-mix(in srgb, var(--ink) calc(75% * var(--glow)), transparent);
  }
  .dom-probe { position: absolute; visibility: hidden; padding-bottom: var(--arpeggio-cue-gap, 0.24em); }
  .dom-announcement { position: absolute; width: 1px; height: 1px; overflow: hidden; clip-path: inset(50%); }
`;

export async function loadDomFonts(document, family, files, faces) {
  if (family === "Inter Variable") {
    if (!bundledFonts.has(document)) {
      const font = new FontFace("Arpeggio Inter Variable", `url("${new URL("./pkg/InterVariable.woff2", import.meta.url)}")`,
        { weight: "100 900" });
      const loaded = font.load().then((face) => document.fonts.add(face)).catch((error) => {
        bundledFonts.delete(document);
        throw error;
      });
      bundledFonts.set(document, loaded);
    }
    await bundledFonts.get(document);
    return [];
  }
  const name = `Arpeggio supplied font ${++fontId}`;
  const fonts = await Promise.all(faces.filter((face) => face.family === family).map(({ file, weight, style }) =>
    new FontFace(name, files[file], { weight: String(weight), style }).load()));
  return fonts;
}

export class DomLyricsView {
  #root;
  #track;
  #probe;
  #live;
  #observer;
  #fonts;
  #fontEvents;
  #state;
  #cues;
  #theme;
  #stage;
  #unsynced;
  #durationForDistance;
  #nodes = new Map();
  #measure = new Set();
  #heights;
  #offsets;
  #lineHeight = 1;
  #gap = 0;
  #layoutKey;
  #layoutDirty = true;
  #active = -1;
  #target;
  #tween;
  #position = 0;
  #offset = 0;
  #size = [];
  #seek;
  #seekScroll;
  #canSeek;

  constructor(document, state, { cues, unsynced, theme }, { stage, seek, fonts, durationForDistance }) {
    this.#state = state;
    this.#stage = stage;
    this.#seek = seek;
    this.#fonts = fonts;
    this.#durationForDistance = durationForDistance;
    this.#cues = cues;
    this.#unsynced = unsynced;
    this.#theme = theme;
    this.#heights = new Float64Array(cues.length);
    this.#offsets = new Float64Array(cues.length + 1);
    const root = this.#root = document.createElement("div");
    root.className = "dom-lyrics";
    root.setAttribute("part", "viewport");
    root.setAttribute("role", "group");
    root.setAttribute("aria-label", unsynced ? "Lyrics" : "Seek by lyric");
    root.tabIndex = -1;
    if (stage) root.dataset.stage = "";
    root.innerHTML = `<style>${css}</style><div class="dom-track" part="track"></div>
      <div class="dom-probe" aria-hidden="true">M</div>
      <div class="dom-announcement" role="status" aria-live="polite" aria-atomic="true"></div>`;
    this.#track = root.querySelector(".dom-track");
    this.#probe = root.querySelector(".dom-probe");
    this.#live = root.querySelector(".dom-announcement");
    const family = fonts[0]?.family ?? (theme.font === "Inter Variable" ? "Arpeggio Inter Variable" : theme.font);
    root.style.setProperty("--dom-font", `${JSON.stringify(family)}, sans-serif`);
    root.style.setProperty("--dom-line-spacing", theme.line_spacing);
    root.style.setProperty("--dom-active", theme.active_color);
    root.style.setProperty("--dom-inactive", theme.inactive_color);
    root.style.setProperty("--dom-background", theme.background);
  }

  connect(shadow, requestFrame, preserveFocus) {
    const { fonts, defaultView } = this.#root.ownerDocument;
    for (const font of this.#fonts) fonts.add(font);
    shadow.append(this.#root);
    if (preserveFocus) this.#root.focus({ preventScroll: true });
    this.#observer = new defaultView.ResizeObserver((entries) => {
      for (const { target, borderBoxSize } of entries) {
        if (target === this.#probe) {
          this.refreshLayout();
        } else {
          const index = Number(target.dataset.cue);
          if (this.#nodes.get(index)?.element === target
              && Math.abs(this.#heights[index] - borderBoxSize[0].blockSize) >= 0.05) {
            this.#measure.add(index);
          }
        }
      }
      if (this.#layoutDirty || this.#measure.size) requestFrame();
    });
    this.#observer.observe(this.#probe, { box: "border-box" });
    this.#fontEvents = new AbortController();
    const { signal } = this.#fontEvents;
    fonts.addEventListener("loadingdone", () => {
      this.#layoutDirty = true;
      requestFrame();
    }, { signal });
  }

  free() {
    this.#observer?.disconnect();
    this.#fontEvents?.abort();
    this.#root.remove();
    for (const font of this.#fonts) this.#root.ownerDocument.fonts.delete(font);
    this.#state.free();
  }

  get scrolling() { return this.#tween !== undefined; }
  get hasFocus() { return this.#root.contains(this.#root.getRootNode().activeElement); }
  get info() {
    const cues = this.#cues.filter((cue) => !cue.credits);
    return { cues, unsynced: this.#unsynced };
  }

  refreshLayout(force = false) {
    const style = this.#root.ownerDocument.defaultView.getComputedStyle(this.#probe);
    const key = [style.fontFamily, style.fontSize, style.fontWeight, style.lineHeight,
      style.letterSpacing, style.paddingBottom, style.writingMode].join("|");
    this.#layoutDirty ||= force || key !== this.#layoutKey;
    this.#layoutKey = key;
    return this.#layoutDirty;
  }

  draw(timeMs, { width, height, jump, animate, reduceMotion, canSeek, now }) {
    const state = this.#state.stateAt(timeMs);
    const [active, scroll, next, current] = state;
    if (width !== this.#size[0] || height !== this.#size[1]) {
      this.#root.style.setProperty("--dom-size", `${Math.max(1, this.#theme.text_size * height / 1080)}px`);
      this.#size = [width, height];
      this.#layoutDirty = true;
    }
    const relayout = this.#layoutDirty;
    if (relayout) {
      const style = this.#root.ownerDocument.defaultView.getComputedStyle(this.#probe);
      this.#gap = parseFloat(style.paddingBottom) || 0;
      this.#lineHeight = Math.max(1, this.#probe.offsetHeight - this.#gap);
      this.#heights.fill(0);
      this.#measure = new Set(this.#nodes.keys());
      this.#indexHeights();
      this.#layoutDirty = false;
    }

    const focus = height * this.#theme.focus_position;
    let target = this.#stage ? Math.max(0, active) : scroll;
    if (reduceMotion && this.#unsynced) target = Math.floor(target);
    if (jump && !this.#stage && !this.#unsynced) target = Math.max(0, current);
    // Keep a seek centered until playback hits the next scroll trigger.
    if (jump) this.#seekScroll = scroll;
    if (this.#seekScroll !== scroll) this.#seekScroll = undefined;
    if (!jump && this.#seekScroll !== undefined && !this.#unsynced && !this.#stage) target = this.#target;
    if (target !== this.#target || jump || !animate) {
      const previous = this.#positionAt(now);
      const distance = Math.round(Math.abs(target - previous));
      const duration = this.#stage || this.#unsynced ? 0 : this.#durationForDistance?.(distance)
        ?? this.#theme.scroll_duration_ms + this.#theme.scroll_duration_per_line_ms * distance;
      this.#tween = animate && !jump && duration > 0 && this.#target !== undefined && previous !== target
        ? { from: previous, start: now, end: now + duration }
        : undefined;
      this.#target = target;
    }
    this.#position = this.#positionAt(now);

    let windowChanged = false;
    let layoutMeasured = false;
    if (this.#stage) {
      windowChanged = this.#mount(active, active + 1);
      layoutMeasured = this.#measureCues();
    } else {
      let range = this.#window(focus, height);
      windowChanged = this.#mount(...range);
      while (this.#measureCues()) {
        layoutMeasured = true;
        const measured = this.#window(focus, height);
        if (measured[0] === range[0] && measured[1] === range[1]) break;
        windowChanged = this.#mount(...measured) || windowChanged;
        range = measured;
      }
    }
    const offset = focus - this.#center(this.#position);
    const moved = offset !== this.#offset;
    if (moved) {
      this.#track.style.transform = `translateY(${offset}px)`;
      this.#offset = offset;
    }
    if (moved || windowChanged || layoutMeasured || relayout || this.#canSeek !== canSeek) this.#updateControls(canSeek, height);
    this.#highlight(active, state, windowChanged);

    return {
      active: active >= 0 && !this.#cues[active].credits ? active : null,
      next: this.#tween ? timeMs : next,
      box: this.#stage && active >= 0 ? this.#boundsFor(active) : null,
    };
  }

  visibleCueBounds() {
    return [...this.#nodes.keys()].sort((a, b) => a - b)
      .map((cue) => {
        const bounds = this.#boundsFor(cue);
        return bounds && Object.freeze({ cue, ...bounds });
      }).filter(Boolean);
  }

  #boundsFor(cue) {
    const element = this.#nodes.get(cue)?.element;
    if (!element) return null;
    const { left, top, width, height } = this.#root.getBoundingClientRect();
    if (!width || !height) return null;
    const rect = element.getBoundingClientRect();
    const scaleX = this.#size[0] / width;
    const scaleY = this.#size[1] / height;
    const x = Math.max(0, rect.left - left);
    const y = Math.max(0, rect.top - top);
    const w = Math.min(width, rect.right - left) - x;
    const h = Math.min(height, rect.bottom - top) - y;
    return w > 0 && h > 0 ? { x: x * scaleX, y: y * scaleY, width: w * scaleX, height: h * scaleY } : null;
  }

  #positionAt(now) {
    if (!this.#tween) return this.#target ?? 0;
    const { from, start, end } = this.#tween;
    if (now >= end) {
      this.#tween = undefined;
      return this.#target;
    }
    const t = (now - start) / (end - start);
    return from + (this.#target - from) * (1 - (1 - t) ** 3);
  }

  #height(index) {
    return this.#heights[index] || Math.max(1, this.#cues[index].lines.length) * this.#lineHeight;
  }

  #indexHeights() {
    for (let i = 0; i < this.#cues.length; i++) {
      this.#offsets[i + 1] = this.#offsets[i] + this.#height(i) + this.#gap;
    }
  }

  #center(position) {
    if (!this.#cues.length) return 0;
    const i = Math.floor(position);
    const center = this.#offsets[i] + this.#height(i) / 2;
    if (position === i) return center;
    const after = this.#offsets[i + 1] + this.#height(i + 1) / 2;
    return center + (after - center) * (position - i);
  }

  #window(focus, height) {
    const scroll = this.#center(this.#position) - focus;
    const buffer = 2 * (this.#lineHeight + this.#gap);
    const search = (y) => {
      let low = 0;
      let high = this.#cues.length;
      while (low < high) {
        const mid = (low + high) >>> 1;
        if (this.#offsets[mid + 1] <= y) low = mid + 1;
        else high = mid;
      }
      return low;
    };
    return [search(scroll - buffer), Math.min(this.#cues.length, search(scroll + height + buffer) + 1)];
  }

  #mount(start, end) {
    let changed = false;
    const document = this.#root.ownerDocument;
    for (const [index, { element }] of this.#nodes) {
      if (index >= start && index < end) continue;
      this.#releaseFocus(element);
      this.#observer.unobserve(element);
      element.remove();
      this.#nodes.delete(index);
      this.#measure.delete(index);
      changed = true;
    }
    let before = null;
    for (let index = end - 1; index >= Math.max(0, start); index--) {
      const cue = this.#cues[index];
      if (!cue.lines.length) continue;
      const existing = this.#nodes.get(index);
      if (existing) {
        before = existing.element;
        continue;
      }
      const seekable = !this.#unsynced && !cue.credits;
      const element = document.createElement(seekable ? "button" : "div");
      element.className = "dom-cue";
      element.dataset.cue = index;
      element.setAttribute("part", "cue");
      if (seekable) {
        element.type = "button";
        element.ariaLabel = cue.lines.join(" / ");
        element.addEventListener("click", () => this.#seek(Math.max(0, cue.time_ms / 1_000)));
      }
      if (this.#unsynced) element.dataset.bright = "";
      const spans = [];
      for (const runs of cue.runs) {
        const line = document.createElement("span");
        line.className = "dom-line";
        line.dir = "auto";
        line.setAttribute("part", "line");
        if (runs.length > 1) line.dataset.timed = "";
        for (const run of runs) {
          if (run.text && (run.highlight_ms || run.lift_ms || run.offset_ms !== null)) {
            const span = document.createElement("span");
            span.className = "dom-run";
            span.dir = "auto";
            span.setAttribute("part", "syllable");
            span.textContent = run.text;
            line.append(span);
            spans.push({ span, fade: run.whole_span });
          } else {
            line.append(run.text);
            spans.push(null);
          }
        }
        element.append(line);
      }
      this.#track.insertBefore(element, before);
      this.#nodes.set(index, { element, spans, seekable });
      this.#observer.observe(element, { box: "border-box" });
      this.#measure.add(index);
      before = element;
      changed = true;
    }
    return changed;
  }

  #measureCues() {
    if (!this.#measure.size) return false;
    const view = this.#root.ownerDocument.defaultView;
    for (const index of this.#measure) {
      this.#heights[index] = parseFloat(view.getComputedStyle(this.#nodes.get(index).element).height);
    }
    this.#measure.clear();
    this.#indexHeights();
    for (const [index, { element }] of this.#nodes) element.style.top = `${this.#offsets[index]}px`;
    return true;
  }

  #releaseFocus(element) {
    if (element === this.#root.getRootNode().activeElement) this.#root.focus({ preventScroll: true });
  }

  #updateControls(canSeek, height) {
    this.#canSeek = canSeek;
    for (const [index, { element, seekable }] of this.#nodes) {
      const y = this.#offsets[index] + this.#offset;
      const visible = y < height && y + this.#height(index) > 0;
      if (!visible || (seekable && !canSeek)) this.#releaseFocus(element);
      element.toggleAttribute("inert", !visible);
      if (seekable) element.disabled = !canSeek;
    }
  }

  #highlight(active, state, windowChanged) {
    if (active !== this.#active || windowChanged) {
      const previous = this.#nodes.get(this.#active);
      previous?.element.removeAttribute("aria-current");
      previous?.element.removeAttribute("data-bright");
      previous?.element.setAttribute("part", "cue");
      for (const run of previous?.spans ?? []) {
        if (!run) continue;
        delete run.span.dataset.fill;
        run.value = undefined;
      }
      const node = this.#nodes.get(active);
      if (node) {
        if (this.#cues[active].credits) node.element.dataset.bright = "";
        else {
          node.element.setAttribute("aria-current", "true");
          node.element.setAttribute("part", "cue active-cue");
        }
      }
      if (active !== this.#active) {
        this.#live.textContent = this.#cues[active]?.lines.join(" / ") ?? "";
        this.#active = active;
      }
    }
    const node = this.#nodes.get(active);
    if (!node || this.#cues[active].credits) return;
    for (const [i, run] of node.spans.entries()) {
      if (!run) continue;
      const highlight = Math.round(state[4 + i * 3] * 1_000);
      const lift = Math.round(state[5 + i * 3] * this.#theme.syllable_lift_px / 72 * 1_000);
      const glow = Math.round(state[6 + i * 3] * 1_000);
      const value = `${highlight},${lift},${glow}`;
      if (value === run.value) continue;
      run.value = value;
      run.span.dataset.fill = highlight === 1_000 ? "full" : run.fade ? "fade" : "sweep";
      run.span.style.setProperty("--progress", `${highlight / 10}%`);
      run.span.style.setProperty("--lift", lift / 1_000);
      run.span.style.setProperty("--glow", glow / 1_000);
    }
  }
}
