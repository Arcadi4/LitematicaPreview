import { download } from "./download.js"

const compilerRoot = "../__COMPILER_HASH__/"
const compilerBytes = __COMPILER_BYTES__

let viewer
let compilerFault

function installCompiler(compile) {
  globalThis.lpShaderPanic = message => {
    compilerFault = new Error(message)
  }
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
}

self.onmessageerror = () => self.postMessage({ kind: "message" })
self.onmessage = async ({ data }) => {
  let kind = "download"
  try {
    const [file, values, maxWorkgroupBytes, viewerModule, reload] = data
    if (!viewer) {
      const [glslang, wasmBinary, module] = await Promise.all([
        import(compilerRoot + "glslang.js"),
        download(compilerRoot + "glslang.wasm", compilerBytes, reload),
        import("./viewer.js"),
      ])
      kind = "start"
      const { compile } = await glslang.default({ wasmBinary })
      installCompiler(compile)
      await module.default({ module_or_path: viewerModule })
      viewer = module
    }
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
    if (kind === "download" && error?.reason) {
      self.postMessage({ kind, ...error })
      return
    }
    const cause = compilerFault ?? error
    const message = String(cause?.message ?? cause).slice(0, 4096)
    if (kind === "compile" && typeof cause === "string") kind = "pack"
    self.postMessage({ kind, message })
  }
}
