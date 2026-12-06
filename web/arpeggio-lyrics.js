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

const mediaEvents = [
  "emptied", "loadedmetadata", "loadeddata", "durationchange", "play", "playing",
  "pause", "waiting", "canplay", "seeking", "seeked", "ended", "ratechange",
  "timeupdate", "error",
];

export class ArpeggioLyricsElement extends HTMLElement {
  static observedAttributes = ["source", "layout", "current-time", "playing"];

  #config = { lyrics: null, theme: null, fonts: [], layout: "scroll" };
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

  #facade;

  constructor() {
    super();
    const element = this;
    this.#facade = Object.freeze({
      get activeCue() { return element.#active; },
      get stageBox() { return element.#box; },
      visibleCueBounds: () => this.#bounds.slice(),
      relayout: () => this.#requestFrame(),
    });
    const shadow = this.attachShadow({ mode: "open" });
    shadow.innerHTML = `
      <style>
        :host { display: block; position: relative; }
        canvas, .cues { position: absolute; inset: 0; width: 100%; height: 100%; }
        canvas { display: block; pointer-events: none; }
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
      <canvas part="canvas" aria-hidden="true"></canvas>
      <div class="cues" role="group" aria-label="Seek by lyric" tabindex="-1"></div>
    `;
    this.#canvas = shadow.querySelector("canvas");
    this.#controls = shadow.querySelector(".cues");
  }

