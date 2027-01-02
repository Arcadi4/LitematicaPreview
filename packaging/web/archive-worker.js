import { cleanPath, extension, MAX_ITEMS, MAX_NAMES, modelPath } from "./archive.js";

// ZIP has a central directory. Keep just the selected entries' handles so a
// jump between distant regions never requires scanning the preceding files.
async function openZip(file) {
  const { BlobReader, ZipReader } = await import("./zip/index-native.min.js");
  class BoundedReader extends BlobReader {
    readUint8Array(offset, size) {
      // Includes the central directory, whose length comes from the archive.
      if (size > 16 * 1024 ** 2) throw "limit";
      return super.readUint8Array(offset, size);
    }
  }
  const utf8 = new TextDecoder("utf-8", { fatal: true });
  let gb18030;
  const reader = new ZipReader(new BoundedReader(file), {
    useWebWorkers: false,
    checkCrc32: true,
    // Validate each member with cleanPath instead of rejecting the entire ZIP.
    filenameValidation: "tolerant",
    decodeText(bytes) {
      try {
        return utf8.decode(bytes);
      } catch {
        gb18030 ??= new TextDecoder("gb18030");
        return gb18030.decode(bytes);
      }
    },
  });
  const members = new Map();
  return {
    async list(extensions) {
      const index = new Index(extensions);
      for await (const entry of reader.getEntriesGenerator()) {
        if (entry.encrypted) throw "encrypted";
        const type = (entry.externalFileAttributes >>> 16) & 0xf000;
        const regular = !entry.directory && (!type || type === 0x8000);
        if (index.add(entry.filename, entry.uncompressedSize, regular, true)) {
          members.set(index.count, entry);
        }
      }
      // A pack may include sample builds. Treat the whole ZIP as a pack first.
      if (index.pack) {
        if (index.bytes > 512 * 1024 ** 2) throw "limit";
        return { pack: index.pack };
      }
      return { entries: index.entries };
    },
    async read(index, limit) {
      const member = members.get(index);
      if (!member) throw "archive";
      const output = new Output(limit, member.uncompressedSize);
      await member.getData(new WritableStream({ write: chunk => output.push(chunk) }));
      return output.blob();
    },
  };
}

class Index {
  count = 0;
  bytes = 0;
  names = 0;
  entries = [];

  constructor(extensions) {
    this.extensions = extensions;
  }

  add(name, size, regular, zip = false) {
    this.names += name.length;
    this.bytes += size ?? 0;
    if (++this.count > MAX_ITEMS || this.names > MAX_NAMES || this.bytes > 16 * 1024 ** 3) throw "limit";
    if (size !== null && (!Number.isSafeInteger(size) || size < 0)) throw "archive";
    if (!regular || size === 0) return;
    const path = cleanPath(name);
    if (!path) return;
    if (zip) {
      // Exclude Minecraft's assets/<namespace>/shaders/core resource files.
      if (/(^|\/)shaders\/(?:world-?\d+\/)?[^/]+\.(?:fsh|vsh|csh)$/i.test(path)) {
        this.pack = "shader";
      } else if (/^assets\/[^/]+\/(?:textures\/.+\.png|(?:models|blockstates)\/.+\.json)$/i.test(path)) {
        this.pack ??= "pack";
      }
    }
    if (this.pack || !modelPath(path, this.extensions)) return;
    this.entries.push({ path, size: size ?? 0, index: this.count });
    return true;
  }
}

// Enforce the limit on actual output too. Never allocate from an untrusted
// declared size. Blob snapshots also survive reuse/growth of the WASM heap.
class Output {
  chunks = [];
  bytes = 0;

  constructor(limit, expected) {
    if (expected > limit) throw "limit";
    this.limit = limit;
    this.expected = expected;
  }

  push(chunk) {
    this.bytes += chunk.byteLength;
    if (this.bytes > this.limit) throw "limit";
    this.chunks.push(new Blob([chunk]));
  }

