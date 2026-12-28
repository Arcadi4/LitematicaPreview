import assert from "node:assert/strict";
import { once } from "node:events";
import { readFile } from "node:fs";
import { createServer } from "node:http";
import { extname, join } from "node:path";
import { chromium } from "playwright";
import { PNG } from "pngjs";

const root = join(import.meta.dirname, "../../target/web");
const types = {
  ".html": "text/html",
  ".ico": "image/x-icon",
  ".js": "text/javascript",
  ".ttf": "font/ttf",
  ".wasm": "application/wasm",
  ".zip": "application/zip",
};

// Send real pack bytes over HTTP. Hold the connection open until the viewer
// has reported progress and accepted input, regardless of runner speed.
let finishViewer;
let pack;
let requests = 0;
const server = createServer((request, response) => {
  const path = new URL(request.url, "http://localhost").pathname;
  const file = path === "/" ? "index.html" : path;
  readFile(join(root, file), (error, bytes) => {
    if (error) return response.writeHead(404).end();
    response.writeHead(200, {
      "Content-Type": types[extname(file)] ?? "application/octet-stream",
      "Content-Length": bytes.length,
    });
    if (!finishViewer && file.endsWith("/viewer_bg.wasm")) {
      const half = Math.ceil(bytes.length / 2);
      finishViewer = () => response.end(bytes.subarray(half));
      return response.write(bytes.subarray(0, half));
    }
    if (!file.endsWith("/pack.zip")) return response.end(bytes);
    requests++;
    const quarter = Math.floor(bytes.length / 4);
    pack = { response, bytes, quarter };
    response.write(bytes.subarray(0, quarter));
  });
});

// Inspect the compositor output, not just the scene state. Exclude controls,
// toasts and the mouse pointer so that they cannot satisfy the motion check.
const clip = { x: 192, y: 240, width: 640, height: 224 };
function different(a, b) {
  let count = 0;
  for (let i = 0; i < b.length; i += 4) {
    if (Math.abs(a[i] - b[i]) + Math.abs(a[i + 1] - b[i + 1]) +
        Math.abs(a[i + 2] - b[i + 2]) > 48) count++;
  }
  return count;
}

async function frame(page, description, previous) {
  const deadline = Date.now() + 20_000;
  do {
    const { data } = PNG.sync.read(await page.screenshot({ clip }));
    // A blank canvas or a smooth sky has no sharp edges. After an orbit or
    // material change at least 2% of the center must also change visibly.
    if (different(data, data.subarray(4)) > 100 &&
        (!previous || different(data, previous) > clip.width * clip.height * 0.02)) {
      console.log(description);
      return data;
    }
  } while (Date.now() < deadline);
  assert.fail(`No rendered frame for: ${description}`);
}

