import { start } from "./page.mjs";

const backend = new URL(location.href).pathname.slice(1, -5);
const encoder = new TextEncoder();
let seekWhilePlaying = false;

start(async (host, lines, initialMs) => {
  await import(`/${backend}/arpeggio-lyrics.js`);
  const view = document.createElement("arpeggio-lyrics");
  view.backend = backend;
  view.theme = { text_size: 48.6 };
  view.currentTime = initialMs / 1_000;
  view.lyrics = lines.map(({ text, startMs, endMs, parts }) => {
    let byteStart = 0;
    const syllables = parts.map((part) => {
      const syllable = { byteStart, offsetMs: part.startMs - startMs };
      byteStart += encoder.encode(part.text).length;
      return syllable;
    });
    return { text, startMs, endMs, syllables };
  });
  view.addEventListener("arpeggio:error", (event) => {
    window.rendererError = String(event.detail.error);
  });
  host.append(view);
  return {
    update(ms) { view.currentTime = ms / 1_000; },
    playing(value) { view.playing = value || seekWhilePlaying; },
    line() {
      const node = view.shadowRoot.querySelector('button[aria-current="true"]:not([hidden]):not([inert])');
      return node && { node, text: node.ariaLabel };
    },
    resized() {
      if (backend === "dom") {
        const dom = view.shadowRoot.querySelector('[part="viewport"]');
        const font = parseFloat(getComputedStyle(dom).fontSize);
        return Math.abs(font - 48.6 * host.clientHeight / 1080) < 0.01;
      }
      const canvas = view.shadowRoot.querySelector("canvas");
      const scale = Math.min(devicePixelRatio, 2, 1_280 / Math.max(host.clientWidth, host.clientHeight));
      return canvas.width === Math.round(host.clientWidth * scale)
        && canvas.height === Math.round(host.clientHeight * scale);
    },
  };
});

window.ready = window.ready.then((ready) => {
  if (!ready) return ready;
  return {
    ...ready,
    async seekTrials() {
      const paused = await ready.seekTrials();
      seekWhilePlaying = true;
      try {
        const playing = await ready.seekTrials();
        return [
          ...paused.map((trial) => ({ ...trial, playing: false })),
          ...playing.map((trial) => ({ ...trial, playing: true })),
        ];
      } finally {
        seekWhilePlaying = false;
      }
    },
  };
});
