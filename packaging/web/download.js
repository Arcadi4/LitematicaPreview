// Fetch exposes decoded bytes. Content-Length can describe a compressed response.
export async function download(url, size, reload) {
  const controller = new AbortController()
  let timer
  const resetTimeout = () => {
    clearTimeout(timer)
    timer = setTimeout(() => controller.abort(), 30_000)
  }
  self.postMessage([0, size])
  resetTimeout()
  try {
    const response = await fetch(url, {
      cache: reload ? "reload" : "default",
      signal: controller.signal,
    })
    if (!response.ok || !response.body) {
      throw { reason: "http", status: String(response.status) }
    }
    const reader = response.body.getReader()
    const bytes = new Uint8Array(size)
    let received = 0
    let reported = 0
    for (;;) {
      const { done, value } = await reader.read()
      if (done) break
      if (!value.length) continue
      resetTimeout()
      if (value.length > size - received) throw { reason: "oversized" }
      bytes.set(value, received)
      received += value.length
      if (received < size && (!reported || received - reported >= 64 * 1024)) {
        self.postMessage([received, size])
        reported = received
      }
    }
    if (received !== size) throw { reason: "incomplete" }
    self.postMessage([received, size])
    return bytes
  } catch (error) {
    if (controller.signal.aborted) throw { reason: "timeout" }
    if (error?.reason) throw error
    throw { reason: "network", message: error?.message ?? String(error) }
  } finally {
    clearTimeout(timer)
    controller.abort()
  }
}
