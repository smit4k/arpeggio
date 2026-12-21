import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";

export async function checkDomBrowser(browser, origin, protocol, screenshots) {
  await mkdir(screenshots, { recursive: true });
  for (const deviceScaleFactor of [1, 2]) {
    for (const backend of ["canvas", "dom"]) {
      const context = await browser.newContext({ viewport: protocol.viewport, deviceScaleFactor });
      try {
        const page = await context.newPage();
        const errors = [];
        page.on("pageerror", (error) => errors.push(error.message));
        await page.goto(`${origin}/${backend}.html?fixture=stress`);
        assert(await page.evaluate(async () => !!await window.ready));
        const view = page.locator("arpeggio-lyrics");
        const shot = (phase) => page.screenshot({ path: join(screenshots, `${backend}-dpr${deviceScaleFactor}-${phase}.png`) });
        await shot("rest");
        // Step through a cue change in the regular clock loop and capture the transition.
        await view.evaluate((element) => { element.playing = true; });
        await page.evaluate(async () => (await window.ready).playback(340));
        await shot("motion");
        await page.evaluate(() => { document.documentElement.style.zoom = "1.35"; });
        await page.evaluate(() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))));
        await shot("zoom");
        await view.evaluate((element) => { element.playing = false; });
        if (backend === "dom" && deviceScaleFactor === 2) await checkBehavior(page, view);
        if (backend === "dom") await checkMotion(page, view);
        assert.deepEqual(errors, []);
      } finally {
        await context.close();
      }
    }
  }
}

async function checkMotion(page, view) {
  await page.emulateMedia({ reducedMotion: "no-preference" });
  await page.setViewportSize({ width: 300, height: 520 });
  await view.evaluate((element) => {
    element.style.cssText = "--arpeggio-font-size: 32px;";
    element.layout = "scroll";
    element.theme = { long_word_threshold_ms: 300, scroll_duration_ms: 320 };
    element.lyrics = [
      { text: "Counterilluminationelectroencephalographically", startMs: 1_000, syllables: [
        { byteStart: 0, offsetMs: 0 },
      ] },
      { text: "Fast cue", startMs: 1_800 },
      { text: "Next cue", startMs: 1_890 },
      { text: "Final cue", startMs: 2_040 },
    ];
    element.currentTime = 1.4;
  });
  const run = view.locator('[aria-current] [part="syllable"]').filter({ hasText: "Counterillumination" });
  const atTime = (time, position) => view.evaluate(async (element, { time, position }) => {
    element.currentTime = time;
    for (let i = 0; i < 60; i++) {
      await new Promise(requestAnimationFrame);
      const run = element.shadowRoot.querySelector('[aria-current] [part="syllable"]');
      if (run && (position === "empty" ? run.dataset.fill === "empty" : run.style.backgroundPositionX === position)) {
        const style = getComputedStyle(run);
        const offset = new DOMMatrix(getComputedStyle(run.closest(".dom-line")).transform).m42;
        return [style.backgroundImage, style.color, offset, style.textShadow, run.getClientRects().length];
      }
    }
    throw new Error(`Timed run did not reach ${position}`);
  }, { time, position });
  await run.waitFor();
  const midway = await atTime(1.4, "50%");
  assert.match(midway[0], /linear-gradient/);
  assert(midway[2] < 0);
  assert.notEqual(midway[3], "none");
  assert(midway[4] > 1);
  const later = await atTime(1.424, "47%");
  assert(later[2] < midway[2] && midway[2] - later[2] < 0.125);
  assert.equal((await atTime(1, "empty"))[0], "none");
  assert.deepEqual(await atTime(1.4, "50%"), midway);
  await atTime(1.76, "5%");

  const samples = await view.evaluate(async (element) => {
    const root = element.shadowRoot;
    const track = root.querySelector(".dom-track");
    const outgoing = root.querySelector('[data-cue="0"] .dom-run');
    const position = () => new DOMMatrix(getComputedStyle(track).transform).m42;
    const startPosition = position();
    const samples = [];
    element.playing = true;
    let start;
    do {
      const now = await new Promise(requestAnimationFrame);
      start ??= now;
      samples.push({
        cue: element.renderer.activeCue, position: position(),
        lift: new DOMMatrix(getComputedStyle(outgoing.closest(".dom-line")).transform).m42,
        scale: new DOMMatrix(getComputedStyle(outgoing.closest(".dom-cue")).transform).a,
      });
      element.currentTime = 1.76 + (now - start) / 1_000;
    } while (element.currentTime < 2.42);
    element.playing = false;
    return { samples, startPosition };
  });
  const afterHandoff = samples.samples.find((sample) => sample.cue === 1);
  assert(afterHandoff.lift < 0 && afterHandoff.scale > 0.97);
  assert(Math.abs(afterHandoff.position - samples.startPosition) < 2);
  assert.equal(samples.samples.at(-1).lift, 0);
  assert.equal(samples.samples.at(-1).scale, 0.97);
  assert.deepEqual(await atTime(1.4, "50%"), midway);

  await view.evaluate((element) => {
    element.style.cssText = "--arpeggio-font-size: 32px; background: black;";
    element.layout = "stage";
    element.theme = {
      active_color: "#ffffff", inactive_color: "#ffffff", syllable_lift_px: 7.2, syllable_lift_easing: "linear",
    };
    element.lyrics = [{ text: "Moon stars", startMs: 0, endMs: 2_000, syllables: [
      { byteStart: 0, offsetMs: 0 }, { byteStart: 5, offsetMs: 1_000 },
    ] }];
  });
  const paintAt = async (seconds) => {
    await view.evaluate((element, time) => { element.currentTime = time; }, seconds);
    await page.waitForFunction((progress) => {
      const run = document.querySelector("arpeggio-lyrics").shadowRoot.querySelector("[data-stage] .dom-run");
      return Math.abs(run?.getAnimations()[0]?.currentTime - progress) < 1e-6;
    }, seconds);
    return view.screenshot();
  };
  const first = await paintAt(.128);
  assert.notDeepEqual(await paintAt(.152), first, "A fractional lift should change the rendered pixels");
  assert.deepEqual(await paintAt(.128), first, "Seeking backward should restore the same fractional position");
}

