const bundledFonts = new WeakMap();
let fontId = 0;
// A slight depth under perspective keeps Gecko from snapping lifted text to device pixels.
const liftProjection = globalThis.CSS?.supports("-moz-appearance", "none")
  ? "perspective(500px) translateZ(0.001px)"
  : "skewX(0.001deg)";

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
  .dom-lyrics[data-scale] .dom-track { will-change: transform; }
  .dom-lyrics .dom-cue {
    position: absolute;
    display: block;
    top: 0;
    left: 10%;
    inline-size: max-content;
    max-inline-size: 80%;
    box-sizing: border-box;
    contain: layout style;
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
  .dom-lyrics[data-scale] .dom-cue[data-stagger] { will-change: translate, opacity; }
  .dom-lyrics button.dom-cue:not(:disabled):hover { background: #ffffff12; }
  .dom-lyrics[data-scale] .dom-cue {
    transform: translateY(0) scale(var(--dom-inactive-scale));
    transform-origin: left center;
  }
  .dom-lyrics[data-scale] .dom-cue[aria-current],
  .dom-lyrics[data-scale] .dom-cue[data-bright] {
    /* The active line rises a little as it comes into focus. */
    transform: translateY(calc(-1em * var(--dom-active-lift, 0))) scale(1);
  }
  /* CSS ease-out matches the renderer's focus curve: quick to respond, soft to settle. */
  .dom-lyrics[data-animate] .dom-cue {
    transition: transform var(--dom-focus-duration) cubic-bezier(0, 0, 0.58, 1),
      color var(--dom-focus-duration) cubic-bezier(0, 0, 0.58, 1);
  }
  .dom-lyrics[data-animate] .dom-run[data-fading] {
    transition: color var(--dom-focus-duration) cubic-bezier(0, 0, 0.58, 1);
  }
  .dom-line { display: block; }
  .dom-line[data-timed] { font-variant-ligatures: no-common-ligatures; }
  [data-float-box] { display: inline-block; }
  .dom-lyrics[data-measuring] :is(.dom-line, .dom-run) {
    top: auto !important;
    transform: none !important;
  }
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
    --feather: var(--arpeggio-sweep-feather, 0.5em);
    /* The wider background lets the feather enter and leave the entire inline box. */
    background-image: linear-gradient(var(--direction) in srgb,
      var(--ink) calc(50% - var(--feather) / 2), var(--dom-inactive) calc(50% + var(--feather) / 2));
    background-size: calc(200% + var(--feather)) 100%;
    background-position-y: 0;
    background-repeat: no-repeat;
    background-clip: text;
    color: transparent;
  }
  .dom-run[data-fill="fade"] {
    color: color-mix(in srgb, var(--ink) var(--progress), var(--dom-inactive));
  }
  .dom-run[data-lift] {
    /* Inline fragments that cross a wrap still need relative positioning. */
    position: relative;
  }
  .dom-run[data-glow] {
    text-shadow: 0 0 calc(0.16em * var(--glow)) color-mix(in srgb, var(--ink) calc(32% * var(--glow)), transparent);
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
  #mounted = [];
  #measure = new Set();
  #heights;
  #offsets;
  #lineHeight = 1;
  #gap = 0;
  #stageMargin = 0;
  #layoutKey;
  #layoutDirty = true;
  #active = -1;
  #departures = new Map();
  #settleDuration = 0;
  #target;
  #scrollEnd = -Infinity;
  #scrolling = false;
  #position = 0;
  #direction = 0;
  #offset = 0;
  #size = [];
  #seek;
  #seekScroll;
  #canSeek;

  constructor(document, state, { cues, unsynced, theme, inactive_scale }, { stage, seek, fonts, durationForDistance }) {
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
    if (!stage && !unsynced) {
      root.dataset.scale = "";
      this.#settleDuration = this.#duration(1);
      root.style.setProperty("--dom-inactive-scale", inactive_scale);
      root.style.setProperty("--dom-active-lift", theme.active_line_lift_px / 72);
      root.style.setProperty("--dom-focus-duration", `${state.focusDuration(this.#settleDuration)}ms`);
    }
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

  get scrolling() { return this.#scrolling || this.#departures.size > 0; }
  get #staggered() { return !this.#stage && !this.#unsynced; }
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
      if (this.#stage) this.#stageMargin = parseFloat(style.fontSize) * (this.#theme.syllable_lift_px / 72 + 0.16);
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
      const previous = this.#scrolling ? this.#state.scrollPositionAt(now) : this.#target ?? 0;
      const distance = Math.round(Math.abs(target - previous));
      const duration = animate && !jump && !this.#stage && !this.#unsynced
        && (this.#scrolling || previous !== target) ? this.#duration(distance) : 0;
      if (target !== this.#target || this.#scrolling) {
        this.#state.setScrollTarget(now, target, duration);
        this.#direction = Math.sign(target - previous);
      }
      // Lines that trail the lead keep moving until their own delay has passed.
      this.#scrollEnd = now + duration + (duration && this.#staggered ? this.#state.maxStaggerDelay() : 0);
      this.#target = target;
    }
    this.#scrolling = now < this.#scrollEnd;
    this.#position = this.#scrolling ? this.#state.scrollPositionAt(now) : target;
    const animateFocus = animate && !jump && !this.#stage && !this.#unsynced;
    this.#root.toggleAttribute("data-animate", animateFocus);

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
    let offset = focus - this.#center(this.#position);
    if (this.#stage && active >= 0) {
      const space = height - this.#height(active);
      const margin = Math.max(0, Math.min(this.#stageMargin, space / 2));
      if (space >= 0) {
        const top = this.#offsets[active];
        offset = Math.max(margin, Math.min(space - margin, offset + top)) - top;
      }
    }
    const moved = offset !== this.#offset;
    if (moved) {
      this.#track.style.transform = `translateY(${offset}px)`;
      this.#offset = offset;
    }
    if (this.#staggered) this.#placeCues(focus, now, moved || windowChanged || layoutMeasured || relayout);
    if (moved || windowChanged || layoutMeasured || relayout || this.#canSeek !== canSeek) this.#updateControls(canSeek, height);
    this.#highlight(active, state, windowChanged, reduceMotion, animateFocus ? now : undefined);

    return {
      active: active >= 0 && !this.#cues[active].credits ? active : null,
      next: this.scrolling ? timeMs : next,
      box: this.#stage && active >= 0 ? this.#boundsFor(active) : null,
    };
  }

  // Each cue replays the lead scroll after a delay that grows with its distance behind the lead,
  // and fades with its distance from the focus line.
  #placeCues(focus, now, changed) {
    if (!this.#scrolling && !changed) return;
    const pitch = this.#lineHeight + this.#gap;
    for (const [index, node] of this.#nodes) {
      let shift = 0;
      if (this.#scrolling) {
        const delay = this.#state.staggerDelay((index - this.#position) * this.#direction);
        if (delay > 0) shift = this.#center(this.#position) - this.#center(this.#state.scrollPositionAt(now - delay));
      }
      shift = Math.round(shift * 100) / 100;
      if (shift !== node.shift) {
        node.shift = shift;
        node.element.style.translate = shift ? `0 ${shift}px` : "";
        node.element.toggleAttribute("data-stagger", this.#scrolling);
      }
      const center = this.#offsets[index] + this.#height(index) / 2 + this.#offset + shift - focus;
      const opacity = Math.round(this.#state.distanceOpacity(center / pitch) * 1_000) / 1_000;
      if (opacity !== node.opacity) {
        node.opacity = opacity;
        node.element.style.opacity = opacity === 1 ? "" : opacity;
      }
    }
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

  #duration(distance) {
    return this.#durationForDistance?.(distance)
      ?? this.#theme.scroll_duration_ms + this.#theme.scroll_duration_per_line_ms * distance;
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
    const i = Math.max(0, Math.min(Math.floor(position), this.#cues.length - 2));
    const center = this.#offsets[i] + this.#height(i) / 2;
    if (position === i || this.#cues.length === 1) return center;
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
    if (start === this.#mounted[0] && end === this.#mounted[1]) return false;
    this.#mounted = [start, end];
    let changed = false;
    const document = this.#root.ownerDocument;
    for (const [index, { element, spans }] of this.#nodes) {
      if (index >= start && index < end) continue;
      this.#releaseFocus(element);
      this.#observer.unobserve(element);
      for (const run of spans) run?.float?.cancel();
      element.remove();
      this.#nodes.delete(index);
      this.#measure.delete(index);
      this.#departures.delete(index);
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
      const liftLines = [];
      for (const runs of cue.runs) {
        const line = document.createElement("span");
        line.className = "dom-line";
        line.dir = "auto";
        line.setAttribute("part", "line");
        if (runs.length > 1) line.dataset.timed = "";
        const liftRuns = [];
        let word;
        for (const run of runs) {
          if (run.text && (run.highlight_ms || run.lift_ms || run.offset_ms !== null)) {
            const span = document.createElement("span");
            span.className = "dom-run";
            span.dir = "auto";
            span.setAttribute("part", "syllable");
            span.textContent = run.text;
            const entry = { span, fade: run.whole_span };
            // Keep contiguous syllables in a word together when promoting them to transform boxes.
            if (word && /^\S+\s*$/u.test(run.text)) {
              if (!word.group) {
                word.group = document.createElement("span");
                word.first.replaceWith(word.group);
                word.group.append(word.first);
              }
              word.group.append(span);
            } else {
              line.append(span);
              word = /^\S+$/u.test(run.text) ? { first: span } : undefined;
            }
            if (/\s$/u.test(run.text)) word = undefined;
            if (run.lift_ms > 0) liftRuns.push(entry);
            spans.push(entry);
          } else {
            if (run.text) line.append(run.text);
            spans.push(null);
            if (run.text) word = undefined;
          }
        }
        if (liftRuns.length) liftLines.push({ line, runs: liftRuns });
        element.append(line);
      }
      this.#track.insertBefore(element, before);
      this.#nodes.set(index, { element, spans, liftLines, seekable });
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
    this.#measureLiftBoxes();
    for (const index of this.#measure) {
      const { element } = this.#nodes.get(index);
      this.#heights[index] = parseFloat(view.getComputedStyle(element).height);
      if (!this.#stage && !this.#unsynced) {
        const { textAlign, direction } = view.getComputedStyle(element.firstElementChild);
        element.style.transformOrigin = textAlign === "center" ? "center" : direction === "rtl" ? "right center" : "";
      }
    }
    this.#measure.clear();
    this.#indexHeights();
    for (const [index, { element }] of this.#nodes) element.style.top = `${this.#offsets[index]}px`;
    return true;
  }

  #measureLiftBoxes() {
    const lines = [...this.#measure].flatMap((index) => this.#nodes.get(index).liftLines);
    if (!lines.length) return;
    const { ownerDocument } = this.#root;
    const range = ownerDocument.createRange();
    const ink = (node) => {
      const start = node.length - node.data.trimStart().length;
      const end = node.data.trimEnd().length;
      if (start >= end) return [];
      range.setStart(node, start);
      range.setEnd(node, end);
      return range.getClientRects();
    };
    const inkRects = (line) => {
      const text = ownerDocument.createTreeWalker(line, ownerDocument.defaultView.NodeFilter.SHOW_TEXT);
      const rects = [line.getBoundingClientRect().height];
      while (text.nextNode()) {
        for (const { x, y, width, height } of ink(text.currentNode)) rects.push(x, y, width, height);
      }
      return rects;
    };
    this.#root.dataset.measuring = "";
    const candidates = lines.map(({ line, runs }) => {
      if (line.childNodes.length === 1 && line.firstChild === runs[0].span) {
        return { line, runs, wholeLine: true };
      }
      for (const run of runs) run.span.removeAttribute("data-float-box");
      for (const group of line.children) {
        group.removeAttribute("data-float-box");
        group.style.removeProperty("margin-inline-end");
      }
      return { line, runs };
    });
    for (const candidate of candidates) {
      if (candidate.wholeLine) continue;
      const { line, runs } = candidate;
      candidate.before = inkRects(line);
      candidate.boxes = runs.filter(({ span }) => ink(span.firstChild).length === 1);
    }
    for (const { line, boxes = [] } of candidates) {
      for (const { span } of boxes) {
        span.dataset.floatBox = "";
        if (span.parentElement !== line) span.parentElement.dataset.floatBox = "";
      }
    }
    for (const { line, runs, wholeLine, before, boxes = [] } of candidates) {
      let targetRuns = boxes;
      if (!wholeLine && boxes.length) {
        const preservesLayout = () => {
          const after = inkRects(line);
          return before.length === after.length && before.every((value, i) => Math.abs(value - after[i]) <= 0.05);
        };
        if (!preservesLayout()) {
          for (const { span } of boxes) {
            if (span.parentElement !== line) span.parentElement.removeAttribute("data-float-box");
          }
          if (!preservesLayout()) {
            for (const { span } of boxes) span.removeAttribute("data-float-box");
            targetRuns = [];
            // A word at a wrap boundary can fail the layout check without affecting the rest of the line.
            for (const group of line.children) {
              const word = boxes.filter(({ span }) => span === group || span.parentElement === group);
              if (!word.length) continue;
              group.dataset.floatBox = "";
              for (const { span } of word) span.dataset.floatBox = "";
              let fits = preservesLayout();
              if (!fits) {
                // A trailing space can hang outside an inline line box, but an atomic box counts it.
                const tail = (group.lastElementChild ?? group).lastChild;
                const end = tail.data.trimEnd().length;
                if (end < tail.length) {
                  range.setStart(tail, end);
                  range.setEnd(tail, tail.length);
                  group.style.marginInlineEnd = `-${range.getBoundingClientRect().width}px`;
                  fits = preservesLayout();
                }
              }
              if (fits) {
                targetRuns.push(...word);
              } else {
                group.removeAttribute("data-float-box");
                group.style.removeProperty("margin-inline-end");
                for (const { span } of word) span.removeAttribute("data-float-box");
              }
            }
          }
        }
      }
      for (const run of runs) {
        const target = wholeLine ? line : targetRuns.includes(run) ? run.span : undefined;
        if (target === run.floatTarget) continue;
        run.float?.cancel();
        run.float = undefined;
        run.floatTarget = target;
        run.span.style.top = "";
        run.appliedLift = undefined;
      }
    }
    delete this.#root.dataset.measuring;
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
      if (seekable && element.disabled === canSeek) element.disabled = !canSeek;
    }
  }

  #highlight(active, state, windowChanged, reduceMotion, now) {
    if (active !== this.#active || windowChanged) {
      const previous = active !== this.#active ? this.#nodes.get(this.#active) : undefined;
      previous?.element.removeAttribute("aria-current");
      previous?.element.removeAttribute("data-bright");
      previous?.element.setAttribute("part", "cue");
      if (previous) {
        const runs = [];
        for (const run of previous.spans) {
          if (!run) continue;
          // A lit syllable dims with the rest of the line instead of snapping back.
          if (run.span.dataset.fill === "full") run.span.dataset.fading = "";
          delete run.span.dataset.fill;
          run.highlight = undefined;
          if (run.lift || run.glow) runs.push(run);
        }
        if (runs.length) this.#departures.set(this.#active, { began: now, runs });
      }
      const node = this.#nodes.get(active);
      if (node) {
        for (const run of node.spans) run?.span.removeAttribute("data-fading");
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
    for (const [index, { began, runs }] of this.#departures) {
      const remaining = now === undefined || began === undefined || index === active
        ? 0 : this.#state.motionRemaining(now - began, this.#settleDuration);
      for (const run of runs) {
        this.#applyEffects(run, run.lift * remaining, Math.round(run.glow * remaining));
      }
      if (remaining === 0) this.#departures.delete(index);
    }
    const node = this.#nodes.get(active);
    if (!node || this.#cues[active].credits) return;
    for (const [i, run] of node.spans.entries()) {
      if (!run) continue;
      const highlight = Math.round(state[4 + i * 3] * 1_000);
      const lift = reduceMotion ? 0 : state[5 + i * 3];
      const glow = Math.round(state[6 + i * 3] * 1_000);
      if (highlight !== run.highlight) {
        run.highlight = highlight;
        const fill = highlight === 1_000 ? "full" : highlight === 0 ? "empty" : run.fade ? "fade" : "sweep";
        if (fill !== run.span.dataset.fill) run.span.dataset.fill = fill;
        if (fill === "fade") run.span.style.setProperty("--progress", `${highlight / 10}%`);
        if (fill === "sweep") {
          run.rtl ??= run.span.matches(":dir(rtl)");
          run.span.style.backgroundPositionX = `${(run.rtl ? highlight : 1_000 - highlight) / 10}%`;
        }
      }
      run.lift = lift;
      run.glow = glow;
      this.#applyEffects(run, lift, glow);
    }
  }

  #applyEffects(run, lift, glow) {
    if (lift !== run.appliedLift) {
      if (Boolean(lift) !== Boolean(run.appliedLift)) run.span.toggleAttribute("data-lift", Boolean(lift));
      run.appliedLift = lift;
      const distance = this.#theme.syllable_lift_px / 72;
      if (run.floatTarget) {
        if (!run.float) {
          run.float = run.floatTarget.animate([
            { transform: `translate3d(0, 0, 0) ${liftProjection}` },
            { transform: `translate3d(0, ${-distance}em, 0) ${liftProjection}` },
          ], { duration: 1, fill: "both", composite: "add" });
          run.float.pause();
        }
        run.float.currentTime = lift;
      } else {
        run.span.style.top = lift ? `${-lift * distance}em` : "";
      }
    }
    if (glow !== run.appliedGlow) {
      run.appliedGlow = glow;
      run.span.toggleAttribute("data-glow", glow > 0);
      if (glow > 0) run.span.style.setProperty("--glow", glow / 1_000);
    }
  }
}
