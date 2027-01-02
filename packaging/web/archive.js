// Only local File / FileSystemEntry objects enter this module. Keep directory
// references and archive member IDs, not the bytes of an entire collection.
export const MAX_ITEMS = 50_000;
export const MAX_NAMES = 4 * 1024 * 1024;
const MAX_DEPTH = 64;
const MAX_ARCHIVES = 64;

export function cleanPath(name) {
  if (name.length > 4096 || /[\u0000-\u001f]/.test(name)) return;
  const relative = name.replace(/^[\\/]*[a-z]:/i, "");
  const parts = relative.split(/[\\/]+/).filter(part => part && part !== ".");
  if (parts.length > MAX_DEPTH || parts.some(part => part.startsWith(".") || part === "__MACOSX")) return;
  return parts.join("/");
}

export function extension(path) {
  return path.slice(path.lastIndexOf(".")).toLowerCase();
}

function isArchive(path, archives) {
  const lower = path.toLowerCase();
  return archives.some(suffix => lower.endsWith(suffix));
}

export function modelPath(path, extensions) {
  const ext = extension(path);
  return extensions.includes(ext) && !(ext === ".mca" && /(?:^|\/)(entities|poi)\//i.test(path));
}

// One decoder per collection, even if the user selects many archives. Keep the
// last index/cursor for nearby requests, release it on idle or cancellation.
class Decoder {
  #worker;
  #file;
  #idle;
  #queue = Promise.resolve();

  close() {
    clearTimeout(this.#idle);
    this.#worker?.terminate();
    this.#worker = this.#file = undefined;
  }

  request(file, options, signal) {
    const reply = this.#queue.then(() => this.#send(file, options, signal));
    this.#queue = reply.then(() => {}, () => {});
    return reply;
  }

  async #send(file, options, signal) {
    signal.throwIfAborted();
    clearTimeout(this.#idle);
    const worker = this.#worker ??= new Worker(new URL("archive-worker.js", import.meta.url), { type: "module" });
    const timeout = AbortSignal.timeout(45_000);
    const stop = AbortSignal.any([signal, timeout]);
    let abort;
    try {
      const value = await new Promise((resolve, reject) => {
        abort = () => reject("limit");
        stop.addEventListener("abort", abort, { once: true });
        worker.onerror = event => {
          event.preventDefault();
          reject("decoder");
        };
        worker.onmessageerror = () => reject("decoder");
        worker.onmessage = ({ data }) => data.error ? reject(data.error) : resolve(data.value);
        worker.postMessage({ ...options, file: this.#file === file ? undefined : file });
      });
      this.#file = file;
      this.#idle = setTimeout(() => this.close(), 30_000);
      return value;
    } catch (error) {
      this.close();
      throw error;
    } finally {
      stop.removeEventListener("abort", abort);
      worker.onerror = worker.onmessageerror = worker.onmessage = null;
    }
  }
}

export async function collect(inputs, extensions, archives, limit, signal) {
  const decoder = new Decoder();
  const result = { entries: [], close: () => decoder.close() };
  let items = 0, names = 0, containers = 0;
  let incomplete;
  function count(path) {
    names += path.length;
    // Stop the whole traversal, but keep the entries found so far. Decoder
    // limits, in contrast, must still reject the archive.
    if (++items > MAX_ITEMS || names > MAX_NAMES) throw "truncated";
  }

  function addFile(root, path, input) {
    if (!modelPath(path, extensions)) return;
    result.entries.push({ root, path, size: input.size ?? 0, archived: false,
      read: async () => input.isFile ? new Promise((resolve, reject) => input.file(resolve, reject)) : input,
    });
  }

  async function directory(root, path, dir) {
    let reader;
    for (;;) {
      signal.throwIfAborted();
      let batch;
      try {
        reader ??= dir.createReader();
        // Chromium returns at most 100 children per call, not the full folder.
        batch = await new Promise((resolve, reject) => reader.readEntries(resolve, reject));
      } catch {
        incomplete = "read";
        return;
      }
      if (!batch.length) return;
      for (const child of batch) {
        signal.throwIfAborted();
        const relative = `${path}/${child.name}`;
        count(relative);
        const name = cleanPath(relative);
        if (!name) continue;
        if (child.isDirectory) await directory(root, name, child);
        else if (child.isFile) addFile(root, name, child);
      }
    }
  }

  async function archive(root, path, file) {
    if (++containers > MAX_ARCHIVES || file.size > 8 * 1024 ** 3) throw "limit";
    const index = await decoder.request(file, { extensions, limit }, signal);
    if (index.pack) {
      if (result[index.pack]) throw "packs";
      result[index.pack] = file;
      return;
    }
    for (const entry of index.entries) {
      const name = `${path}/${entry.path}`;
      count(name);
      result.entries.push({ root, path: name, size: entry.size, archived: true,
        read: cancel => decoder.request(file, { index: entry.index, extensions, limit }, cancel),
      });
    }
  }

  try {
    for (const [root, input] of inputs.entries()) {
      signal.throwIfAborted();
      if (!input) {
        incomplete = "read";
        continue;
      }
      const relative = input.webkitRelativePath;
      const path = cleanPath(relative || input.name);
      count(relative || input.name);
      if (!path) continue;
      if (input.isDirectory) await directory(root, path, input);
      else if (relative) addFile(0, path, input); // One webkitdirectory selection.
      else if (isArchive(path, archives)) await archive(root, path, input);
      else addFile(root, path, input);
    }
    signal.throwIfAborted();
  } catch (error) {
    if (error !== "truncated") {
      decoder.close();
      throw error;
    }
    incomplete = "limit";
  }
  if (!result.entries.some(entry => entry.archived)) decoder.close();
  if (incomplete && !result.entries.length && !result.pack && !result.shader) throw incomplete;
  result.incomplete = Boolean(incomplete);
  return result;
}
