const compilerRoot = "../__COMPILER_HASH__/"
// Fetch delivers decoded bytes, even when Content-Length describes compressed data.
const compilerBytes = __COMPILER_BYTES__

async function downloadCompiler() {
  const controller = new AbortController()
  let timer
  function resetTimeout() {
    clearTimeout(timer)
    timer = setTimeout(() => controller.abort(), 30_000)
  }
  self.postMessage([0, compilerBytes])
  resetTimeout()
  try {
    const response = await fetch(compilerRoot + "glslang.wasm", { signal: controller.signal })
    if (!response.ok || !response.body) throw new Error(`HTTP ${response.status}`)
    const reader = response.body.getReader()
    const bytes = new Uint8Array(compilerBytes)
    let received = 0
    let reported = 0
    for (;;) {
      const { done, value } = await reader.read()
      if (done) break
      if (!value.length) continue
      resetTimeout()
      if (value.length > compilerBytes - received) throw new Error("Oversized glslang.wasm")
      bytes.set(value, received)
      received += value.length
      if (received < compilerBytes && (!reported || received - reported >= 64 * 1024)) {
        self.postMessage([received, compilerBytes])
        reported = received
      }
    }
    if (received !== compilerBytes) throw new Error("Incomplete glslang.wasm")
    self.postMessage([received, compilerBytes])
    return bytes
  } finally {
    clearTimeout(timer)
    controller.abort()
  }
}

let viewer
let compilerFault
async function initialize(viewerModule) {
  const [glslang, wasmBinary, module] = await Promise.all([
    import(compilerRoot + "glslang.js"),
    downloadCompiler(),
    import("./viewer.js"),
  ])
  const { compile } = await glslang.default({ wasmBinary })
  globalThis.lpCompile = (stage, text) => {
    if (compilerFault) throw compilerFault
    try {
      return compile(stage, text)
    } catch (error) {
      if (!(error instanceof Error) || error.name !== "ShaderError") {
        compilerFault = error instanceof Error ? error : new Error(String(error))
      }
      throw error
    }
  }
  await module.default({ module_or_path: viewerModule })
  viewer = module
}

self.onmessageerror = () => self.postMessage({ kind: "message" })
self.onmessage = async ({ data }) => {
  let kind = "download"
  try {
    const [file, values, maxWorkgroupBytes, viewerModule] = data
    if (!viewer) await initialize(viewerModule)
    kind = "read"
    const bytes = new Uint8Array(await file.arrayBuffer())
    kind = "compile"
    const result = viewer.compile_shader_pack(
      file.name.replace(/\.zip$/i, ""),
      bytes,
      values,
      maxWorkgroupBytes,
    )
    if (compilerFault) throw compilerFault
    self.postMessage(result, [result.buffer])
  } catch (error) {
    const cause = compilerFault ?? error
    const message = String(cause?.message ?? cause).slice(0, 4096)
    if (kind === "compile" && typeof cause === "string") kind = "pack"
    self.postMessage({ kind, message })
  }
}
