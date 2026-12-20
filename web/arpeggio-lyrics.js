let wasmPromise;

function loadWasm() {
  wasmPromise ??= import("./pkg/arpeggio.js").then(async (wasm) => {
    await wasm.default();
    return wasm;
  }).catch((error) => {
    wasmPromise = undefined;
    throw error;
  });
  return wasmPromise;
}

/** Parse LRC into structured lyrics, song metadata, and source diagnostics. */
export async function parseLrc(text) {
  const wasm = await loadWasm();
  return JSON.parse(wasm.parseLrcJson(text));
}

/** Parse UTF-8 lyrics in the specified lrc, ttml, srt, or qrc format. */
export async function parseLyrics(text, format) {
  const wasm = await loadWasm();
  return JSON.parse(wasm.parseLyricsJson(text, format));
}

const mediaEvents = [
  "emptied", "loadedmetadata", "loadeddata", "durationchange", "play", "playing",
  "pause", "waiting", "canplay", "seeking", "seeked", "ended", "ratechange",
  "timeupdate", "error",
];

const maxMilliseconds = 4_294_967_295;
const cssSettings = [
  ["disable_richsync", "disable-richsync"],
  ["hide_credits", "hide-credits"],
  ["long_word_threshold_ms", "long-word-threshold", 0, maxMilliseconds, true],
  ["long_word_wrap_threshold", "long-word-wrap-threshold", 0, maxMilliseconds, true],
  ["line_synced_animation_delay_ms", "line-synced-animation-delay", 0, maxMilliseconds, true],
  ["swipe_lead_ratio", "swipe-lead-ratio", 0, 1],
  ["swipe_duration_ratio", "swipe-duration-ratio", 0, Number.MAX_VALUE],
  ["lyric_ending_threshold_s", "lyric-ending-threshold-s", 0, Number.MAX_VALUE],
  ["early_scroll_consider_s", "early-scroll-consider-s", 0, Number.MAX_VALUE],
  ["passive_scroll_enabled", "passive-scroll-enabled"],
  ["passive_scroll_seconds_per_line", "passive-scroll-seconds-per-line", 0.001, maxMilliseconds],
];

function cssScrollMs(delay) {
  const ms = Number(/^(\S+)s,\s*0s$/.exec(delay)?.[1]) * 1_000;
  return ms >= 0 && ms <= maxMilliseconds ? Math.round(ms) : undefined;
}

function cssColorHex(value) {
  const channels = /^color\(srgb (.+)\)$/.exec(value)?.[1];
  if (!channels) return undefined;
  const [red, green, blue, alpha = 1] = channels.split(/[\s/]+/);
  const hex = [red, green, blue, alpha].map((channel) =>
    Math.round(Math.max(0, Math.min(1, channel === "none" ? 0 : Number(channel))) * 255)
      .toString(16).padStart(2, "0"));
  if (hex[3] === "ff") hex.pop();
  return `#${hex.join("")}`;
}

export class ArpeggioLyricsElement extends HTMLElement {
  static observedAttributes = ["source", "layout", "current-time", "playing", "backend"];

  #config = { lyrics: null, songwriters: null, theme: null, fonts: [], layout: "scroll", backend: "canvas" };
  #source = null;
  #host = {};
  #manualTime = 0;
  #manualPlaying = false;
  #media = null;
  #connection;
  #view;
  #motion;
  #resize;
  #intersection;
  #intersecting = true;
  #raf = 0;
  #timer = 0;
  #themeTimer;
  #themeColors;
  #themeTiming;
  #cssTheme = {};
  #attempt;
  #applied;
  #loaded;
  #errors = new Map();
  #canvas;
  #controls;
  #buttons = new Map();
  #visible = new Set();
  #active = null;
  #bounds = [];
  #box = null;
  #lastDomPaint;
  #jump = false;

  #facade;

