// The viewer cannot draw until its WASM has arrived. This device only owns the loading mark.
export async function lightEmblem(canvas, signal) {
  const [adapter, source] = await Promise.all([
    navigator.gpu.requestAdapter({ powerPreference: "low-power" }),
    fetch("./emblem.wgsl", { signal }).then(response => {
      if (!response.ok) throw new Error(`Loading material: HTTP ${response.status}`);
      return response.text();
    }),
  ]);
  if (!adapter || signal.aborted) return;
  const device = await adapter.requestDevice();
  if (signal.aborted) return device.destroy();
  let frame, ctx;
  const stop = () => {
    cancelAnimationFrame(frame);
    canvas.hidden = true;
    ctx?.unconfigure();
    device.destroy();
  };
  signal.addEventListener("abort", stop, { once: true });
  try {
    const format = navigator.gpu.getPreferredCanvasFormat();
    const module = device.createShaderModule({ code: source });
    const pipeline = await device.createRenderPipelineAsync({
      layout: "auto",
      vertex: { module, entryPoint: "mark_vertex" },
      fragment: { module, entryPoint: "mark_fragment", targets: [{ format }] },
    });
    if (signal.aborted) return;
    ctx = canvas.getContext("webgpu");
    // Supersample the fine bevels even on a 1x display.
    canvas.width = canvas.height = 320;
    ctx.configure({ device, format, alphaMode: "premultiplied" });
    const uniform = () => device.createBuffer({ size: 16, usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST });
    const globals = uniform();
    const light = uniform();
    device.queue.writeBuffer(globals, 0, new Float32Array([canvas.width, canvas.height, 1, 0]));
    const group = device.createBindGroup({
      layout: pipeline.getBindGroupLayout(0),
      entries: [
        { binding: 0, resource: { buffer: globals } },
        { binding: 3, resource: { buffer: light } },
      ],
    });
    const motion = matchMedia("(prefers-reduced-motion: reduce)");
    const scheme = matchMedia("(prefers-color-scheme: dark)");
    const theme = document.documentElement.style.colorScheme;
    const params = new Float32Array([-60, -64, 0, 0]);
    const start = performance.now();
    let pointer;
    let last = -Infinity;
    window.addEventListener("pointermove", event => {
      if (motion.matches) return;
      const rect = canvas.getBoundingClientRect();
      const x = (event.clientX - rect.left) / rect.width - 0.5;
      const y = (event.clientY - rect.top) / rect.height - 0.5;
      pointer = Math.hypot(x, y) < 0.55 ? [x * 170, y * 120 - 35] : null;
    }, { signal });
    document.addEventListener("pointerleave", () => { pointer = null; }, { signal });
    function draw(now) {
      if (signal.aborted) return;
      if (!motion.matches) frame = requestAnimationFrame(draw);
      if (now - last < 30) return;
      const t = (now - start) / 1000;
      const approach = motion.matches ? 1 : 1 - Math.exp((last - now) / 240);
      const x = motion.matches ? -60 : pointer?.[0] ?? 72 * Math.sin(t * 0.65 - 1);
      const y = motion.matches ? -64 : pointer?.[1] ?? -64;
      params[0] += (x - params[0]) * approach;
      params[1] += (y - params[1]) * approach;
      params[2] = Number(theme ? theme === "dark" : scheme.matches);
      last = now;
      device.queue.writeBuffer(light, 0, params);
      const encoder = device.createCommandEncoder();
      const pass = encoder.beginRenderPass({
        colorAttachments: [{ view: ctx.getCurrentTexture().createView(), loadOp: "clear", storeOp: "store" }],
      });
      pass.setPipeline(pipeline);
      pass.setBindGroup(0, group);
      pass.draw(3);
      pass.end();
      device.queue.submit([encoder.finish()]);
      canvas.hidden = false;
    }
    function refresh() {
      cancelAnimationFrame(frame);
      last = -Infinity;
      draw(performance.now());
    }
    motion.addEventListener("change", refresh, { signal });
    scheme.addEventListener("change", refresh, { signal });
    draw(start);
    device.lost.then(() => {
      cancelAnimationFrame(frame);
      canvas.hidden = true;
    });
  } catch (error) {
    stop();
    throw error;
  }
}
