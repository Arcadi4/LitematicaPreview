import { download } from "./download.js"

const packSize = __PACK_ZIP_BYTES__

function transfer(bytes) {
  self.postMessage(bytes, [bytes.buffer])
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
let pending, resume
async function nextFocus(wait) {
  if (!wait) await new Promise(resolve => setTimeout(resolve, 0))
  if (wait && !pending) await new Promise(resolve => { resume = resolve })
  const next = pending
  pending = resume = undefined
  return next
}

self.onmessage = async ({ data }) => {
  try {
    if (data.kind === "focus") {
      pending = [data.regions, data.focus, data.distance]
      resume?.()
      return
    }
    if (data.kind === "download") {
      const bytes = await download("./pack.zip", packSize, data.reload)
      // Reuse an immutable Blob without cloning the archive on the UI thread.
      self.postMessage(new Blob([bytes]))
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
    if (data.regions) {
      await viewer.mesh_world(data.regions, data.focus, data.distance, vanilla, overlay,
        data.maxSide, data.shader, transfer, nextFocus)
      return
    }
    viewer.mesh(model, vanilla, overlay, data.maxSide, data.needBounds, data.shader, transfer)
  } catch (error) {
    const kind = data.kind === "download" ? "download" : error?.kind ?? "worker"
    if (error instanceof WebAssembly.RuntimeError) {
      self.postMessage({ kind, reason: "wasmTrap" })
    } else if (error?.reason) {
      self.postMessage({ kind, ...error })
    } else {
      self.postMessage({ kind, message: error?.message ?? String(error) })
    }
  }
}
