// Fetch exposes decoded bytes. Content-Length can describe a compressed response.
const packSize = __PACK_ZIP_BYTES__

function transfer(bytes) {
  self.postMessage(bytes, [bytes.buffer])
}

async function downloadPack(reload) {
  const controller = new AbortController()
  let timer
  const resetTimeout = () => {
    clearTimeout(timer)
    timer = setTimeout(() => controller.abort(), 30_000)
  }
  self.postMessage([0, packSize])
  resetTimeout()
  try {
    const response = await fetch("./pack.zip", {
      cache: reload ? "reload" : "default",
      signal: controller.signal,
    })
    if (!response.ok || !response.body) {
      throw { reason: "http", status: String(response.status) }
    }
    const reader = response.body.getReader()
    const bytes = new Uint8Array(packSize)
    let received = 0
    let reported = 0
    for (;;) {
      const { done, value } = await reader.read()
      if (done) break
      if (!value.length) continue
      resetTimeout()
      if (value.length > packSize - received) {
        throw { reason: "oversized" }
      }
      bytes.set(value, received)
      received += value.length
      if (received < packSize && (!reported || received - reported >= 64 * 1024)) {
        self.postMessage([received, packSize])
        reported = received
      }
    }
    if (received !== packSize) throw { reason: "incomplete" }
    self.postMessage([received, packSize])
    // Reuse an immutable Blob without cloning the archive on the UI thread.
    self.postMessage(new Blob([bytes]))
  } catch (error) {
    if (controller.signal.aborted) throw { reason: "timeout" }
    throw error
  } finally {
    clearTimeout(timer)
  }
}

async function readFile(blob, kind) {
  if (!blob) return undefined
  try {
    return new Uint8Array(await blob.arrayBuffer())
  } catch (error) {
    throw { kind, reason: "read", message: error.message }
  }
}

let viewer
self.onmessage = async ({ data }) => {
  try {
    if (data.kind === "download") {
      await downloadPack(data.reload)
      return
    }
    if (data.kind !== "mesh" && data.kind !== "materials") {
      throw { reason: "unknownRequest" }
    }
    if (!viewer) {
      const module = await import("./viewer.js")
      await module.default({ module_or_path: data.module })
      viewer = module
    }
    viewer.set_worker_language(data.chinese)
    const model = await readFile(data.model, "model")
    const vanilla = await readFile(data.vanilla, "vanilla")
    if (data.kind === "materials") {
      transfer(viewer.materials(model, vanilla))
      return
    }
    const overlay = data.clearOverlay ? new Uint8Array() : await readFile(data.overlay, "overlay")
    viewer.mesh(model, vanilla, overlay, data.maxSide, data.needBounds, data.shader, transfer)
  } catch (error) {
    const kind = data.kind === "download" ? "download" : error?.kind ?? "worker"
    if (error instanceof WebAssembly.RuntimeError) {
      self.postMessage({ kind, reason: "wasmTrap" })
    } else if (error?.reason) {
      self.postMessage({ kind, ...error })
    } else {
      const reason = kind === "download" ? "network" : undefined
      self.postMessage({ kind, reason, message: error?.message ?? String(error) })
    }
  }
}
