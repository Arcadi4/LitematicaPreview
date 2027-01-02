import { bench, cli, type Context } from "@hona/strobe"

const exe = process.platform === "win32" ? ".exe" : ""
const load = (fixture: string) => ({
  primary: "cpu.work",
  metrics: ["memory.peak", "metric.first_batch_us"],
  run: (ctx: Context<unknown>) => ctx.exec(`target/release/perf-load${exe} "${fixture}" --threads 2`),
})

export default bench({
  targets: { load: cli() },
  cases: {
    Concrete: load("fixtures/pressure/Concrete.litematic"),
    Atrium: load("fixtures/pressure/Atrium.litematic"),
    Cottage: load("fixtures/demos/中世纪小屋 by Linvin_.litematic"),
  },
})