  constructor() {
    super();
    const element = this;
    this.#facade = Object.freeze({
      get activeCue() { return element.#active; },
      get stageBox() { return element.#box; },
      visibleCueBounds: () => this.#applied?.dom?.visibleCueBounds() ?? this.#bounds.slice(),
      relayout: () => {
        this.#applied?.dom?.refreshLayout(true);
        this.#requestFrame();
      },
    });
    const shadow = this.attachShadow({ mode: "open" });
    shadow.innerHTML = `
      <style>
        :host { display: block; position: relative; }
        canvas, .cues { position: absolute; inset: 0; width: 100%; height: 100%; }
        .cues[hidden] { display: none; }
        canvas { display: block; pointer-events: none; }
        [data-theme="active_color"] { background-color: color(from var(--arpeggio-active-color) srgb r g b / alpha); }
        [data-theme="inactive_color"] { background-color: color(from var(--arpeggio-inactive-color) srgb r g b / alpha); }
        [data-theme="background"] { background-color: color(from var(--arpeggio-background) srgb r g b / alpha); }
        .theme-timing {
          scale: calc(var(--arpeggio-target-scroll-pos-ratio) + 0);
          /* The second delay distinguishes an explicit zero from the initial value. */
          transition-delay: var(--arpeggio-line-scroll-duration), 0s;
        }
        .cues { pointer-events: none; }
        button {
          appearance: none;
          position: absolute;
          padding: 0;
          border: 0;
          border-radius: 0.35rem;
          background: transparent;
          cursor: pointer;
          pointer-events: auto;
        }
        button:disabled { pointer-events: none; }
        button:not(:disabled):hover { background: #ffffff12; }
        button:focus-visible { outline: 2px solid Highlight; outline-offset: -2px; }
      </style>
      <span data-theme="active_color" hidden></span>
      <span data-theme="inactive_color" hidden></span>
      <span data-theme="background" hidden></span>
      <span class="theme-timing" hidden></span>
      <canvas part="canvas" aria-hidden="true"></canvas>
      <div class="cues" role="group" aria-label="Seek by lyric" tabindex="-1"></div>
    `;
    this.#themeColors = shadow.querySelectorAll("[data-theme]");
    this.#themeTiming = shadow.querySelector(".theme-timing");
    this.#canvas = shadow.querySelector("canvas");
    this.#controls = shadow.querySelector(".cues");
  }

