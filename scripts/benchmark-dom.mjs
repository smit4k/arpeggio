// Reuse the original benchmark's pinned browser, fixtures, trial loop, and canvas build.
import assert from "node:assert/strict";
import { readFile, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import os from "node:os";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { parseArgs } from "node:util";

const { values } = parseArgs({ options: {
  check: { type: "boolean" },
  screenshots: { type: "string", default: "target/dom-visual" },
  harness: { type: "string", default: "../lyrics-benchmark/bench" },
  trials: { type: "string", default: "6" },
  out: { type: "string", default: "target/dom-benchmark.json" },
} });
const rounds = Number(values.trials);
assert(Number.isInteger(rounds) && rounds > 0, "--trials must be a positive integer");
const harness = (path) => resolve(values.harness, path);
const load = (path) => import(pathToFileURL(harness(path)));
const [{ protocol, renderers }, { fixtures }, { browserInfo, runTrial }, { chromium }] = await Promise.all([
  load("config.mjs"), load("src/fixtures.mjs"), load("trial.mjs"), load("node_modules/playwright-core/index.mjs"),
]);
const canvasCommit = "34746f38240a3c0c57d5cbbc40cfc49c9f70c426";
const startingCommit = "07658d9038ff1bfce70234da8900cbbcf18dff0a";
assert.equal(renderers.arpeggio.commit, canvasCommit);
const build = JSON.parse(await readFile(harness("dist/build.json"), "utf8"));
const canvasAdapter = harness("dist/arpeggio/arpeggio-lyrics.js");
assert((await readFile(canvasAdapter)).equals(await readFile(harness(`.cache/${canvasCommit}/web/arpeggio-lyrics.js`))),
  "Rebuild the harness's pinned canvas baseline");

const paths = {
  "/harness/adapter.mjs": new URL("./benchmark-dom-adapter.mjs", import.meta.url),
  "/harness/page.mjs": harness("src/page.mjs"),
  "/harness/fixtures.mjs": harness("src/fixtures.mjs"),
  "/base.css": harness("src/base.css"),
  "/canvas/arpeggio-lyrics.js": canvasAdapter,
  "/dom/arpeggio-lyrics.js": new URL("../web/arpeggio-lyrics.js", import.meta.url),
  "/dom/dom-lyrics.js": new URL("../web/dom-lyrics.js", import.meta.url),
};
for (const file of ["arpeggio.js", "arpeggio_bg.wasm"]) {
  paths[`/canvas/pkg/${file}`] = harness(`dist/arpeggio/pkg/${file}`);
  paths[`/dom/pkg/${file}`] = new URL(`../web/pkg/${file}`, import.meta.url);
}
paths["/dom/pkg/InterVariable.woff2"] = new URL("../web/pkg/InterVariable.woff2", import.meta.url);
const mime = { html: "text/html", mjs: "text/javascript", js: "text/javascript",
  css: "text/css", woff2: "font/woff2", wasm: "application/wasm" };
const assets = new Map(await Promise.all(Object.entries(paths).map(async ([path, file]) => [path, await readFile(file)])));
const html = `<!doctype html><html lang="en"><meta charset="utf-8"><title>Arpeggio benchmark</title>
<link rel="stylesheet" href="/base.css"><div id="view"></div><script type="module" src="/harness/adapter.mjs"></script>`;
for (const name of ["canvas", "dom"]) assets.set(`/${name}.html`, html);

const server = createServer((request, response) => {
  const { pathname } = new URL(request.url, "http://localhost");
  const asset = assets.get(pathname);
  if (request.method !== "GET" || !asset) return response.writeHead(404).end();
  response.writeHead(200, { "Content-Type": mime[pathname.split(".").at(-1)], "Cache-Control": "no-store" });
  response.end(asset);
});
await new Promise((ready, reject) => {
  server.once("error", reject);
  server.listen(0, "127.0.0.1", ready);
});
const origin = `http://127.0.0.1:${server.address().port}`;
try {
  const browser = await chromium.launch({ channel: "chromium", chromiumSandbox: true });
  try {
    assert.equal(browser.version(), protocol.chromium, "Unexpected Chromium version");
    if (values.check) {
      const { checkDomBrowser } = await import("../tests/dom-browser.mjs");
      await checkDomBrowser(browser, origin, protocol, values.screenshots);
      console.log("Browser assertions passed");
    } else {
      const result = {
        startedAt: new Date().toISOString(), browser: await browserInfo(browser),
        host: { os: os.version(), arch: os.arch(), cpu: os.cpus()[0]?.model },
        build, startingCommit, canvasCommit, protocol, fixtures, deviceScaleFactors: [1, 2],
        trialsPerCase: rounds, trials: [],
      };
      const cases = [1, 2].flatMap((deviceScaleFactor) => Object.keys(fixtures).flatMap((fixture) =>
        ["canvas", "dom"].map((renderer) => ({ renderer, fixture, deviceScaleFactor }))));
      for (let round = 0; round < rounds; round++) {
        for (let order = 0; order < cases.length; order++) {
          const { deviceScaleFactor, ...scenario } = cases[(order + round) % cases.length];
          console.log(`Round ${round + 1}/${rounds} · ${scenario.renderer} ${scenario.fixture} DPR ${deviceScaleFactor}`);
          const trial = await runTrial(browser, { origin, protocol: { ...protocol, deviceScaleFactor },
            round, order, ...scenario });
          assert.equal(trial.settings.devicePixelRatio, deviceScaleFactor);
          result.trials.push(trial);
          await writeFile(values.out, JSON.stringify(result) + "\n");
        }
      }
    }
  } finally {
    await browser.close();
  }
} finally {
  await new Promise((done) => server.close(done));
}
