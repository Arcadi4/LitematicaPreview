// Run after package-web with the same Playwright installation as smoke.mjs.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { readFile } from "node:fs/promises";
import { chromium } from "playwright";

const root = new URL("../../target/web/", import.meta.url);
const html = await readFile(new URL("index.html", root), "utf8");
const assets = new URL("archive/", new URL(html.match(/<base href="([^"]+)"/)[1], root));
const classic = await readFile(new URL("../../fixtures/formats/Classic.schematic", import.meta.url));
// RAR4 and 7z (7zz a -mtm=off -mtc=off -mta=off), each with the repo fixture as tower/Classic.schematic.
const containers = {
  "map.rar": "UmFyIRoHAM+QcwAADQAAAAAAAADdYnQAgDcAcgAAAHIAAAADzbBs5QAAAAAUMBcApIEAAHRvd2VyL0NsYXNzaWMuc2NoZW1hdGljH4sIAIaBp2oAA1WK0QpGQBSE599+LHkpolxwp1yfONmTDXHeP5YrX03NfE0GGESDTOpgDOKGZXb61JbXOViLtCPlQ8ifiAq/O0oQl34blxOA/b0gwb8ipaDuPKSw9aqiwuEZdt6L54/DBQMfjOGDAAAABLB7AAAHAA==",
  "map.7z": "N3q8ryccAARTvH2udgAAAAAAAABqAAAAAAAAADYKFsEBAHEfiwgAhoGnagADVYrRCkZAFITn334seSmiXHCnXJ842ZMNcd4/litfTc18TQYYRINM6mAM4oZldvrUltc5WIu0I+VDyJ+ICr87ShCXfhuXE4D9vSDBvyKloO48pLD1qqLC4Rl23ovnj8MFAx+M4YMAAAAAAQQGAAEJdgAHCwEAASEhAQAMcgAICgHNsGzlAAAFARkMAAAAAAAAAAAAAAAAETEAdABvAHcAZQByAC8AQwBsAGEAcwBzAGkAYwAuAHMAYwBoAGUAbQBhAHQAaQBjAAAAFQYBACCApIEAAA==",
};
for (const [suffix, flag] of [["tar", ""], ["tar.gz", "z"], ["tar.bz2", "j"], ["tar.xz", "J"]]) {
  containers[`map.${suffix}`] = execFileSync("tar", [`-c${flag}f`, "-", "formats/Classic.schematic", "formats/Structure.nbt"], {
    cwd: new URL("../../fixtures/", import.meta.url),
  }).toString("base64");
}

const browser = await chromium.launch({ channel: "chromium" });
try {
  const context = await browser.newContext();
  const requests = [];
  await context.route("**/*", async route => {
    const url = new URL(route.request().url());
    assert.equal(url.origin, "http://localhost");
    if (url.pathname === "/") return route.fulfill({ contentType: "text/html", body: "<!doctype html>" });
    requests.push(url.pathname);
    const body = await readFile(new URL(url.pathname.slice(1), assets));
    const contentType = url.pathname.endsWith(".wasm") ? "application/wasm" : "text/javascript";
    await route.fulfill({ contentType, body });
  });
  const page = await context.newPage();
  await page.goto("http://localhost/");
  const folder = await page.evaluate(async () => {
    const { collect, MAX_ITEMS } = await import("./archive.js");
    window.openFiles = (files, limit = 64 * 1024 ** 2, signal = new AbortController().signal) =>
      collect(files, [".schematic", ".schem", ".litematic", ".nbt", ".mca"],
        [".zip", ".7z", ".rar", ".tar", ".tar.gz", ".tar.bz2", ".tar.xz"], limit, signal);
    window.openError = async files => {
      try { (await openFiles(files)).close(); } catch (error) { return error; }
    };
    window.readEntry = entry => entry.read(new AbortController().signal);
    const reads = [];
    const file = name => ({ name, isFile: true, file(done) {
      reads.push(name);
      done(new File([name], name));
    } });
    const dir = (name, ...batches) => ({ name, isDirectory: true,
      createReader: () => ({ readEntries(done, fail) {
        const batch = batches.shift() ?? [];
        if (batch instanceof Error) fail(batch);
        else done(batch);
      } }),
    });
    const files = await openFiles([
      dir("World", [file("readme"), dir("poi", [file("r.0.0.mca")])],
        [dir("region", [file("r.-1.2.mca")]), file("building.SCHEM")]),
      new File(["loose"], "loose.schem"),
    ]);
    const before = reads.slice();
    const chosen = await (await readEntry(files.entries[1])).text();
    const paths = files.entries.map(entry => [entry.root, entry.path]);
    files.close();
    const denied = new DOMException("Denied", "NotReadableError");
    const partial = await openFiles([
      dir("World", [dir("part", [file("before.schem")], denied), file("after.schem")]),
    ]);
    const cutoff = await openFiles([
      dir("Big", [file("first.schem")], Array(MAX_ITEMS - 3).fill(file("ignored")),
        [file("last.schem"), file("over.schem")]),
    ]);
    const summarize = collection => {
      collection.close();
      return [collection.incomplete, collection.entries.map(entry => entry.path)];
    };
    return {
      before, reads, paths, chosen, incomplete: files.incomplete,
      partial: summarize(partial), cutoff: summarize(cutoff),
      unreadable: await openError([dir("Denied", denied)]),
    };
  });
  assert.deepEqual(folder, {
    before: [], reads: ["building.SCHEM"], chosen: "building.SCHEM",
    paths: [[0, "World/region/r.-1.2.mca"], [0, "World/building.SCHEM"], [1, "loose.schem"]],
    incomplete: false, partial: [true, ["World/part/before.schem", "World/after.schem"]],
    cutoff: [true, ["Big/first.schem", "Big/last.schem"]], unreadable: "read",
  });
  assert.deepEqual(requests, ["/archive.js"], "folder import fetched an archive decoder");

  const zip = await page.evaluate(async () => {
    const { ZipWriter, BlobWriter, TextReader } = await import("./zip/index-native.min.js");
    const make = async (name, contents, options) => {
      const writer = new ZipWriter(new BlobWriter(), { useWebWorkers: false, ...options });
      for (const [path, data] of Object.entries(contents)) await writer.add(path, new TextReader(data));
      return new File([await writer.close()], name);
    };
    const names = await make("names.zip", {
      "gbk.schem": "legacy", "C:\\world\\塔.schem": "utf8", "/build.nbt": "absolute",
      "/../escape.schem": "invalid", "C:\\..\\escape.schem": "invalid",
    }, {
      useUnicodeFileNames: false,
      encodeText(name) {
        // 中 encoded as GBK, without a ZIP Unicode path field.
        if (name === "gbk.schem") return Uint8Array.of(0xd6, 0xd0, ...new TextEncoder().encode(".schem"));
      },
    });
    const named = await openFiles([names]);
    const decoded = [];
    for (const entry of named.entries) decoded.push([entry.path, await (await readEntry(entry)).text()]);
    named.close();
    const models = await make("two.zip", {
      "pack.mcmeta": "{}", "shaders/notes.txt": "not a pack", "ignored.zip": "bad",
      "entities/r.-1.2.mca": "not region data", "__MACOSX/._build.schem": "noise",
      "build.schem": "larger than the test budget", "region/r.-1.2.mca": "first",
    });
    const other = await make("two.zip", { "region/r.-1.2.mca": "second" });
    const active = await openFiles([models, other], 8);
    const paths = active.entries.map(entry => [entry.root, entry.path]);
    const values = [];
    for (const index of [1, 2, 0, 1]) {
      try {
        values.push(await (await readEntry(active.entries[index])).text());
      } catch (error) {
        values.push(String(error));
      }
    }
    const shader = await make("shader.zip", { "wrap/shaders/gbuffers_terrain.fsh": "shader", "sample.schem": "noise" });
    const texture = await make("texture.zip", { "assets/minecraft/textures/block/stone.png": "png", "sample.schem": "noise" });
    const packs = await openFiles([shader, texture]);
    const identified = [packs.shader?.name, packs.pack?.name, ...packs.entries.map(entry => entry.path)];
    packs.close();
    const errors = [await openError([new File(["not a zip"], "broken.zip")])];
    const controller = new AbortController();
    const cancelled = openFiles([models], 8, controller.signal);
    controller.abort();
    try { await cancelled; } catch { errors.push("cancelled"); }
    values.push(await (await readEntry(active.entries[2])).text());
    active.close();
    return { decoded, paths, values, identified, errors };
  });
  assert.deepEqual(zip, {
    decoded: [["names.zip/中.schem", "legacy"], ["names.zip/world/塔.schem", "utf8"],
      ["names.zip/build.nbt", "absolute"]],
    paths: [[0, "two.zip/build.schem"], [0, "two.zip/region/r.-1.2.mca"], [1, "two.zip/region/r.-1.2.mca"]],
    values: ["first", "second", "limit", "first", "second"],
    identified: ["shader.zip", "texture.zip"], errors: ["archive", "cancelled"],
  });
  const loose = await page.evaluate(async () => {
    const files = ["tower.litematic.gz", "tower.litematic.bz2", "tower.litematic.xz", "tower.litematic"]
      .map(name => new File(["data"], name));
    const collection = await openFiles(files);
    collection.close();
    return collection.entries.map(entry => entry.path);
  });
  assert.deepEqual(loose, ["tower.litematic"]);
  assert.ok(!requests.some(path => path.endsWith(".wasm")), "ZIP or loose file fetched libarchive");

  for (const [asset, name] of [
    ["zip/index-native.min.js", "map.zip"],
    ["lib/wasm/streamarchive.js", "map.tar"],
    ["lib/wasm/streamarchive.wasm", "map.tar"],
  ]) {
    const url = `http://localhost/${asset}`;
    await context.route(url, route => route.abort());
    const error = await page.evaluate(name => openError([new File(["data"], name)]), name);
    assert.equal(error, "decoder", asset);
    await context.unroute(url);
  }
  assert.equal(await page.evaluate(() => openError([new File(["not a tar"], "broken.tar")])), "archive");

  for (const [name, encoded] of Object.entries(containers)) {
    const actual = await page.evaluate(async ({ name, encoded }) => {
      const file = new File([Uint8Array.from(atob(encoded), c => c.charCodeAt(0))], name);
      const collection = await openFiles([file]);
      const paths = collection.entries.map(entry => entry.path);
      const first = collection.entries[0];
      if (collection.entries[1]) await readEntry(collection.entries[1]);
      const bytes = [...new Uint8Array(await (await readEntry(first)).arrayBuffer())];
      collection.close();
      return { paths, bytes };
    }, { name, encoded });
    assert.deepEqual(actual.paths, name.includes(".tar") ?
      [`${name}/formats/Classic.schematic`, `${name}/formats/Structure.nbt`] : [`${name}/tower/Classic.schematic`]);
    assert.deepEqual(Buffer.from(actual.bytes), classic, name);
  }
} finally {
  await browser.close();
}