async function smoke(page) {
  const errors = [];
  const fonts = new Map();
  page.on("response", response => {
    const url = response.url();
    if (response.status() >= 400) errors.push(`${response.status()} ${url}`);
    if (url.endsWith(".ttf")) fonts.set(url.slice(url.lastIndexOf("/") + 1), response);
  });
  page.on("pageerror", error => {
    console.error(error);
    errors.push(error.message);
  });
  page.on("console", message => {
    if (message.type() === "error") console.error(message.text());
  });
  page.setDefaultTimeout(90_000);
  // Hold subsequent worker replies until the first chunk is visible and interactive.
  await page.addInitScript(() => {
    const queued = [];
    let held = true;
    window.releaseChunks = () => {
      held = false;
      for (const [worker, data] of queued) worker.dispatchEvent(new MessageEvent("message", { data }));
      queued.length = 0;
    };
    window.Worker = class extends Worker {
      constructor(...args) {
        super(...args);
        let replies = 0;
        this.addEventListener("message", event => {
          // The mesher sends bounds before the first batch; the downloader sends progress arrays.
          if (!held || !(event.data instanceof Uint8Array) || ++replies <= 2) return;
          event.stopImmediatePropagation();
          queued.push([this, event.data]);
        });
      }
    };
  });
  await page.goto(`http://127.0.0.1:${server.address().port}/`, { waitUntil: "commit" });
  await page.getByText("Downloading viewer… 50%").waitFor();
  finishViewer();
  const demo = page.getByRole("button", { name: "Medieval Cottage", exact: true });
  await demo.waitFor();
  await page.locator("#startup").waitFor({ state: "detached" });
  // Rune paints into a fixed canvas. The document root has no layout height.
  const scene = name => page.locator(`html[data-scene="${name}"]`).waitFor({ state: "attached" });
  const toast = page.getByRole("region", { name: "Notifications" })
    .getByRole("status", { name: "Downloading Minecraft textures", exact: true });
  // The worker coalesces progress events, so the last reported byte can
  // precede the end of each chunk the server writes.
  const progressPast = sent => page.waitForFunction(
    limit => Number(document.documentElement.dataset.packBytes) > limit, sent,
  );
  await progressPast(0);
  await toast.waitFor({ state: "attached" });
  assert.equal(requests, 1, "expected textures to download on the home screen");
  // Rune exposes the control's bounds but the canvas receives pointer input.
  await demo.click({ force: true });
  const building = page.getByRole("status", { name: "Building preview…", exact: true });
  await building.waitFor({ state: "attached" });
  const { response, bytes, quarter } = pack;
  const colors = await frame(page, "First chunk visible while meshing");
  response.write(bytes.subarray(quarter, 2 * quarter));
  await progressPast(quarter);

  await page.mouse.move(512, 352);
  await page.mouse.down();
  await page.mouse.move(656, 372, { steps: 8 });
  await page.mouse.up();
  const partial = await frame(page, "Camera responds during meshing", colors);
  assert.equal(await building.count(), 1);
  // Rune's accessibility mirror can retain the previous layout until the next state change.
  const progressY = async () => {
    const { data, width, height } = PNG.sync.read(await page.screenshot());
    for (let y = height - 1; y > height / 2; y--) {
      let blue = 0;
      for (let x = width / 2; x < width; x++) {
        const i = (y * width + x) * 4;
        if (data[i + 2] - data[i] > 100 && ++blue > 100) return y;
      }
    }
    assert.fail("Missing texture download progress bar");
  };
  const stacked = await progressY();
  await page.evaluate(() => window.releaseChunks());
  await scene("colors");
  const rotated = await frame(page, "Remaining chunks fill the rotated view", partial);
  await building.waitFor({ state: "detached" });
  assert.ok(await progressY() > stacked + 40,
    "texture download did not return to the bottom of the notification stack");
  const top = page.getByRole("slider", { name: "Top visible layer" });
  const bottom = page.getByRole("slider", { name: "Bottom visible layer" });
  const high = await top.boundingBox();
  const low = await bottom.boundingBox();
  assert.ok(high.x > page.viewportSize().width * 0.9 && high.x === low.x && high.y < low.y,
    "layer handles should share a vertical track at the right edge");
  await page.mouse.move(high.x + high.width / 2, high.y + high.height / 2);
  await page.mouse.down();
  await page.mouse.move(high.x + high.width / 2, (high.y + low.y) / 2, { steps: 8 });
  await page.mouse.up();
  await frame(page, "Dragging the top handle cuts the schematic", rotated);

  const root = page.locator("html");
  const received = Number(await root.getAttribute("data-pack-bytes"));
  const caption = page.getByText("Classic.schematic", { exact: true });
  const picker = page.locator("#viewer-file");
  await picker.setInputFiles("fixtures/formats/Classic.schematic");
  await caption.waitFor({ state: "attached" });
  const replacement = await frame(page, "Replacement opens in color during download", rotated);
  assert.ok(Number(await root.getAttribute("data-pack-bytes")) >= received,
    "replacing the schematic reset download progress");
  await toast.waitFor({ state: "attached" });

  response.end(bytes.subarray(2 * quarter));
  await scene("textures");
  await frame(page, "Textures replace colored blocks on the current schematic", replacement);
  await toast.waitFor({ state: "detached" });
  assert.equal(await caption.count(), 1, "texturing restored an earlier schematic");
  await page.getByRole("button", { name: "Home", exact: true }).click({ force: true });
  await demo.waitFor();
  await caption.waitFor({ state: "detached" });

  // Rune can request these fonts before or after exposing the Unicode caption.
  const name = "中世纪小屋 by Linvin_.litematic";
  await picker.setInputFiles(`fixtures/demos/${name}`);
  await page.getByText(name, { exact: true }).waitFor({ state: "attached" });
  await scene("textures");
  await Promise.all(["Regular", "Medium", "SemiBold"].map(async weight => {
    const file = `Inter-${weight}.ttf`;
    const font = fonts.get(file) ?? await page.waitForResponse(`**/${file}`);
    assert.ok(font.ok(), `${font.status()} ${font.url()}`);
    assert.equal(await font.finished(), null, `Incomplete font download: ${file}`);
  }));
  assert.equal(requests, 1, "expected a single texture download");
  assert.deepEqual(errors, []);
}

const linux = process.platform === "linux";
const browser = await chromium.launch({
  channel: "chromium",
  headless: !linux,
  args: [
    "--enable-unsafe-webgpu",
    ...(linux ? [
      "--enable-features=Vulkan",
      "--use-angle=vulkan",
      "--use-vulkan=swiftshader",
      "--use-webgpu-adapter=swiftshader",
      "--disable-vulkan-surface",
    ] : []),
  ],
});
try {
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  await smoke(await browser.newPage({ viewport: { width: 1024, height: 704 } }));
} finally {
  server.close();
  server.closeAllConnections();
  await browser.close();
}
