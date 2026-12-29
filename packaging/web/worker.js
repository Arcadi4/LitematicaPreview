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
      throw new Error(`Unable to download textures (HTTP ${response.status}).`)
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
        throw new Error("The texture archive is larger than expected.")
      }
      bytes.set(value, received)
      received += value.length
      if (received < packSize && (!reported || received - reported >= 64 * 1024)) {
        self.postMessage([received, packSize])
        reported = received
      }
    }
    if (received !== packSize) throw new Error("The texture download is incomplete.")
    self.postMessage([received, packSize])
    transfer(bytes)
  } catch (error) {
    if (controller.signal.aborted) throw new Error("The texture download timed out.")
    throw error
  } finally {
    clearTimeout(timer)
  }
}

async function readFile(blob, kind) {
  if (!blob) return undefined
  try {
    return new Uint8Array(await blob.arrayBuffer())
  } catch {
    const file = kind === "model" ? "schematic" : "texture pack"
    throw { kind, message: `Could not read the ${file}. Choose the file again.` }
  }
}

let mesh
self.onmessage = async ({ data }) => {
  try {
    if (data.kind === "download") {
      await downloadPack(data.reload)
      return
    }
    if (data.kind !== "mesh") throw new Error("Unknown preview worker request.")
    if (!mesh) {
      const viewer = await import("./viewer.js")
      await viewer.default()
      mesh = viewer.mesh
    }
    const model = await readFile(data.model, "model")
    const overlay = data.clearOverlay ? new Uint8Array() : await readFile(data.overlay, "overlay")
    mesh(model, data.vanilla, overlay, data.maxSide, data.needBounds, transfer)
  } catch (error) {
    const kind = data.kind === "download" ? "download" : error?.kind ?? "worker"
    self.postMessage({ kind, message: error?.message ?? String(error) })
  }
}