async function checkBehavior(page, view) {
  const waitForCue = (active) => page.waitForFunction((index) =>
    document.querySelector("arpeggio-lyrics").renderer?.activeCue === index, active);
  const setTime = (time) => view.evaluate((element, value) => { element.currentTime = value; }, time);
  const mounted = view.locator("[data-cue]");
  const current = view.locator('[aria-current="true"]');
  assert.equal(await view.locator("canvas").count(), 0);
  assert(await mounted.count() < 50);
  await current.focus();
  await setTime(250);
  await waitForCue(277);
  assert(await mounted.count() < 50);
  assert.equal(await view.evaluate((element) => element.shadowRoot.activeElement.getAttribute("part")), "viewport");
  assert(await view.evaluate((element) => element.renderer.visibleCueBounds().some((cue) => cue.cue === 277)));

  await view.evaluate((element) => {
    const text = "hello שלום 世界";
    element.style.cssText = "--arpeggio-font-size: 38px; --arpeggio-font-family: monospace; --arpeggio-line-spacing: 1.8;";
    element.lyrics = [
      { text, startMs: 1_000, endMs: 2_100, syllables: [
        { byteStart: 0, offsetMs: 0 }, { byteStart: 6, offsetMs: 400 }, { byteStart: 15, offsetMs: 700 },
      ] },
      { text: "A translation", startMs: 1_000, endMs: 2_100 },
      { text: "", startMs: 2_250 },
      { text: "Last stage cue", startMs: 3_000 },
    ];
    element.currentTime = 1.2;
    element.layout = "stage";
    element.lastStageBox = undefined;
    element.addEventListener("arpeggio:stage-layout", ({ detail }) => { element.lastStageBox = detail.box; });
    element.addEventListener("arpeggio:line-click", ({ detail }) => { element.lastSeek = detail.timeS; });
  });
  await page.waitForFunction(() =>
    document.querySelector("arpeggio-lyrics").shadowRoot.querySelector('[data-stage] [aria-current]'));
  assert.equal(await current.getAttribute("aria-label"), "hello שלום 世界 / A translation");
  const runs = current.locator('[part="syllable"]');
  assert.deepEqual(await runs.allTextContents(), ["hello ", "שלום ", "世界"]);
  assert.equal(await runs.nth(0).evaluate((run) => run.style.backgroundPositionX), "50%");
  assert.equal(await runs.nth(1).evaluate((run) => getComputedStyle(run).getPropertyValue("--direction").trim()), "to left");
  await setTime(1.55);
  await page.waitForFunction(() =>
    document.querySelector("arpeggio-lyrics").shadowRoot.querySelectorAll('[part="syllable"]')[1]
      ?.style.backgroundPositionX === "50%");

  const stageBox = await view.evaluate((element) => element.renderer.stageBox);
  assert(stageBox.width > 0 && stageBox.height > 0);
  assert.deepEqual(await view.evaluate((element) => element.lastStageBox), stageBox);
  await page.setViewportSize({ width: 235, height: 520 });
  await page.waitForFunction((oldWidth) => {
    const { stageBox } = document.querySelector("arpeggio-lyrics").renderer;
    return stageBox && stageBox.width < oldWidth;
  }, stageBox.width);
  assert((await view.evaluate((element) => element.renderer.stageBox)).height > stageBox.height);
  await view.evaluate((element) => {
    element.style.setProperty("--arpeggio-font-size", "20px");
    element.style.setProperty("--arpeggio-highlight-color", "lime");
  });
  await page.waitForFunction(() => {
    const run = document.querySelector("arpeggio-lyrics").shadowRoot.querySelector('[part="syllable"]');
    const css = getComputedStyle(run);
    return css.fontSize === "20px" && css.fontFamily === "monospace" && css.color === "rgb(0, 255, 0)";
  });

  await current.focus();
  await setTime(2.1);
  await waitForCue(null);
  assert.equal(await mounted.count(), 0);
  assert.equal(await view.evaluate((element) => element.renderer.stageBox), null);
  assert.equal(await view.evaluate((element) => element.shadowRoot.activeElement.getAttribute("part")), "viewport");
  await setTime(3);
  await waitForCue(2);
  await setTime(5);
  await waitForCue(null);
  await setTime(1);
  await waitForCue(0);
  assert.equal(await view.locator('[role="status"]').textContent(), "hello שלום 世界 / A translation");
  await setTime(1.55);
  await current.press("Enter");
  assert.deepEqual(await view.evaluate((element) => [element.currentTime, element.lastSeek]), [1, 1]);
  await setTime(1.55);
  await current.click();
  assert.deepEqual(await view.evaluate((element) => [element.currentTime, element.lastSeek]), [1, 1]);

  await page.emulateMedia({ reducedMotion: "reduce" });
  await setTime(1.55);
  await page.waitForFunction(() => {
    const runs = [...document.querySelector("arpeggio-lyrics").shadowRoot.querySelectorAll('[part="syllable"]')];
    return runs.length && runs.every((run) => !run.hasAttribute("data-lift"));
  });

  await view.evaluate(async (element) => {
    const audio = document.createElement("audio");
    const samples = 8_000 * 6;
    const wav = new Uint8Array(44 + samples).fill(128);
    const header = new DataView(wav.buffer);
    for (const [offset, value] of [[0, "RIFF"], [8, "WAVEfmt "], [36, "data"]]) {
      wav.set(new TextEncoder().encode(value), offset);
    }
    for (const [offset, value] of [[4, 36 + samples], [16, 16], [24, 8_000], [28, 8_000], [40, samples]]) {
      header.setUint32(offset, value, true);
    }
    for (const [offset, value] of [[20, 1], [22, 1], [32, 1], [34, 8]]) header.setUint16(offset, value, true);
    audio.src = URL.createObjectURL(new Blob([wav], { type: "audio/wav" }));
    document.body.append(audio);
    element.source = audio;
    await new Promise((done) => audio.addEventListener("loadedmetadata", done, { once: true }));
    audio.currentTime = 3.5;
  });
  await waitForCue(2);
  await view.evaluate((element) => { element.mediaElement.currentTime = 1.3; });
  await waitForCue(0);
  await view.evaluate((element) => {
    const play = document.createElement("button");
    play.id = "media-play";
    play.style.cssText = "position: fixed; top: 0; left: 0; z-index: 10";
    play.textContent = "Play audio";
    play.onclick = async () => {
      await element.mediaElement.play();
      play.dataset.started = "";
    };
    document.body.append(play);
  });
  await page.locator("#media-play").click();
  await page.locator("#media-play[data-started]").waitFor();
  await view.evaluate((element) => { element.mediaElement.currentTime = 3.5; });
  await waitForCue(2);
  await view.evaluate((element) => {
    element.mediaElement.pause();
    element.source = null;
    element.lyrics = [{ text: "Untimed words" }, { text: "Second line" }];
  });
  await waitForCue(null);
  assert.equal(await mounted.count(), 0);
  await view.evaluate((element) => {
    element.layout = "scroll";
    element.theme = { passive_scroll_seconds_per_line: 1 };
    element.currentTime = 0;
  });
  await view.getByText("Untimed words").waitFor({ state: "visible" });
  assert.equal(await view.locator("button").count(), 0);
  const track = view.locator('[part="track"]');
  const atStart = await track.evaluate((el) => el.style.transform);
  await setTime(0.6);
  await page.evaluate(() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))));
  assert.equal(await track.evaluate((el) => el.style.transform), atStart);
  await setTime(1);
  await page.waitForFunction((start) => document.querySelector("arpeggio-lyrics").shadowRoot
    .querySelector('[part="track"]').style.transform !== start, atStart);
  await view.evaluate((element) => { element.backend = "canvas"; });
  await view.locator("canvas").waitFor({ state: "visible" });
  await view.evaluate((element) => { element.backend = "dom"; });
  await view.locator("canvas").waitFor({ state: "detached" });
  await view.getByText("Untimed words").waitFor({ state: "visible" });
}
