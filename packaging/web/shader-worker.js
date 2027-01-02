import { download } from "./download.js"

const compilerRoot = "../__COMPILER_HASH__/"
const compilerBytes = __COMPILER_BYTES__
const stages = [0, 4, 5] // vertex, fragment, compute
const vulkan11 = 0x401000
const spirv13 = 0x10300

let viewer
let compilerFault

class ShaderError extends Error {
  name = "ShaderError"
}

function compile(compiler, stage, text) {
  if (!Number.isInteger(stage) || stage < 0 || stage >= stages.length) {
    throw new ShaderError(`Invalid shader stage: ${stage}`)
  }
  if (text.includes("\0")) throw new ShaderError("rewritten GLSL contains a NUL byte")

  const src = compiler.stringToNewUTF8(text)
  if (!src) throw new Error("Failed to allocate GLSL source")
  let empty = 0
  try {
    empty = compiler.stringToNewUTF8("")
    if (!empty) throw new Error("Failed to allocate empty GLSL string")
    // glslang-wasm 1.2.2: the viewer already supplies #version and expands includes.
    const log = compiler._check(
      src, empty, stages[stage], 2, 100, 1, 0, empty,
      vulkan11, spirv13, 1, 0, 1, 0, // link, don't force version, emit SPIR-V, no auto-map
    )
    const length = compiler._spirvLength()
    if (!length) throw new ShaderError(compiler.UTF8ToString(log) || "glslang emitted no SPIR-V")
    // The next check overwrites this module-owned buffer.
    const start = compiler._spirvData() / 4
    return compiler.HEAPU32.slice(start, start + length)
  } finally {
    if (empty) compiler._free(empty)
    compiler._free(src)
  }
}

function installCompiler(compiler) {
  if (!compiler._initialize()) throw new Error("glslang initialization failed")
  globalThis.lpShaderPanic = message => {
    compilerFault = new Error(message)
  }
  globalThis.lpCompile = (stage, text) => {
    if (compilerFault) throw compilerFault
    try {
      return compile(compiler, stage, text)
    } catch (error) {
      // Rust can catch shader diagnostics, but a trap requires a fresh worker.
      if (!(error instanceof ShaderError)) {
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
    // The viewer encodes the selected dimension and profile values together.
    const [file, settings, maxWorkgroupBytes, viewerModule, reload] = data
    if (!viewer) {
      const [glslang, wasmBinary, module] = await Promise.all([
        import(compilerRoot + "glslang.js"),
        download(compilerRoot + "glslang.wasm", compilerBytes, reload),
        import("./viewer.js"),
      ])
      kind = "start"
      // glslang-wasm 1.2.2 ignores wasmBinary and would fetch the file again.
      const compiled = await WebAssembly.compile(wasmBinary)
      installCompiler(await glslang.default({
        instantiateWasm(imports, receiveInstance) {
          receiveInstance(new WebAssembly.Instance(compiled, imports))
        },
      }))
      await module.default({ module_or_path: viewerModule })
      viewer = module
    }
    kind = "read"
    const bytes = new Uint8Array(await file.arrayBuffer())
    kind = "compile"
    const result = viewer.compile_shader_pack(
      file.name.replace(/\.zip$/i, ""),
      bytes,
      settings,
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
