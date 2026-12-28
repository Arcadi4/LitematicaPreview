// Fetch exposes decoded bytes. Content-Length can describe a compressed response.
const packSize = __PACK_ZIP_BYTES__

function transfer(bytes) {
  self.postMessage(bytes, [bytes.buffer])
}

async function downloadPack(reload) {
  self.postMessage([0, packSize])
  const response = await fetch("./pack.zip", { cache: reload ? "reload" : "default" })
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
}

let mesh
self.onmessage = async ({ data }) => {
  try {
    // The download runs independently so cancelling a mesh never restarts the fetch.
    if (data === "pack" || data === "reload-pack") {
      await downloadPack(data === "reload-pack")
      return
    }
    if (!mesh) {
      const viewer = await import("./viewer.js")
      await viewer.default()
      mesh = viewer.mesh
    }
    const [bytes, vanilla, overlay, maxSide, needBounds] = data
    mesh(bytes, vanilla, overlay, maxSide, needBounds, transfer)
  } catch (error) {
    // mesh throws an Error for a bad vanilla archive, strings for input failures.
    self.postMessage(mesh && error?.constructor === Error ? error : String(error))
  }
}