  get lyrics() { return this.#config.lyrics; }
  set lyrics(value) { this.#configure("lyrics", value); }
  get songwriters() { return this.#config.songwriters; }
  set songwriters(value) { this.#configure("songwriters", value ?? null); }
  get theme() { return this.#config.theme; }
  set theme(value) { this.#configure("theme", value); }
  get fonts() { return this.#config.fonts; }
  set fonts(value) { this.#configure("fonts", value); }
  get layout() { return this.#config.layout; }
  set layout(value) { this.#configure("layout", value === "stage" ? "stage" : "scroll"); }

  get backend() { return this.#config.backend; }
  set backend(value) { this.#configure("backend", value === "dom" ? "dom" : "canvas"); }

  get source() { return this.#source; }
  set source(value) {
    this.#source = value;
    if (this.#connection) this.#bindMedia();
  }

  get mediaElement() { return this.#media; }
  get currentTime() { return this.#media?.currentTime ?? this.#manualTime; }
  set currentTime(value) {
    if (!this.#media && Number.isFinite(value) && value >= 0 && value <= Number.MAX_SAFE_INTEGER / 1_000) {
      this.#manualTime = value;
      this.#requestFrame();
    }
  }

  get playing() { return this.#media ? !this.#media.paused && !this.#media.ended : this.#manualPlaying; }
  set playing(value) {
    if (!this.#media) {
      this.#manualPlaying = Boolean(value);
      this.#requestFrame();
    }
  }

  get host() { return this.#host; }
  set host(value) {
    this.#host = value ?? {};
    this.#requestFrame();
  }

  get renderer() { return this.#applied ? this.#facade : null; }
  get status() {
    if (this.#errors.size) return "error";
    return this.#applied ? "rendering" : "idle";
  }

  attributeChangedCallback(name, previous, value) {
    if (previous === value) return;
    switch (name) {
      case "source": this.source = value; break;
      case "layout": this.layout = value; break;
      case "backend": this.backend = value; break;
      case "playing": this.playing = value !== null; break;
      case "current-time":
        if (value?.trim()) this.currentTime = Number(value);
        break;
    }
  }

  connectedCallback() {
    for (const property of ["lyrics", "songwriters", "theme", "fonts", "layout", "source", "currentTime", "playing", "host", "backend"]) {
      if (Object.hasOwn(this, property)) {
        const value = this[property];
        delete this[property];
        this[property] = value;
      }
    }

    this.#view = this.ownerDocument.defaultView;
    if (!this.#view) {
      this.#report("connect", new Error("No browsing context"));
      return;
    }
    this.#connection = new AbortController();
    const { signal } = this.#connection;
    this.ownerDocument.addEventListener("visibilitychange", this.#requestFrame, { signal });
    this.#motion = this.#view.matchMedia("(prefers-reduced-motion: reduce)");
    this.#motion.addEventListener("change", this.#requestFrame, { signal });
    this.#resize = new this.#view.ResizeObserver(this.#requestFrame);
    this.#resize.observe(this);
    this.#resize.observe(this.#canvas);
    this.#intersecting = true;
    this.#intersection = new this.#view.IntersectionObserver(([entry]) => {
      this.#intersecting = entry.isIntersecting;
      this.#requestFrame();
    });
    this.#intersection.observe(this);
    // Stylesheet edits and media query changes can occur without a DOM mutation.
    this.#themeTimer = this.#view.setInterval(() => {
      if (!this.#attempt || this.ownerDocument.hidden) return;
      const themeChanged = this.#readCssTheme();
      const layoutChanged = this.#applied?.dom?.refreshLayout();
      if (themeChanged || layoutChanged) this.#requestFrame();
    }, 250);
    this.#bindMedia();
  }

  disconnectedCallback() {
    this.#connection?.abort();
    this.#connection = undefined;
    this.#resize?.disconnect();
    this.#intersection?.disconnect();
    this.#setMedia(null);
    this.#view?.cancelAnimationFrame(this.#raf);
    this.#view?.clearTimeout(this.#timer);
    this.#view?.clearInterval(this.#themeTimer);
    this.#raf = this.#timer = 0;
    this.#attempt = undefined;
    this.#clear();
    this.#errors.clear();
  }

  #configure(key, value) {
    if (this.#config[key] === value) return;
    this.#config = { ...this.#config, [key]: value };
    this.#requestFrame();
  }

  #bindMedia() {
    try {
      const media = typeof this.#source === "string"
        ? this.getRootNode().querySelector(this.#source)
        : this.#source;
      const MediaElement = media?.ownerDocument?.defaultView?.HTMLMediaElement;
      if (media !== null && (!MediaElement || !(media instanceof MediaElement))) {
        throw new TypeError("source must resolve to an audio or video element");
      }
      this.#setMedia(media);
      this.#errors.delete("source");
    } catch (error) {
      this.#report("source", error);
    }
    this.#requestFrame();
  }

  #setMedia(media) {
    if (media === this.#media) return;
    for (const event of mediaEvents) {
      this.#media?.removeEventListener(event, this.#mediaUpdate);
      media?.addEventListener(event, this.#mediaUpdate);
    }
    this.#media = media;
    this.#jump = true;
  }

  #mediaUpdate = (event) => {
    if (event.type === "seeking" || event.type === "emptied") this.#jump = true;
    this.#requestFrame();
  };

  #requestFrame = () => {
    if (!this.#connection) return;
    this.#view.clearTimeout(this.#timer);
    this.#timer = 0;
    this.#raf ||= this.#view.requestAnimationFrame(this.#draw);
  };

  #readCssTheme() {
    const timing = this.#view.getComputedStyle(this.#themeTiming);
    const focus = Number(timing.scale || NaN);
    const duration = timing.getPropertyValue("--arpeggio-line-scroll-duration").trim();
    const theme = {
      focus_position: focus >= 0 && focus <= 1 ? focus : undefined,
      scroll_duration_ms: cssScrollMs(timing.transitionDelay),
      scrollFormula: /\bdistance\b/.test(duration) ? duration : undefined,
    };
    for (const [field, name, min, max, integer] of cssSettings) {
      const value = timing.getPropertyValue(`--arpeggio-${name}`).trim();
      if (min === undefined) {
        theme[field] = value === "true" ? true : value === "false" ? false : undefined;
      } else {
        const number = /^[+-]?(?:\d*\.\d+|\d+)(?:e[+-]?\d+)?$/i.test(value) ? Number(value) : NaN;
        theme[field] = number >= min && number <= max && (!integer || Number.isInteger(number)) ? number : undefined;
      }
    }
    for (const swatch of this.#themeColors) {
      theme[swatch.dataset.theme] = cssColorHex(this.#view.getComputedStyle(swatch).backgroundColor);
    }
    if (Object.keys(theme).every((field) => theme[field] === this.#cssTheme[field])) return false;
    this.#cssTheme = theme;
    return true;
  }

  #draw = () => {
    this.#raf = this.#timer = 0;
    const isDom = this.#config.backend === "dom";
    const surface = !isDom && this.#canvas.isConnected ? this.#canvas : this;
    const { clientWidth, clientHeight } = surface;
    if (this.#config.lyrics === null) {
      this.#attempt = undefined;
      this.#clear();
      for (const phase of ["connect", "layout", "lyrics", "theme"]) this.#errors.delete(phase);
      return;
    }
    if (!clientWidth || !clientHeight) {
      this.#setStageBox(null);
      return;
    }
    const scale = Math.min(this.#view.devicePixelRatio, 2, 1_280 / Math.max(clientWidth, clientHeight));
    const width = isDom ? 0 : Math.max(1, Math.round(clientWidth * scale));
    const height = isDom ? 0 : Math.max(1, Math.round(clientHeight * scale));
    const reduceMotion = this.#motion.matches;
    if (this.#attempt?.config !== this.#config) this.#readCssTheme();
    if (this.#attempt?.config !== this.#config || this.#attempt.cssTheme !== this.#cssTheme
        || this.#attempt.width !== width
        || this.#attempt.height !== height || this.#attempt.reduceMotion !== reduceMotion) {
      this.#attempt = { config: this.#config, cssTheme: this.#cssTheme, width, height, reduceMotion };
      void this.#build(this.#attempt, this.#connection);
    }
    if (!this.#applied) return;
    this.#paint(clientWidth, clientHeight);
    const loaded = this.#loaded;
    this.#loaded = undefined;
    if (loaded) this.#emit("lyrics-loaded", loaded);
  };

  #paint(clientWidth, clientHeight) {
    if (this.ownerDocument.hidden) return;
    const { renderer, dom } = this.#applied;
    const media = this.#media;
    const timeMs = this.currentTime * 1_000;
    let box;
    try {
      if (!(this.#host.isVisible?.() ?? this.#intersecting)) return;
      if (renderer !== this.#applied?.renderer) return;
      let next;
      if (dom) {
        const now = this.#view.performance.now();
        const previous = this.#lastDomPaint;
        const delta = timeMs - (previous?.timeMs ?? timeMs);
        const expected = (now - (previous?.now ?? now)) * (media?.playbackRate ?? 1);
        const jump = this.#jump || !previous || delta < 0
          || (!this.playing && delta !== 0) || (!media && delta > Math.max(50, expected + 34));
        const reduceMotion = this.#motion.matches;
        const frame = dom.draw(timeMs, {
          width: clientWidth, height: clientHeight, now, jump, reduceMotion,
          animate: this.playing && !reduceMotion && !media?.seeking,
          canSeek: this.#canSeek(),
        });
        this.#lastDomPaint = { timeMs, now };
        this.#jump = false;
        this.#active = frame.active;
        box = frame.box;
        next = frame.next;
      } else {
        const scaleX = clientWidth / this.#canvas.width;
        const scaleY = clientHeight / this.#canvas.height;
        const cssBox = ([x, y, width, height]) => ({
          x: x * scaleX, y: y * scaleY, width: width * scaleX, height: height * scaleY,
        });
        const active = renderer.paint(timeMs) ?? null;
        this.#positionButtons(renderer.visibleCueBounds(), active, cssBox);
        const bounds = renderer.stageBox();
        box = bounds.length ? cssBox(bounds) : null;
      }
      this.#errors.delete("frame");
      if (media && this.playing && !media.seeking && media.playbackRate > 0
          && media.readyState >= media.HAVE_FUTURE_DATA) {
        next ??= dom ? Infinity : renderer.nextUpdateMs(timeMs);
        if (Number.isFinite(next) && next > timeMs + 0.0001) {
          const delay = (next - timeMs) / media.playbackRate;
          this.#timer = this.#view.setTimeout(this.#draw, Math.max(8, Math.min(delay, 2_147_483_647)));
        } else if (Number.isFinite(next)) {
          this.#requestFrame();
        }
      } else if (dom && this.playing && dom.scrolling) {
        this.#requestFrame();
      }
    } catch (error) {
      this.#errors.set("frame", error?.message ?? String(error));
      return;
    }
    this.#setStageBox(box);
  }

  async #build(attempt, connection) {
    const { config, cssTheme, width, height, reduceMotion } = attempt;
    const { lyrics, songwriters, layout, theme, fonts, backend } = config;
    const isCurrent = () => this.#attempt === attempt && this.#config === config
      && this.#cssTheme === cssTheme && this.#connection === connection;
    let phase = "connect";
    let renderer;
    let dom;
    try {
      const [wasm, domModule] = await Promise.all([
        loadWasm(), backend === "dom" ? import("./dom-lyrics.js") : undefined,
      ]);
      if (!isCurrent()) return;
      phase = "lyrics";
      if (!Array.isArray(lyrics)) throw new TypeError("lyrics must be an array or null");
      if (songwriters !== null && typeof songwriters !== "string") {
        throw new TypeError("songwriters must be a string or null");
      }
      const lyricsJson = JSON.stringify(lyrics);
      if (!lyricsJson) throw new TypeError("lyrics must serialize as an array");
      phase = "theme";
      if (theme !== null && (typeof theme !== "object" || Array.isArray(theme))) {
        throw new TypeError("theme must be a settings object or null");
      }
      if (!Array.isArray(fonts)) throw new TypeError("fonts must be an array of Uint8Array values");
      const effectiveTheme = reduceMotion ? {
        ...theme, syllable_lift_px: 0, scroll_duration_ms: 0, scroll_duration_per_line_ms: 0,
        scroll_stagger_ms: 0, active_line_lift_px: 0,
      } : theme;
      let themeJson = effectiveTheme === null ? undefined : JSON.stringify(effectiveTheme);
      const { scrollFormula, ...cssDefaults } = cssTheme;
      let durationForDistance;
      if (scrollFormula || Object.values(cssDefaults).some((value) => value !== undefined)) {
        const settings = themeJson === undefined ? {} : JSON.parse(themeJson);
        if (settings && typeof settings === "object" && !Array.isArray(settings)) {
          themeJson = JSON.stringify({ ...cssDefaults, ...settings });
          if (scrollFormula && settings.scroll_duration_ms === undefined
              && settings.scroll_duration_per_line_ms === undefined) {
            const durations = new Map();
            durationForDistance = (distance) => {
              if (!durations.has(distance)) {
                const { style } = this.#themeTiming;
                try {
                  style.transitionDelay = `${scrollFormula.replace(/\bdistance\b/g, String(distance))}, 0s`;
                  durations.set(distance, cssScrollMs(this.#view.getComputedStyle(this.#themeTiming).transitionDelay));
                } finally {
                  style.removeProperty("transition-delay");
                }
              }
              return durations.get(distance);
            };
          }
        }
      }
      if (!isCurrent()) return;
      phase = "layout";
      if (domModule) {
        renderer = new wasm.PlaybackTimeline(lyricsJson, layout, themeJson, songwriters ?? undefined);
        phase = "theme";
        const faces = fonts.length ? JSON.parse(wasm.domFontFaces(fonts)) : [];
        const view = JSON.parse(renderer.timelineJson());
        const loadedFonts = await domModule.loadDomFonts(this.ownerDocument, view.theme.font, fonts, faces);
        if (!isCurrent()) {
          renderer.free();
          return;
        }
        phase = "layout";
        dom = new domModule.DomLyricsView(this.ownerDocument, renderer, view, {
          stage: layout === "stage", seek: (time) => this.#seek(time), fonts: loadedFonts, durationForDistance,
        });
      } else {
        renderer = wasm.CanvasRenderer.fromLyrics(this.#canvas, width, height, lyricsJson, layout, themeJson, fonts,
          songwriters ?? undefined, durationForDistance);
      }
      const previous = this.#applied;
      const newLyrics = previous?.config.lyrics !== lyrics;
      const credits = renderer.creditsLabel();
      const newCredits = previous?.credits !== credits;
      const backendChanged = previous?.config.backend !== backend;
      let info = previous?.info;
      if (newLyrics || newCredits || backendChanged) {
        const { cues, unsynced } = dom?.info ?? JSON.parse(renderer.timelineJson());
        const lineCount = cues.reduce((count, cue) => count + cue.lines.length, 0);
        const timed = JSON.parse(lyricsJson).some((line) => line.text.trim() && line.syllables?.length);
        info = { lineCount, syncType: timed ? "syllable" : lineCount && !unsynced ? "line" : "none" };
        this.#buildButtons(dom ? [] : cues, unsynced, dom ? undefined : credits);
      }
      if (dom) {
        const preserveFocus = previous?.dom?.hasFocus || this.#controls.contains(this.shadowRoot.activeElement);
        dom.connect(this.shadowRoot, this.#requestFrame, preserveFocus);
        this.#controls.hidden = true;
        if (this.#canvas.isConnected) {
          this.#canvas.remove();
          if (previous && !previous.dom) this.#canvas.width = this.#canvas.height = 0;
        }
        this.#lastDomPaint = undefined;
      } else if (!this.#canvas.isConnected) {
        this.#controls.hidden = false;
        this.shadowRoot.insertBefore(this.#canvas, this.#controls);
        if (previous?.dom?.hasFocus) this.#controls.focus({ preventScroll: true });
      }
      this.#applied = { config, renderer, dom, info, credits };
      if (previous?.dom) previous.dom.free();
      else previous?.renderer.free();
      for (const recovered of ["connect", "lyrics", "theme", "layout"]) this.#errors.delete(recovered);
      if (newLyrics || newCredits || backendChanged || previous.config.theme !== theme || previous.config.fonts !== fonts) {
        this.#loaded = { ...info };
      }
      this.#requestFrame();
    } catch (error) {
      if (renderer && this.#applied?.renderer !== renderer) {
        if (dom) dom.free();
        else renderer.free();
      }
      if (!isCurrent()) return;
      if (error?.name === "LyricsError") phase = "lyrics";
      if (error?.name === "ThemeError") phase = "theme";
      this.#report(phase, error);
    }
  }

  #clear() {
    if (!this.#applied) return;
    const { dom, renderer } = this.#applied;
    if (dom) dom.free();
    else {
      renderer.free();
      this.#canvas.getContext("2d").clearRect(0, 0, this.#canvas.width, this.#canvas.height);
    }
    this.#lastDomPaint = undefined;
    this.#applied = undefined;
    this.#loaded = undefined;
    this.#errors.delete("frame");
    this.#buildButtons([]);
    this.#setStageBox(null);
  }

  #buildButtons(cues, unsynced = false, credits) {
    if (this.shadowRoot.activeElement?.localName === "button") this.#controls.focus({ preventScroll: true });
    this.#buttons.clear();
    this.#visible.clear();
    this.#active = null;
    this.#bounds = [];
    const fragment = this.ownerDocument.createDocumentFragment();
    if (credits) cues.push({ lines: [credits], credits: true });
    for (const [index, cue] of cues.entries()) {
      if (!cue.lines.length) continue;
      const button = this.ownerDocument.createElement("button");
      button.type = "button";
      button.setAttribute("part", "cue");
      button.setAttribute("aria-label", cue.lines.join(" / "));
      button.hidden = true;
      if (unsynced || cue.credits) {
        button.dataset.static = "";
      } else {
        button.addEventListener("click", () => this.#seek(Math.max(0, cue.time_ms / 1_000)));
      }
      this.#buttons.set(index, button);
      fragment.append(button);
    }
    this.#controls.replaceChildren(fragment);
  }

  #positionButtons(packed, active, cssBox) {
    const visible = new Set();
    const bounds = [];
    const canSeek = this.#canSeek();
    for (let i = 0; i < packed.length; i += 5) {
      const cue = packed[i];
      const button = this.#buttons.get(cue);
      if (!button) continue;
      const box = cssBox(packed.subarray(i + 1, i + 5));
      bounds.push(Object.freeze({ cue, ...box }));
      button.style.left = `${box.x}px`;
      button.style.top = `${box.y}px`;
      button.style.width = `${box.width}px`;
      button.style.height = `${box.height}px`;
      const disabled = !canSeek || Object.hasOwn(button.dataset, "static");
      if (disabled && this.shadowRoot.activeElement === button) this.#controls.focus({ preventScroll: true });
      button.disabled = disabled;
      button.hidden = false;
      visible.add(cue);
    }
    for (const cue of this.#visible) {
      if (visible.has(cue)) continue;
      const button = this.#buttons.get(cue);
      if (this.shadowRoot.activeElement === button) this.#controls.focus({ preventScroll: true });
      button.hidden = true;
    }
    if (active !== this.#active) {
      this.#buttons.get(this.#active)?.removeAttribute("aria-current");
      this.#buttons.get(active)?.setAttribute("aria-current", "true");
    }
    this.#visible = visible;
    this.#bounds = bounds;
    this.#active = active;
  }

  #canSeek() {
    return Boolean(this.#host.seek) || !this.#media
      || (this.#media.readyState >= this.#media.HAVE_METADATA && !this.#media.error);
  }

  #seek(timeS) {
    try {
      if (this.#host.seek) {
        this.#host.seek(timeS);
      } else if (this.#media) {
        const { duration } = this.#media;
        this.#media.currentTime = Number.isFinite(duration) ? Math.min(timeS, duration) : timeS;
      } else {
        this.currentTime = timeS;
      }
      this.#jump = true;
      this.#errors.delete("seek");
      this.#requestFrame();
      this.#emit("line-click", { timeS });
    } catch (error) {
      this.#report("seek", error);
    }
  }

  #setStageBox(box) {
    if (box === this.#box || (box && this.#box
        && box.x === this.#box.x && box.y === this.#box.y
        && box.width === this.#box.width && box.height === this.#box.height)) return;
    const detail = { box: box && Object.freeze(box) };
    this.#box = detail.box;
    try {
      this.#host.onStageLayout?.(detail.box);
      this.#errors.delete("host");
    } catch (error) {
      this.#report("host", error);
    }
    if (this.#box === detail.box) this.#emit("stage-layout", detail);
  }

  #emit(name, detail) {
    this.dispatchEvent(new CustomEvent(`arpeggio:${name}`, { detail, bubbles: true, composed: true }));
  }

  #report(phase, error) {
    const message = error?.message ?? String(error);
    if (this.#errors.get(phase) === message) return;
    this.#errors.set(phase, message);
    queueMicrotask(() => this.#emit("error", { phase, error }));
  }
}

if (!customElements.get("arpeggio-lyrics")) {
  customElements.define("arpeggio-lyrics", ArpeggioLyricsElement);
}