  blob() {
    if (this.expected !== null && this.expected !== this.bytes) throw "archive";
    return new Blob(this.chunks);
  }
}

// streamarchive's low-level Emscripten interface: seek within a local Blob,
// rather than copying even the compressed archive into WebAssembly memory.
// Asyncify permits exactly one outstanding ccall. Decoder serializes requests.
async function openStream(file) {
  const { default: create } = await import("./lib/wasm/streamarchive.js");
  const wasm = await create();
  let offset = 0, current = 0, context = 0;
  wasm.streamarchive_read = async (_, pointer, capacity) => {
    const bytes = await file.slice(offset, offset + capacity).arrayBuffer();
    wasm.HEAPU8.set(new Uint8Array(bytes), pointer);
    offset += bytes.byteLength;
    return bytes.byteLength;
  };
  wasm.streamarchive_seek = (_, distance, whence) => {
    const position = [0, offset, file.size][whence] + distance;
    if (!Number.isSafeInteger(position) || position < 0 || position > file.size) return -1;
    offset = position;
    return offset;
  };

  async function call(name, arg) {
    const args = arg === undefined ? [context] : [context, arg];
    const status = await wasm.ccall(name, "number", args.map(() => "number"), args, { async: true });
    if (wasm.HEAPU8.byteLength > 256 * 1024 ** 2 ||
        Number(wasm._sa_position_uncompressed(context)) > 4 * 1024 ** 3) throw "limit";
    if (status < 0 && !(name === "sa_read_next_header" && status === -1)) {
      const error = wasm.UTF8ToString(wasm._sa_error_string(context));
      throw /encrypt|passphrase/i.test(error) ? "encrypted" : "archive";
    }
    return status;
  }

  function close() {
    if (context) wasm._sa_destroy_context(context);
    context = current = offset = 0;
  }

  async function next() {
    if (!context) {
      context = wasm._sa_create_context(0);
      if (!context) throw "limit";
      await call("sa_open", 1);
    }
    if (await call("sa_read_next_header") === -1) return false;
    if (wasm._sa_entry_is_encrypted(context)) throw "encrypted";
    current++;
    return true;
  }

  function size() {
    return wasm._sa_entry_size_is_set(context) ? Number(wasm._sa_entry_size(context)) : null;
  }

  return {
    close,
    async list(extensions) {
      const index = new Index(extensions);
      while (await next()) {
        // libarchive's raw fallback accepts arbitrary bytes, not just archives.
        if (wasm.UTF8ToString(wasm._sa_format_name(context)) === "raw") throw "archive";
        const pointer = wasm._sa_entry_pathname(context) || wasm._sa_entry_pathname_raw(context);
        index.add(wasm.UTF8ToString(pointer), size(),
          wasm._sa_entry_is_file(context) && !wasm._sa_entry_hardlink_raw(context));
      }
      close();
      return { entries: index.entries };
    },
    async read(index, limit) {
      // Solid archives may require decoding earlier blocks. Continue from the
      // last requested entry for forward reads; rewind only for a backward jump.
      if (index <= current) close();
      while (current < index) {
        if (!await next()) throw "archive";
      }
      const output = new Output(limit, size());
      const pointer = wasm._sa_get_output_buffer_ptr(context);
      for (;;) {
        const length = await call("sa_read_data", 0);
        if (!length) return output.blob();
        output.push(wasm.HEAPU8.subarray(pointer, pointer + length));
      }
    },
  };
}

let archive;
self.onmessage = async ({ data: { file, index, extensions, limit } }) => {
  try {
    if (file) {
      archive?.close?.();
      const zip = extension(file.name) === ".zip";
      // Neither decoder reads the file until list() or read().
      try {
        archive = await (zip ? openZip(file) : openStream(file));
      } catch {
        throw "decoder";
      }
      if (zip && index) await archive.list(extensions);
    }
    const value = index ? await archive.read(index, limit) : await archive.list(extensions);
    self.postMessage({ value });
  } catch (error) {
    self.postMessage({ error: typeof error === "string" ? error : "archive" });
  }
};