  get lyrics() { return this.#config.lyrics; }
  set lyrics(value) { this.#configure("lyrics", value); }
  get theme() { return this.#config.theme; }
  set theme(value) { this.#configure("theme", value); }
  get fonts() { return this.#config.fonts; }
  set fonts(value) { this.#configure("fonts", value); }
  get layout() { return this.#config.layout; }
  set layout(value) { this.#configure("layout", value === "stage" ? "stage" : "scroll"); }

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
      case "playing": this.playing = value !== null; break;
      case "current-time":
        if (value?.trim()) this.currentTime = Number(value);
        break;
    }
  }

  connectedCallback() {
    for (const property of ["lyrics", "theme", "fonts", "layout", "source", "currentTime", "playing", "host"]) {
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
    this.#resize.observe(this.#canvas);
    this.#intersecting = true;
    this.#intersection = new this.#view.IntersectionObserver(([entry]) => {
      this.#intersecting = entry.isIntersecting;
      this.#requestFrame();
    });
    this.#intersection.observe(this);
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
      this.#media?.removeEventListener(event, this.#requestFrame);
      media?.addEventListener(event, this.#requestFrame);
    }
    this.#media = media;
  }

  #requestFrame = () => {
    if (!this.#connection) return;
    this.#view.clearTimeout(this.#timer);
    this.#timer = 0;
    this.#raf ||= this.#view.requestAnimationFrame(this.#draw);
  };

  #draw = () => {
    this.#raf = this.#timer = 0;
    const { clientWidth, clientHeight } = this.#canvas;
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
    const width = Math.max(1, Math.round(clientWidth * scale));
    const height = Math.max(1, Math.round(clientHeight * scale));
    const reduceMotion = this.#motion.matches;
    if (this.#attempt?.config !== this.#config || this.#attempt.width !== width
        || this.#attempt.height !== height || this.#attempt.reduceMotion !== reduceMotion) {
      this.#attempt = { config: this.#config, width, height, reduceMotion };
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
    const { renderer } = this.#applied;
    const media = this.#media;
    const timeMs = this.currentTime * 1_000;
    const scaleX = clientWidth / this.#canvas.width;
    const scaleY = clientHeight / this.#canvas.height;
    const cssBox = ([x, y, width, height]) => ({
      x: x * scaleX, y: y * scaleY, width: width * scaleX, height: height * scaleY,
    });
    let box;
    try {
      if (!(this.#host.isVisible?.() ?? this.#intersecting)) return;
      if (renderer !== this.#applied?.renderer) return;
      const active = renderer.paint(timeMs) ?? null;
      this.#positionButtons(renderer.visibleCueBounds(), active, cssBox);
      const bounds = renderer.stageBox();
      box = bounds.length ? cssBox(bounds) : null;
      this.#errors.delete("frame");
      if (media && this.playing && !media.seeking && media.playbackRate > 0
          && media.readyState >= media.HAVE_FUTURE_DATA) {
        const next = renderer.nextUpdateMs(timeMs);
        if (next !== undefined) {
          if (next <= timeMs) {
            this.#requestFrame();
          } else {
            const delay = (next - timeMs) / media.playbackRate;
            this.#timer = this.#view.setTimeout(this.#draw, Math.max(8, Math.min(delay, 2_147_483_647)));
          }
        }
      }
    } catch (error) {
      this.#errors.set("frame", error?.message ?? String(error));
      return;
    }
    this.#setStageBox(box);
  }

  async #build(attempt, connection) {
    const { config, width, height, reduceMotion } = attempt;
    const { lyrics, layout, theme, fonts } = config;
    const isCurrent = () => this.#attempt === attempt && this.#config === config && this.#connection === connection;
    let phase = "connect";
    let renderer;
    try {
      const wasm = await loadWasm();
      if (!isCurrent()) return;
      phase = "lyrics";
      if (!Array.isArray(lyrics)) throw new TypeError("lyrics must be an array or null");
      const lyricsJson = JSON.stringify(lyrics);
      if (!lyricsJson) throw new TypeError("lyrics must serialize as an array");
      phase = "theme";
      if (theme !== null && (typeof theme !== "object" || Array.isArray(theme))) {
        throw new TypeError("theme must be a settings object or null");
      }
      if (!Array.isArray(fonts)) throw new TypeError("fonts must be an array of Uint8Array values");
      const effectiveTheme = reduceMotion ? { ...theme, syllable_lift_px: 0 } : theme;
      const themeJson = effectiveTheme === null ? undefined : JSON.stringify(effectiveTheme);
      if (!isCurrent()) return;
      phase = "layout";
      renderer = wasm.CanvasRenderer.fromLyrics(this.#canvas, width, height, lyricsJson, layout, themeJson, fonts);
      const previous = this.#applied;
      const newLyrics = previous?.config.lyrics !== lyrics;
      let info = previous?.info;
      if (newLyrics) {
        const { cues } = JSON.parse(renderer.timelineJson());
        const lineCount = cues.reduce((count, cue) => count + cue.lines.length, 0);
        const timed = JSON.parse(lyricsJson).some((line) => line.text.trim() && line.syllables?.length);
        info = { lineCount, syncType: timed ? "syllable" : lineCount ? "line" : "none" };
        this.#buildButtons(cues);
      }
      this.#applied = { config, renderer, info };
      previous?.renderer.free();
      for (const recovered of ["connect", "lyrics", "theme", "layout"]) this.#errors.delete(recovered);
      if (newLyrics || previous.config.theme !== theme || previous.config.fonts !== fonts) {
        this.#loaded = { ...info };
      }
      this.#requestFrame();
    } catch (error) {
      if (renderer && this.#applied?.renderer !== renderer) renderer.free();
      if (!isCurrent()) return;
      if (error?.name === "LyricsError") phase = "lyrics";
      if (error?.name === "ThemeError") phase = "theme";
      this.#report(phase, error);
    }
  }

  #clear() {
    if (!this.#applied) return;
    this.#applied.renderer.free();
    this.#applied = undefined;
    this.#loaded = undefined;
    this.#errors.delete("frame");
    this.#canvas.getContext("2d").clearRect(0, 0, this.#canvas.width, this.#canvas.height);
    this.#buildButtons([]);
    this.#setStageBox(null);
  }

  #buildButtons(cues) {
    if (this.shadowRoot.activeElement?.localName === "button") this.#controls.focus({ preventScroll: true });
    this.#buttons.clear();
    this.#visible.clear();
    this.#active = null;
    this.#bounds = [];
    const fragment = this.ownerDocument.createDocumentFragment();
    for (const [index, cue] of cues.entries()) {
      if (!cue.lines.length) continue;
      const button = this.ownerDocument.createElement("button");
      button.type = "button";
      button.setAttribute("part", "cue");
      button.setAttribute("aria-label", cue.lines.join(" / "));
      button.hidden = true;
      button.addEventListener("click", () => this.#seek(Math.max(0, cue.time_ms / 1_000)));
      this.#buttons.set(index, button);
      fragment.append(button);
    }
    this.#controls.replaceChildren(fragment);
  }

  #positionButtons(packed, active, cssBox) {
    const visible = new Set();
    const bounds = [];
    const canSeek = Boolean(this.#host.seek) || !this.#media
      || (this.#media.readyState >= this.#media.HAVE_METADATA && !this.#media.error);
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
      if (!canSeek && this.shadowRoot.activeElement === button) this.#controls.focus({ preventScroll: true });
      button.disabled = !canSeek;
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
