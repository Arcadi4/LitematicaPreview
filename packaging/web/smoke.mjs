import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { once } from "node:events";
import { readFile } from "node:fs";
import { copyFile, mkdir, mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { createServer } from "node:http";
import { extname, join } from "node:path";
import { buffer } from "node:stream/consumers";
import { chromium } from "playwright";
import { PNG } from "pngjs";
import { shaderPack } from "./shader-fixture.mjs";

const root = join(import.meta.dirname, "../../target/web");
const types = {
  ".html": "text/html",
  ".ico": "image/x-icon",
  ".js": "text/javascript",
  ".ttf": "font/ttf",
  ".wasm": "application/wasm",
  ".zip": "application/zip",
};

const cottage = "中世纪小屋 by Linvin_.litematic";
const classic = "Classic.schematic";
const url = () => `http://127.0.0.1:${server.address().port}/`;

let finishViewer;
let pack;
let packMode = "progress";
let requests = 0;
let viewerRequests = 0;
const compilerRequests = [];
const server = createServer((request, response) => {
  const path = new URL(request.url, "http://localhost").pathname;
  const file = path === "/" ? "index.html" : path;
  const isPack = file.endsWith("/pack.zip");
  if (file.endsWith("/viewer_bg.wasm")) viewerRequests++;
  if (/\/(?:shader-worker\.js|glslang\.(?:js|wasm))$/.test(file)) compilerRequests.push(file);
  // Count real worker fetches even when Chromium would reuse the HTTP cache.
  if (file.endsWith(".wasm")) response.setHeader("Cache-Control", "no-store");
  if (isPack) {
    requests++;
    if (packMode === "error") return response.writeHead(503).end();
  }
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
    if (!isPack || packMode === "complete") return response.end(bytes);
    const quarter = Math.floor(bytes.length / 4);
    response.write(bytes.subarray(0, quarter));
    if (packMode === "stall") return;

    // Slow software rendering must not trip the real download inactivity timer.
    let sent = quarter;
    const send = end => {
      response.write(bytes.subarray(sent, end));
      sent = end;
    };
    const keepAlive = setInterval(() => send(sent + 1), 5000);
    response.once("close", () => clearInterval(keepAlive));
    pack = {
      quarter,
      advance: () => send(2 * quarter),
      finish: () => {
        clearInterval(keepAlive);
        response.end(bytes.subarray(sent));
      },
    };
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

const renderTimeout = 90_000;
async function frame(page, description, previous, { region = clip, matches } = {}) {
  const deadline = Date.now() + renderTimeout;
  do {
    const { data } = PNG.sync.read(await page.screenshot({ clip: region }));
    // A blank canvas or a smooth sky has no sharp edges. After an orbit or
    // material change at least 2% of the center must also change visibly.
    if (different(data, data.subarray(4)) > 100 &&
        (!previous || different(data, previous) > region.width * region.height * 0.02) &&
        (!matches || matches(data))) {
      console.log(description);
      return data;
    }
  } while (Date.now() < deadline);
  assert.fail(`No rendered frame for: ${description}`);
}

function monitor(page) {
  const errors = [];
  const fonts = new Map();
  page.on("response", response => {
    const url = response.url();
    if (packMode === "error" && url.endsWith("/pack.zip") && response.status() === 503) return;
    if (response.status() >= 400) errors.push(`${response.status()} ${url}`);
    if (url.endsWith(".ttf")) fonts.set(url.slice(url.lastIndexOf("/") + 1), response);
  });
  page.on("pageerror", error => {
    console.error(error);
    errors.push(error.message);
  });
  page.on("console", message => {
    if (message.type() === "error") console.error(message.text());
    if (/GPUValidationError|GPUOutOfMemoryError|GPUDevice.*lost/i.test(message.text())) {
      errors.push(message.text());
    }
  });
  page.setDefaultTimeout(renderTimeout);
  return { errors, fonts };
}

// Rune paints into a fixed canvas. The document root has no layout height.
const scene = (page, name) =>
  page.locator(`html[data-scene="${name}"]`).waitFor({ state: "attached" });
const button = (page, name) => page.getByRole("button", { name, exact: true });
const alert = page => page.getByRole("alert", { name: /./ });
async function startViewer(page, halfway) {
  finishViewer = undefined;
  await page.goto(url(), { waitUntil: "commit" });
  await page.getByText(halfway).waitFor();
  await page.locator("#startup canvas").waitFor();
  finishViewer();
  await page.locator("#startup").waitFor({ state: "detached" });
}

async function fileChooser(page, trigger) {
  const [chooser] = await Promise.all([page.waitForEvent("filechooser"), trigger.click({ force: true })]);
  return chooser;
}

async function failedReplacement(page) {
  const picker = page.locator("#viewer-file");
  const caption = page.getByText(classic, { exact: true });
  await picker.setInputFiles({
    name: "broken.litematic",
    mimeType: "application/octet-stream",
    buffer: Buffer.from("not a schematic"),
  });
  await alert(page).waitFor({ state: "attached" });
  assert.equal(await button(page, "Retry").count(), 0, "invalid data cannot be retried");
  assert.equal(await caption.count(), 1, "failed replacement displaced the current file");
  await button(page, "Close").click({ force: true });
  await alert(page).waitFor({ state: "detached" });

  await page.evaluate(() => window.holdChunks());
  const viewer = page.locator('[role="document"]');
  const textures = button(viewer, "Textures");
  await textures.click({ force: true });
  const chooser = await fileChooser(page, viewer.getByRole("menuitem", { name: "Open texture pack…" }));
  await chooser.setFiles("assets/pack.zip");
  const applying = page.getByRole("status", { name: "Applying textures…", exact: true });
  await applying.waitFor({ state: "attached" });
  await page.waitForFunction(() => window.chunkHeld() || document.querySelector('[role="alert"][aria-label]'));
  await page.evaluate(() => window.releaseChunks());
  await applying.waitFor({ state: "detached" });
  assert.equal(await alert(page).count(), 0, "changing packs retried the broken schematic");
  assert.equal(await caption.count(), 1, "changing packs restored the wrong document");
  await frame(page, "Texture pack applied to the surviving schematic");
  await textures.click({ force: true });
  const remove = viewer.getByRole("menuitem", { name: "Remove texture pack" });
  await page.evaluate(() => window.holdChunks());
  await remove.click({ force: true });
  await remove.waitFor({ state: "detached" });
  await applying.waitFor({ state: "attached" });
  await page.waitForFunction(() => window.chunkHeld());
  await page.evaluate(() => window.releaseChunks());
  await applying.waitFor({ state: "detached" });
  assert.equal(await alert(page).count(), 0, "removing the texture pack failed");
  await textures.click({ force: true });
  await viewer.getByRole("menuitem", { name: "Open texture pack…" }).waitFor();
  assert.equal(await remove.count(), 0, "removed pack still selected");
  await page.keyboard.press("Escape");
  await viewer.getByRole("menu").waitFor({ state: "detached" });
}

async function failedStream(page, previous) {
  const save = button(page, "Save PNG");
  const picker = page.locator("#viewer-file");
  await page.evaluate(() => window.holdChunks(2));
  await picker.setInputFiles(`fixtures/formats/${classic}`);
  await page.getByText(classic, { exact: true }).waitFor({ state: "attached" });
  await page.waitForFunction(() => window.chunkHeld());
  const partial = await frame(page, "Candidate visible before mesh failure", previous);
  assert.ok(await save.isDisabled(), "partial geometry must not be exportable");
  await button(page, "Textures").click({ force: true });
  await page.getByRole("menu", { name: "Textures" }).waitFor();
  await page.evaluate(() => window.failChunks("model"));
  await alert(page).waitFor({ state: "attached" });
  await page.getByRole("menu", { name: "Textures" }).waitFor({ state: "detached" });
  if (previous) {
    const restored = await frame(page, "Restored the rotated and cut schematic", partial);
    assert.ok(different(restored, previous) < 100, "the previous camera or cut changed");
    assert.ok(await save.isEnabled());
    const download = page.waitForEvent("download");
    await save.click({ force: true });
    assert.equal((await download).suggestedFilename(), "Medieval Cottage.png");
  } else {
    await button(page, "Medieval Cottage").waitFor();
    assert.equal(await save.count(), 0, "failed first document was retained");
  }
  await button(page, "Close").click({ force: true });
  await alert(page).waitFor({ state: "detached" });
}

async function retryReplacement(page) {
  await page.evaluate(() => window.holdChunks());
  const chooser = await fileChooser(page, button(page, "Open File…"));
  await chooser.setFiles(`fixtures/demos/${cottage}`);
  await page.waitForFunction(() => window.chunkHeld());
  await page.evaluate(() => window.failChunks("worker"));
  await button(page, "Retry").waitFor();
  assert.equal(await page.getByText(classic, { exact: true }).count(), 1);
  await button(page, "Retry").click({ force: true });
  await page.getByText(cottage, { exact: true }).waitFor({ state: "attached" });
  await button(page, "Save PNG").and(page.locator(':not([aria-disabled="true"])')).waitFor();
  assert.equal(await alert(page).count(), 0);
}

async function spectator(page) {
  const hint = page.getByText(/Drag to look/);
  // Refuse capture throughout the gesture, including any lock on entry.
  await page.evaluate(() => {
    HTMLCanvasElement.prototype.requestPointerLock = async () => {
      window.refusedCapture = true;
      throw new DOMException("Pointer lock denied", "NotAllowedError");
    };
  });
  await button(page, "Spectator mode").click({ force: true });
  await hint.waitFor({ state: "attached" });
  await page.bringToFront();
  const before = await frame(page, "Spectator view before dragging");
  await page.mouse.move(512, 352);
  await page.mouse.down();
  await page.mouse.move(592, 352, { steps: 8 });
  await page.mouse.up();
  assert.ok(await page.evaluate(() => !document.pointerLockElement && window.refusedCapture),
    "expected the canvas to request pointer lock and be refused");
  await frame(page, "Dragging turns the spectator camera without pointer lock", before);

  await page.evaluate(() => {
    delete HTMLCanvasElement.prototype.requestPointerLock;
    document.addEventListener("pointerlockerror", () => { window.lockDenied = true; }, { once: true });
  });
  await page.mouse.click(512, 352);
  await page.waitForFunction(() => document.pointerLockElement || window.lockDenied);
  if (await page.evaluate(() => document.pointerLockElement instanceof HTMLCanvasElement)) {
    await page.getByText(/Esc to release/).waitFor({ state: "attached" });
    await page.evaluate(() => document.exitPointerLock());
    await page.waitForFunction(() => !document.pointerLockElement);
    await hint.waitFor({ state: "attached" });
  } else {
    assert.ok(!linux && await page.evaluate(() => window.lockDenied),
      "spectator did not capture the canvas");
    console.log("Headless Chromium denied pointer lock");
  }
  await button(page, "Leave spectator").click({ force: true });
  await button(page, "Home").waitFor();
}

function greenShader(data) {
  let green = 0;
  for (let i = 0; i < data.length; i += 4) {
    if (data[i] < 35 && data[i + 1] > 90 && data[i + 2] < 35) green++;
  }
  return green > data.length / 4 * 0.05;
}

async function recommendedShader(page, viewer, trigger) {
  const headers = { "Access-Control-Allow-Origin": "*" };
  const { buffer } = shaderPack("green.zip", "vec3(0.0, 1.0, 0.0)");
  const url = "https://cdn.modrinth.com/data/HVnmMxH1/versions/test/green.zip";
  const hashes = { sha512: createHash("sha512").update(buffer).digest("hex") };
  let corrupt = true;
  await page.route("https://api.modrinth.com/v2/projects?*", route => route.fulfill({ headers, json: [] }));
  await page.route("https://api.modrinth.com/v2/project/HVnmMxH1/version?*", route => route.fulfill({
    headers,
    json: [{ version_number: "1", version_type: "release", files: [{ url, primary: true, hashes }] }],
  }));
  await page.route(url, route => route.fulfill({ headers, body: corrupt ? buffer.subarray(1) : buffer }));
  await trigger.click({ force: true });
  await viewer.getByRole("menuitem", { name: "Recommended" }).click({ force: true });
  await button(viewer, "Download Complementary Reimagined").click({ force: true });
  await page.getByRole("alert", { name: /does not match the hash/ }).waitFor({ state: "attached" });
  assert.deepEqual(compilerRequests, [], "unverified download reached the shader compiler");
  corrupt = false;
  await button(page, "Retry download").click({ force: true });
  await frame(page, "Retry verified the archive and applied the recommended shader", undefined, {
    matches: greenShader,
  });
}

async function savedShader(page) {
  const { errors } = monitor(page);
  const before = requests;
  packMode = "complete";
  const downloads = [];
  await page.route("https://*.modrinth.com/**", route => {
    const url = new URL(route.request().url());
    if (url.pathname !== "/v2/projects") downloads.push(url.href);
    return route.abort();
  });
  await page.goto(url());
  await page.locator("#startup").waitFor({ state: "detached" });
  await page.locator("#viewer-file").setInputFiles(`fixtures/demos/${cottage}`);
  await scene(page, "textures");
  const viewer = page.locator('[role="document"]');
  await button(viewer, "Shaders").click({ force: true });
  await viewer.getByRole("menuitem", { name: "Recommended" }).click({ force: true });
  await button(viewer, "Use Complementary Reimagined").click({ force: true });
  const shaded = await frame(page, "Saved shader works in a new tab without Modrinth", undefined, {
    matches: greenShader,
  });
  await button(viewer, "Home").click({ force: true });
  const home = viewer.getByRole("heading", { name: "Litematica Preview" });
  await home.waitFor();
  await frame(page, "Home replaced the saved shader", shaded);
  await button(viewer, "Shaders").click({ force: true });
  await viewer.getByRole("menuitem", { name: "Recommended" }).click({ force: true });
  const remove = button(viewer, "Remove Complementary Reimagined");
  await remove.click({ force: true });
  const confirm = button(viewer, "Remove");
  await confirm.waitFor();
  await page.keyboard.press("Escape");
  await confirm.waitFor({ state: "detached" });
  await remove.click({ force: true });
  await confirm.click({ force: true });
  await button(viewer, "Download Complementary Reimagined").waitFor();
  await page.keyboard.press("Escape");
  await home.waitFor();
  console.log("Removed a saved shader from Home after cancelling once");
  assert.deepEqual(downloads, []);
  assert.deepEqual(errors, []);
  assert.equal(requests - before, 1, "expected only the startup texture download");
}

async function adaptiveResolution(page, viewer, choose, tinted) {
  // Constrain the viewer budget, not the GPU. The auxiliary buffer alone
  // exceeds the small-device budget at full size.
  await page.evaluate(() => {
    Object.defineProperty(navigator, "deviceMemory", { value: 2 });
  });
  const original = page.viewportSize();
  const save = async () => {
    const enabled = viewer.getByRole("button", { name: "Save PNG", disabled: false });
    // SwiftShader must finish every settling frame before capture is enabled.
    await enabled.waitFor({ timeout: linux ? 300_000 : undefined });
    const [download] = await Promise.all([
      page.waitForEvent("download"), enabled.click({ force: true }),
    ]);
    const { width, height, data } = PNG.sync.read(await buffer(await download.createReadStream()));
    // The browser starts the download before Rune processes capture completion.
    await enabled.waitFor();
    assert.ok(tinted.matches(data), "PNG lost the shader");
    return { width, height };
  };
  const warning = viewer.getByRole("status", { name: /Shader resolution reduced/ });
  const chooser = await choose();
  await chooser.setFiles(shaderPack("adaptive.zip", "vec3(1.0, 0.0, 1.0)", { auxiliarySize: "7.0 7.0" }));
  await warning.or(alert(page)).first().waitFor({ state: "attached" });
  if (await alert(page).count()) assert.fail(await alert(page).ariaSnapshot());
  await frame(page, "Shader stayed active above the native resolution budget", undefined, tinted);
  const scaled = await save();
  assert.ok(scaled.width < original.width && scaled.height < original.height);
  assert.ok(Math.abs(scaled.width * original.height / original.width - scaled.height) <= 1);
  await warning.waitFor({ state: "attached" });
  const interrupted = await warning.evaluateHandle(() => {
    let lost = false;
    const observer = new MutationObserver(() => {
      if (!document.querySelector('[role="status"][aria-label*="Shader resolution reduced"]')) lost = true;
    });
    observer.observe(document.body, { childList: true, subtree: true });
    return () => {
      observer.disconnect();
      return lost;
    };
  });
  const top = page.getByRole("slider", { name: "Top visible layer" });
  const high = await top.boundingBox();
  const x = high.x + high.width / 2;
  const y = high.y + high.height / 2;
  const originalLayer = await top.getAttribute("aria-valuenow");
  await page.mouse.move(x, y);
  await page.mouse.down();
  await page.mouse.move(x, y + 90, { steps: 8 });
  await top.and(page.locator(`[aria-valuenow]:not([aria-valuenow="${originalLayer}"])`))
    .first().waitFor({ state: "attached" });
  await page.mouse.move(x, y, { steps: 8 });
  await page.mouse.up();
  const shrink = async size => {
    await page.setViewportSize(size);
    await page.waitForFunction(() => {
      const last = document.querySelector('[role="document"] [aria-label="Export image"]');
      return last && last.getBoundingClientRect().right <= innerWidth;
    });
  };
  await shrink({ width: 1000, height: 700 });
  await frame(page, "Reduced shader survived a layer drag and resize", undefined, tinted);
  assert.equal(await interrupted.evaluate(stop => stop()), false, "resolution toast disappeared");
  await interrupted.dispose();
  await warning.getByRole("button", { name: "Close" }).click({ force: true });
  await warning.waitFor({ state: "detached" });
  // Even a quarter-size viewport now exceeds the shader budget.
  await page.setViewportSize({ width: 3584, height: 3200 });
  await alert(page).waitFor({ state: "attached" });
  assert.match(await alert(page).ariaSnapshot(), /GPU memory|maxTextureDimension2D/);
  await shrink(original);
  await alert(page).waitFor({ state: "detached" });
  await button(viewer, "Shaders").and(page.locator('[aria-pressed="true"]')).waitFor();
  await frame(page, "Reduced shader recovered after size fallback", undefined, tinted);
  assert.equal(await warning.count(), 0, "fallback reset the dismissed resolution warning");
  assert.deepEqual(await save(), scaled);
  const small = { width: 480, height: 330 };
  // Rune lays out the toolbar before the resized frame invalidates capture.
  await shrink(small);
  await viewer.getByRole("button", { name: "Save PNG", disabled: true }).waitFor();
  assert.deepEqual(await save(), small, "shader did not return to native resolution");
  await page.setViewportSize(original);
  await warning.waitFor({ state: "attached" });
  const fixed = await choose();
  await fixed.setFiles(shaderPack("fixed.zip", "vec3(0.0, 1.0, 0.0)", { auxiliarySize: "8192 8192" }));
  await alert(page).waitFor({ state: "attached" });
  assert.match(await alert(page).ariaSnapshot(), /GPU memory|maxTextureDimension2D/);
  await button(page, "Close").click({ force: true });
  assert.deepEqual(await save(), scaled, "fixed pack failure lost the scaled shader");
  await warning.waitFor({ state: "attached" });
  await button(page, "Close").click({ force: true });
  console.log("Adaptive PNG size, toast dismissal and native resolution recovery");
}

async function shaderOptions(page, viewer, trigger, tinted) {
  const name = "Shader settings and diagnostics";
  const dialog = viewer.getByRole("dialog", { name });
  const green = checked => dialog.getByRole("switch", { name: "GREEN", checked });
  const open = async () => {
    await trigger.click({ force: true });
    await viewer.getByRole("menuitem", { name }).click({ force: true });
  };
  // Wait for the edit inside the still-open dialog, then uncover the preview.
  const close = async checked => {
    await green(checked).waitFor();
    await page.keyboard.press("Escape");
    await dialog.waitFor({ state: "detached" });
  };

  await open();
  await green(false).click({ force: true });
  await close(true);
  await frame(page, "Enabling GREEN turned the cottage green", undefined, { matches: greenShader });

  await open();
  await dialog.getByRole("combobox", { name: "Profile" }).click({ force: true });
  const profiles = viewer.getByRole("listbox");
  const selected = profiles.getByRole("option", { name: "Green", selected: true });
  await selected.waitFor();
  await page.keyboard.press("End");
  assert.ok(await selected.isVisible(), "keyboard navigation committed a shader profile before Enter");
  await page.keyboard.press("Enter");
  await profiles.waitFor({ state: "detached" });
  await close(false);
  await frame(page, "Choosing Original by keyboard restored magenta", undefined, tinted);
}

async function shaders(page) {
  const viewer = page.locator('[role="document"]');
  const trigger = button(viewer, "Shaders");
  const active = trigger.and(page.locator('[aria-pressed="true"]'));
  const choose = async () => {
    await trigger.click({ force: true });
    return fileChooser(page, viewer.getByRole("menuitem", { name: "Open shader pack…" }));
  };
  const magenta = data => {
    let count = 0;
    for (let i = 0; i < data.length; i += 4) {
      if (data[i] > 90 && data[i + 1] < 35 && data[i + 2] > 90) count++;
    }
    return count / (data.length / 4);
  };
  const tinted = { matches: data => magenta(data) > 0.05 };
  const normal = { matches: data => magenta(data) < 0.005 };
  await scene(page, "textures");
  const before = await frame(page, "Textured cottage before shaders", undefined, normal);
  assert.deepEqual(compilerRequests, [], "compiler fetched before selecting a shader pack");
  await recommendedShader(page, viewer, trigger);
  const first = await choose();
  await first.setFiles(shaderPack("magenta.zip", "vec3(1.0, 0.0, 1.0)", { greenSwitch: true }));
  await active.or(alert(page)).first().waitFor({ state: "attached" });
  if (await alert(page).count()) assert.fail(await alert(page).ariaSnapshot());
  await frame(page, "Shader turned the cottage magenta", before, tinted);
  await shaderOptions(page, viewer, trigger, tinted);
  await adaptiveResolution(page, viewer, choose, tinted);
  const shaded = await frame(page, "Scaled shader survived a fixed-size pack failure", undefined, tinted);

  // A failed pack retires its worker. Exercise recovery on the same compiler
  // instance, as required when a pack still has more stages to translate.
  const worker = page.workers().find(worker => worker.url().endsWith("/shader-worker.js"));
  assert.ok(worker, "expected the active shader worker");
  await assert.rejects(
    worker.evaluate(() => globalThis.lpCompile(1, "#version 450\nvoid main() { float x = ; }")),
    /syntax error/i,
  );
  const magic = await worker.evaluate(() =>
    globalThis.lpCompile(2, "#version 450\nlayout(local_size_x = 1) in;\nvoid main() {}")[0]);
  assert.equal(magic, 0x07230203, "expected SPIR-V after a shader syntax error");

  const replacement = await choose();
  await replacement.setFiles(shaderPack("broken.zip", "unknownPigment"));
  await alert(page).waitFor({ state: "attached" });
  assert.match(await alert(page).ariaSnapshot(), /gbuffers_terrain.*unknownPigment/i);
  await button(page, "Close").click({ force: true });
  await alert(page).waitFor({ state: "detached" });
  await page.mouse.move(512, 352);
  await page.mouse.down();
  await page.mouse.move(656, 372, { steps: 8 });
  await page.mouse.up();
  const rotated = await frame(page, "Orbit retained the shader after a compile error", shaded, tinted);

  await trigger.click({ force: true });
  await viewer.getByRole("menuitem", { name: "Remove shader pack" }).click({ force: true });
  await active.waitFor({ state: "detached" });
  await frame(page, "Removing the shader restored normal colors", rotated, normal);
  assert.equal(await viewer.getByRole("status", { name: /Shader resolution reduced/ }).count(), 0);
  assert.equal(compilerRequests.filter(file => file.endsWith(".wasm")).length, 1,
    "expected one compiler download across shader selections");
}

async function materials(page) {
  await page.bringToFront();
  await page.context().grantPermissions(["clipboard-read", "clipboard-write"], { origin: url() });
  const open = async (name, layers) => {
    const palette = [...new Set(layers.flat())].map(id => `"minecraft:${id}"`);
    const data = layers.flatMap((layer, y) => layer.map((id, x) =>
      `{pos:[${x},${y},0],state:"minecraft:${id}"}`));
    await page.locator("#viewer-file").setInputFiles({
      name,
      mimeType: "text/plain",
      buffer: Buffer.from(`{DataVersion:3953,size:[${layers[0].length},${layers.length},1],
        palette:[${palette}],data:[${data}],entities:[]}`),
    });
    await page.getByText(name, { exact: true }).waitFor({ state: "attached" });
    await page.getByRole("status", { name: "Building preview…", exact: true })
      .waitFor({ state: "detached" });
  };
  const panel = page.getByRole("region", { name: "Materials", exact: true });
  const rows = panel.getByRole("listitem");
  const expectRows = async (...expected) => {
    await rows.nth(expected.length).waitFor({ state: "detached" });
    for (const [index, [name, count]] of expected.entries()) {
      const row = rows.nth(index);
      await row.getByText(`${name} ${count}`, { exact: true }).waitFor({ state: "attached" });
      await row.getByText(`0 + ${count}`, { exact: true }).waitFor({ state: "attached" });
    }
  };

  await open("Layers.snbt", [
    ["stone", "oak_log", "stone"],
    ["oak_planks", "oak_planks", "oak_planks"],
  ]);
  // Both panels describe the whole build even after the layer cut.
  const top = page.getByRole("slider", { name: "Top visible layer" });
  await top.and(page.locator('[aria-valuenow="1"]')).click({ force: true });
  await page.keyboard.press("ArrowDown");
  await top.and(page.locator('[aria-valuenow="0"]')).waitFor();
  const info = page.getByRole("region", { name: "Schematic information", exact: true });
  await button(page, "Schematic information").click({ force: true });
  await button(info, "Copy: Dimensions").click({ force: true });
  await page.getByLabel("Copied to clipboard.", { exact: true }).waitFor({ state: "attached" });
  assert.equal(await page.evaluate(() => navigator.clipboard.readText()), "3 × 2 × 1");
  const view = button(page, "View materials");
  await view.click({ force: true });
  await info.waitFor({ state: "detached" });
  const planks = ["Oak Planks", 3];
  const log = ["Oak Log", 1];
  await expectRows(planks, ["Stone", 2], log);

  await page.getByLabel("Search materials", { exact: true }).and(page.locator(":focus"))
    .waitFor({ state: "attached" });
  await page.keyboard.insertText("oak p");
  await expectRows(planks);
  await page.keyboard.press("ControlOrMeta+a");
  await page.keyboard.insertText("minecraft:oak_");
  await expectRows(planks, log);
  await button(panel, "Material").click({ force: true });
  await expectRows(log, planks);
  assert.equal(await panel.getByText("6 blocks", { exact: true }).count(), 1,
    "the total must include hidden layers and filtered rows");

  await button(panel, "Close materials").click({ force: true });
  await panel.waitFor({ state: "detached" });
  await view.click({ force: true });
  await expectRows(log, planks);
  await button(panel, "Copy list").click({ force: true });
  await page.getByLabel("Materials copied.", { exact: true }).waitFor({ state: "attached" });
  assert.equal(await page.evaluate(() => navigator.clipboard.readText()), [
    "Material\tID\tCount\tStacks",
    "Oak Log\tminecraft:oak_log\t1\t0 + 1",
    "Oak Planks\tminecraft:oak_planks\t3\t0 + 3",
  ].join("\n"));

  await open("Replacement.snbt", [["dirt", "glass", "glass"]]);
  await panel.waitFor({ state: "detached" });
  await view.click({ force: true });
  await expectRows(["Glass", 2], ["Dirt", 1]);
  await page.keyboard.press("Escape");
  await panel.waitFor({ state: "detached" });
  console.log("Full materials, filtered clipboard order and replacement reset");
}

async function smoke(page) {
  const { errors, fonts } = monitor(page);
  // Hold subsequent worker replies until the first chunk is visible and interactive.
  await page.addInitScript(() => {
    const queued = [];
    let held = true;
    let remaining = 2; // Initial bounds and first batch.
    window.holdChunks = (pass = 0) => { held = true; remaining = pass; };
    window.chunkHeld = () => queued.length > 0;
    window.releaseChunks = () => {
      held = false;
      for (const [worker, data] of queued) worker.dispatchEvent(new MessageEvent("message", { data }));
      queued.length = 0;
    };
    window.failChunks = kind => {
      const [[worker]] = queued;
      queued.length = 0;
      worker.dispatchEvent(new MessageEvent("message", { data: { kind, message: "Stream failed" } }));
      held = false;
    };
    window.Worker = class extends Worker {
      constructor(...args) {
        super(...args);
        this.addEventListener("message", event => {
          if (!held || !(event.data instanceof Uint8Array)) return;
          if (remaining > 0) {
            remaining--;
            return;
          }
          event.stopImmediatePropagation();
          queued.push([this, event.data]);
        });
      }
    };
  });
  await startViewer(page, "Downloading viewer… 50%");
  const demo = page.getByRole("button", { name: "Medieval Cottage", exact: true });
  await demo.waitFor();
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
  // Rune exposes bounds before the staggered entrance paints a tappable button.
  await frame(page, "Example visible after startup", undefined, { region: await demo.boundingBox() });
  await demo.click({ force: true });
  const building = page.getByRole("status", { name: "Building preview…", exact: true });
  await building.waitFor({ state: "attached" });
  const colors = await frame(page, "First chunk visible while meshing");
  pack.advance();
  await progressPast(pack.quarter);

  await page.mouse.move(512, 352);
  await page.mouse.down();
  await page.mouse.move(656, 372, { steps: 8 });
  await page.mouse.up();
  const partial = await frame(page, "Camera responds during meshing", colors);
  assert.equal(await building.count(), 1);
  // Rune's accessibility mirror can retain the previous layout until the next state change.
  const progressPosition = async () => {
    const { data, width, height } = PNG.sync.read(await page.screenshot());
    for (let y = height - 1; y > height / 2; y--) {
      let blue = 0;
      for (let x = width / 2; x < width; x++) {
        const i = (y * width + x) * 4;
        blue = data[i + 2] - data[i] > 100 ? blue + 1 : 0;
        if (blue === 100) return { x: x - blue + 1, y };
      }
    }
    assert.fail("Missing texture download progress bar");
  };
  const stacked = await progressPosition();
  await page.evaluate(() => window.releaseChunks());
  await scene(page, "colors");
  const rotated = await frame(page, "Remaining chunks fill the rotated view", partial);
  await building.waitFor({ state: "detached" });
  const settled = await progressPosition();
  assert.ok(Math.abs(settled.x - stacked.x) < 4,
    "the layer rail shifted the download toast sideways despite room below it");
  assert.ok(settled.y > stacked.y + 40,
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
  const cut = await frame(page, "Dragging the top handle cuts the schematic", rotated);
  await failedStream(page, cut);

  const root = page.locator("html");
  const received = Number(await root.getAttribute("data-pack-bytes"));
  const caption = page.getByText(classic, { exact: true });
  const picker = page.locator("#viewer-file");
  await picker.setInputFiles(`fixtures/formats/${classic}`);
  await caption.waitFor({ state: "attached" });
  const replacement = await frame(page, "Replacement opens in color during download", rotated);
  assert.ok(Number(await root.getAttribute("data-pack-bytes")) >= received,
    "replacing the schematic reset download progress");
  await toast.waitFor({ state: "attached" });

  pack.finish();
  await scene(page, "textures");
  await frame(page, "Textures replace colored blocks on the current schematic", replacement);
  await toast.waitFor({ state: "detached" });
  assert.equal(await caption.count(), 1, "texturing restored an earlier schematic");
  await failedReplacement(page);
  await retryReplacement(page);
  await button(page, "Home").click({ force: true });
  await demo.waitFor();
  await caption.waitFor({ state: "detached" });
  await failedStream(page);
  await picker.setInputFiles("assets/pack.zip");
  await button(page, "Remove texture pack").waitFor();
  await picker.setInputFiles({ name: "broken.schematic", mimeType: "application/octet-stream",
    buffer: Buffer.from("not a schematic") });
  await alert(page).waitFor({ state: "attached" });
  assert.equal(await button(page, "Remove texture pack").count(), 1, "decode failure lost pending pack");
  await button(page, "Close").click({ force: true });
  await button(page, "Remove texture pack").click({ force: true });

  // Rune can request these fonts before or after exposing the Unicode caption.
  await picker.setInputFiles(`fixtures/demos/${cottage}`);
  const unicode = page.getByText(cottage, { exact: true });
  await unicode.waitFor({ state: "attached" });
  await scene(page, "textures");
  assert.equal(await page.getByRole("menu", { name: "Textures" }).count(), 0,
    "texture menu reopened after the first document failed");
  await Promise.all(["Regular", "Medium", "SemiBold"].map(async weight => {
    const file = `Inter-${weight}.ttf`;
    const font = fonts.get(file) ?? await page.waitForResponse(`**/${file}`);
    assert.ok(font.ok(), `${font.status()} ${font.url()}`);
    assert.equal(await font.finished(), null, `Incomplete font download: ${file}`);
  }));
  await spectator(page);
  for (const width of [1280, 896, 1024]) {
    await page.setViewportSize({ width, height: 704 });
    await picker.setInputFiles(`fixtures/formats/${classic}`);
    await caption.waitFor({ state: "attached" });
    await building.waitFor({ state: "detached" });
    const blocks = await frame(page, `Replaced cottage at ${width}px`);
    await picker.setInputFiles(`fixtures/demos/${cottage}`);
    await unicode.waitFor({ state: "attached" });
    await building.waitFor({ state: "detached" });
    await frame(page, `Reopened cottage at ${width}px`, blocks);
  }
  await shaders(page);
  await materials(page);
  assert.equal(await alert(page).count(), 0);
  assert.equal(requests, 1, "expected a single texture download");
  assert.equal(viewerRequests, 1, "workers should reuse the downloaded viewer module");
  assert.deepEqual(errors, []);
}

async function recovery(page) {
  const before = requests;
  const { errors } = monitor(page);
  packMode = "stall";
  await page.goto(url());
  await page.waitForFunction(() => Number(document.documentElement.dataset.packBytes) > 0);
  await page.locator("#startup").waitFor({ state: "detached" });
  // The top flame reaches into Y=10, but the last occupied block is at Y=9.
  const fire = "minecraft:campfire{facing=south,lit=true}";
  await page.locator("#viewer-file").setInputFiles({
    name: "Campfire.snbt",
    mimeType: "text/plain",
    buffer: Buffer.from(`{DataVersion:3953,size:[1,12,1],palette:["minecraft:stone","${fire}"],
      data:[{pos:[0,0,0],state:"minecraft:stone"},{pos:[0,9,0],state:"${fire}"}],entities:[]}`),
  });
  await scene(page, "colors");
  const top = page.getByRole("slider", { name: "Top visible layer" });
  const bottom = page.getByRole("slider", { name: "Bottom visible layer" });
  const high = await top.boundingBox();
  const low = await bottom.boundingBox();
  const header = await button(page, "Home").boundingBox();
  const footer = await button(page, "View options").boundingBox();
  assert.ok(header.y + header.height <= high.y && high.y < low.y && low.y + low.height <= footer.y,
    "short viewport clips the layer rail or overlaps controls");
  const layers = async () => ({
    min: await bottom.getAttribute("aria-valuemin"),
    max: await top.getAttribute("aria-valuemax"),
    low: await bottom.getAttribute("aria-valuenow"),
    high: await top.getAttribute("aria-valuenow"),
  });
  assert.deepEqual(await layers(), { min: "0", max: "9", low: "0", high: "9" });
  const x = high.x + high.width / 2;
  const y = (high.y + low.y) / 2;
  await page.mouse.move(x, y);
  for (const layer of [8, 7]) {
    // Playwright's mouse.wheel emits continuous input. Supply the legacy notch metadata
    // Chromium reports for a physical wheel at 2x, where the tick count is ambiguous.
    await page.evaluate(({ x, y }) => {
      const wheel = new WheelEvent("wheel", {
        clientX: x, clientY: y, deltaY: 100, bubbles: true, cancelable: true,
      });
      Object.defineProperty(wheel, "wheelDeltaY", { value: -120 });
      document.elementFromPoint(x, y).dispatchEvent(wheel);
    }, { x, y });
    await top.and(page.locator(`[aria-valuenow="${layer}"]`)).waitFor({ timeout: 5000 });
  }
  // Firefox reports a single wheel notch as three lines.
  await page.evaluate(({ x, y }) => {
    document.elementFromPoint(x, y).dispatchEvent(new WheelEvent("wheel", {
      clientX: x, clientY: y, deltaMode: WheelEvent.DOM_DELTA_LINE, deltaY: -3,
      bubbles: true, cancelable: true,
    }));
  }, { x, y });
  await top.and(page.locator('[aria-valuenow="8"]')).waitFor({ timeout: 5000 });
  const cut = await layers();
  const grid = button(page.locator('[role="document"]'), "Block grid");
  await grid.click({ force: true });
  await page.getByRole("button", { name: "Block grid", pressed: true }).first().waitFor();
  await grid.click({ force: true });
  await page.getByRole("button", { name: "Block grid", pressed: true }).waitFor({ state: "detached" });
  const retry = button(page, "Retry");
  await page.getByRole("alert", { name: /timed out/i }).waitFor({ state: "attached" });
  packMode = "error";
  await retry.click({ force: true });
  await page.getByRole("alert", { name: /HTTP 503/ }).waitFor({ state: "attached" });
  assert.deepEqual(await layers(), cut, "download failure lost the visible layer selection");
  packMode = "complete";
  await retry.click({ force: true });
  await scene(page, "textures");
  await alert(page).waitFor({ state: "detached" });
  assert.deepEqual(await layers(), cut, "texture upgrade changed the layer bounds or cut");
  assert.equal(requests - before, 3, "expected one startup download and one per retry");
  assert.deepEqual(errors, []);
  console.log("Short HiDPI rail and cut survived a stalled pack, HTTP failure and retry");
}

async function language(page) {
  const { errors } = monitor(page);
  // Rune also mirrors the focused menu item under the application node.
  const viewer = page.locator('[role="document"]');
  const home = async (open, demo) => {
    await button(viewer, open).waitFor();
    await button(viewer, demo).waitFor();
  };
  const select = async (label, current, next) => {
    await button(viewer, label).click({ force: true });
    const menu = viewer.getByRole("menu", { name: label, exact: true });
    await menu.getByRole("menuitemradio", { name: current, exact: true, checked: true }).waitFor();
    await menu.getByRole("menuitemradio", { name: next, exact: true }).click({ force: true });
  };

  await page.addInitScript(() => {
    const key = "litematica-preview.preferences";
    if (!localStorage.getItem(key)) {
      localStorage.setItem(key, JSON.stringify({ theme: "dark", bindings: { toggleSpectator: "" } }));
    }
  });
  await startViewer(page, "正在下载查看器… 50%");
  await home("打开文件…", "中世纪小屋");
  await page.route("https://api.modrinth.com/v2/projects?*", route => route.fulfill({
    headers: { "Access-Control-Allow-Origin": "*" }, json: [],
  }));
  const homeTextures = button(viewer, "材质");
  await frame(page, "Home texture menu ready for touch", undefined, { region: await homeTextures.boundingBox() });
  await homeTextures.tap({ force: true });
  await viewer.getByRole("menuitem", { name: "推荐" }).tap({ force: true });
  const download = await button(viewer, "下载 XK Redstone Display").boundingBox();
  assert.ok(download.x >= 0 && download.x + download.width <= 320 &&
    download.height >= 44 && download.width >= 2 * download.height,
    "download action must fit a phone at touch size");
  await button(viewer, "关闭").tap({ force: true });
  await select("语言", "跟随系统", "English");
  await home("Open File…", "Medieval Cottage");
  await button(viewer, "Language").waitFor();
  const settings = await page.evaluate(() => JSON.parse(localStorage.getItem("litematica-preview.preferences")));
  assert.equal(settings.theme, "dark");
  assert.ok(!("bindings" in settings), "web saved uneditable keyboard bindings");
  await page.locator("#viewer-file").setInputFiles(`fixtures/formats/${classic}`);
  await scene(page, "textures");
  await page.keyboard.press("v");
  await button(viewer, "Leave spectator").waitFor();

  await page.reload();
  await page.locator("#startup").waitFor({ state: "detached" });
  await home("Open File…", "Medieval Cottage");
  await select("Language", "English", "简体中文");
  await home("打开文件…", "中世纪小屋");
  await page.locator("#viewer-file").setInputFiles(`fixtures/formats/${classic}`);
  await scene(page, "textures");
  const camera = button(viewer, "相机");
  await camera.tap({ force: true });
  const zoom = viewer.getByRole("menuitem", { name: "放大", exact: true });
  await zoom.tap({ force: true });
  await page.keyboard.press("Escape");
  await zoom.waitFor({ state: "detached" });
  const textures = button(viewer, "材质");
  const trigger = await textures.boundingBox();
  assert.ok(trigger.x >= 0 && trigger.x + trigger.width <= 320 && trigger.height >= 44,
    "texture trigger must fit a phone at touch size");
  await page.touchscreen.tap(trigger.x + trigger.width / 2, trigger.y + trigger.height / 2);
  const open = viewer.getByRole("menuitem", { name: "打开材质包…" });
  await open.waitFor();
  const bounds = await open.boundingBox();
  assert.ok(bounds.x >= 0 && bounds.x + bounds.width <= 320, "texture menu overflows phone width");
  await page.touchscreen.tap(160, 240);
  await open.waitFor({ state: "detached" });
  await button(viewer, "查看方块清单").click({ force: true });
  const panel = viewer.getByRole("region", { name: "方块清单" });
  await panel.getByRole("listitem").first().waitFor({ state: "attached" });
  await button(panel, "复制清单").waitFor();
  assert.deepEqual(errors, []);
  console.log("Chinese browser startup, live language switching and saved English override");
}

async function travel(page, open) {
  const stream = await page.evaluateHandle(() => {
    const send = Worker.prototype.postMessage;
    const stats = { windows: [], workers: 0, atlases: 0 };
    let worker, atlas, outside, columns = 0, bytes = 0;
    const receive = ({ data }) => {
      if (data[4] === 2) { // Batch: the first payload starts with the atlas pixels.
        const start = new DataView(data.buffer, data.byteOffset).getUint32(0, true);
        atlas ??= data.slice(start, start + 64);
        if (atlas.every((byte, i) => data[start + i] === byte)) stats.atlases++;
        columns++;
        bytes += data.byteLength;
      } else if (data[4] === 4) { // Done
        stats.windows.push({ outside, columns, bytes });
        columns = bytes = 0;
      }
    };
    Worker.prototype.postMessage = function(request, ...args) {
      if (request.regions) {
        if (this !== worker) {
          worker = this;
          stats.workers++;
          stats.distance = request.distance;
          worker.addEventListener("message", receive);
        }
        const [x, , z] = request.focus ?? [0, 0, 0];
        const reach = (request.distance + 1) * 16;
        outside = x < -reach || x > 512 + reach || Math.abs(z) > 512 + reach;
      }
      send.call(this, request, ...args);
    };
    stats.stop = () => {
      Worker.prototype.postMessage = send;
      worker.removeEventListener("message", receive);
    };
    return stats;
  });
  await open();
  const pan = async (x, y) => {
    await page.mouse.move(128, 128);
    await page.mouse.down({ button: "right" });
    await page.mouse.move(x, y);
    await page.mouse.up({ button: "right" });
  };
  const exportDisabled = await page.evaluateHandle(() => {
    let disabled = false;
    const observer = new MutationObserver(() => {
      if (!document.querySelector('[aria-label="Save PNG"]:not([aria-disabled="true"])')) disabled = true;
    });
    observer.observe(document.body, { attributes: true, childList: true, subtree: true });
    return () => { observer.disconnect(); return disabled; };
  });
  await pan(296, 224);
  await page.waitForFunction(s => s.windows.length >= 2, stream);
  assert.equal(await exportDisabled.evaluate(stop => stop()), false, "pan interrupted export");
  const [initial, moved] = await stream.evaluate(s => s.windows);
  for (const key of ["columns", "bytes"]) {
    console.log(`World pan: ${moved[key]} ${key} vs ${initial[key]} initially`);
    assert.ok(moved[key] > 0 && moved[key] < initial[key] / 2,
      `pan transferred ${moved[key]} of ${initial[key]} initial ${key}`);
  }
  for (let i = 0; i < 6; i++) await pan(912, 584);
  await page.waitForFunction(s => s.windows.at(-1).outside, stream);
  const away = PNG.sync.read(await page.screenshot({ clip })).data;
  await page.keyboard.press("f");
  await page.waitForFunction(s => !s.windows.at(-1).outside && s.windows.at(-1).columns, stream);
  await frame(page, "Fit restored Woodlands after panning beyond saved terrain", away);
  assert.equal(await alert(page).count(), 0);
  const { workers, atlases, distance } = await stream.evaluate(s => { s.stop(); return s; });
  assert.equal(distance, 4);
  assert.equal(workers, 1);
  assert.equal(atlases, 1, "world atlas sent again");
}

async function collections(page) {
  const { errors } = monitor(page);
  const viewer = page.locator('[role="document"]');
  const click = locator => locator.click({ force: true });
  const press = name => click(button(viewer, name));
  const dir = await mkdtemp(join(tmpdir(), "preview-"));
  const folder = join(dir, "Collection");
  const world = "Woodlands 1.20.4";
  const save = join(folder, world);
  const regions = join(save, "region");
  const cdp = await page.context().newCDPSession(page);
  const drop = async file => {
    for (const type of ["dragEnter", "dragOver", "drop"]) {
      await cdp.send("Input.dispatchDragEvent", {
        type, x: 400, y: 300, data: { items: [], files: [file], dragOperationsMask: 1 },
      });
    }
  };
  const ready = async name => {
    await viewer.getByText(name, { exact: true }).waitFor({ state: "attached" });
    await viewer.getByRole("button", { name: "Save PNG", disabled: false }).waitFor();
  };
  const choose = async (name, count) => {
    await press("Switch preview");
    const menu = viewer.getByRole("menu", { name: "Switch preview" });
    const items = menu.getByRole("menuitemradio");
    await items.nth(count - 1).waitFor();
    assert.equal(await items.count(), count);
    await click(menu.getByRole("menuitemradio", { name }));
  };
  const toggle = async () => {
    await press("View options");
    await click(viewer.getByRole("menuitemcheckbox", { name: "Enable Save Previews" }));
  };
  try {
    await mkdir(regions, { recursive: true });
    await copyFile(`fixtures/formats/${classic}`, join(folder, classic));
    execFileSync("unzip", ["-q", "fixtures/demos/Woodlands.zip", "r.0.*", "-d", regions]);
    const archive = join(dir, "collection.zip");
    execFileSync("zip", ["-qr", archive, classic, world], { cwd: folder });
    await page.addInitScript(() => {
      localStorage.setItem("litematica-preview.preferences", JSON.stringify({ world: { renderDistance: 4 } }));
    });
    await startViewer(page, "Downloading viewer… 50%");
    await button(viewer, "Open Folder…").waitFor();
    await drop(folder);
    await scene(page, "textures");
    await travel(page, async () => {
      await choose(world, 2);
      await ready(world);
    });
    const image = page.waitForEvent("download");
    await press("Save PNG");
    assert.equal((await image).suggestedFilename(), `${world}.png`);
    await toggle();
    await ready("r.0.-1.mca");
    await choose("r.0.0.mca", 3);
    await ready("r.0.0.mca");
    await toggle();
    await ready(world);
    await press("Home");
    await button(viewer, "Open Folder…").waitFor();
    await drop(archive);
    await ready(classic);
    await press("Next file");
    await ready(world);
    await press("Previous file");
    await ready(classic);
    await press("Preferences");
    await viewer.getByRole("dialog", { name: "Preferences" }).waitFor();
    await page.keyboard.press("Escape");
    await press("Export image");
    const download = page.waitForEvent("download");
    await click(viewer.getByRole("menuitem", { name: "Save JPEG" }));
    const jpeg = await buffer(await (await download).createReadStream());
    assert.equal(jpeg.readUInt16BE(0), 0xffd8);
    assert.deepEqual(errors, []);
    console.log("Folder and ZIP drops, grouped worlds, selection after regrouping, JPEG export");
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
}

const linux = process.platform === "linux";
const browser = await chromium.launch({
  channel: "chromium",
  headless: !linux,
  args: [
    "--enable-unsafe-webgpu",
    ...(linux ? [
      "--enable-unsafe-swiftshader",
      "--enable-features=Vulkan",
      "--use-angle=swiftshader",
      "--use-vulkan=swiftshader",
      "--use-webgpu-adapter=swiftshader",
      "--ignore-gpu-blocklist",
    ] : []),
  ],
});
try {
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const context = await browser.newContext({ locale: "en-US", viewport: { width: 1024, height: 704 } });
  const page = await context.newPage();
  await smoke(page);
  await page.close();
  await savedShader(await context.newPage());
  await context.close();
  const collection = await browser.newPage({ locale: "en-US", viewport: { width: 1024, height: 704 } });
  await collections(collection);
  await collection.close();
  const short = await browser.newPage({
    locale: "en-US",
    viewport: { width: 800, height: 320 },
    deviceScaleFactor: 2,
  });
  await recovery(short);
  await short.close();
  await language(await browser.newPage({
    locale: "zh-CN", hasTouch: true, viewport: { width: 320, height: 568 },
  }));
} finally {
  server.close();
  server.closeAllConnections();
  await browser.close();
}
