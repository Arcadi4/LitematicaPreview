import { readFileSync } from "node:fs"

type Comparison = {
  metric: string
  base: number | null
  head: number | null
  estimate: number | null
  relative?: boolean
  verdict_kind?: string
}

type Series = {
  case: string
  primary: Comparison
  secondaries?: Comparison[]
  pairs?: number
}

// strobe's result.v1.json defines this shape.
const result = JSON.parse(readFileSync(process.argv[2], "utf8")) as { series?: Series[] }
const series = result.series ?? []
if (!series.length) {
  console.error("perf/comment: result.json has no series")
  process.exit(1)
}

const metric = (s: Series, name: string) =>
  [s.primary, ...(s.secondaries ?? [])].find((c) => c?.metric === name)

const order: Record<string, number> = { worse: 0, better: 1, unclear: 2, same: 3, refused: 4 }
const rank = (s: Series) => {
  const kinds = [s.primary, ...(s.secondaries ?? [])].map((c) => c?.verdict_kind ?? "untested")
  return Math.min(...kinds.map((k) => order[k] ?? 5))
}

const rows = [...series].sort((a, b) => rank(a) - rank(b))
const regressions = rows.filter((s) => rank(s) === 0).length
const wins = rows.filter((s) => rank(s) === 1).length
const heading = regressions
  ? `### Load performance — ⚠️ ${regressions} regression${regressions === 1 ? "" : "s"}`
  : wins
    ? "### Load performance — ✅ improved"
    : "### Load performance — no measurable change"

const duration = (ms: number) =>
  ms >= 1000 ? `${(ms / 1000).toFixed(2)} s` : `${ms.toFixed(0)} ms`

const memory = (mb: number) =>
  mb >= 1024 ? `${(mb / 1024).toFixed(2)} GB` : `${mb.toFixed(0)} MB`

const cell = (c: Comparison | undefined, format: (value: number) => string) => {
  if (!c || c.base == null || c.head == null) return "—"
  if (c.estimate == null || c.relative === false) return `${format(c.base)} → ${format(c.head)}`
  const value = c.estimate * 100
  const digits = Math.abs(value) >= 10 ? 0 : Math.abs(value) >= 0.1 ? 1 : 3
  const sign = value < 0 ? "−" : value > 0 ? "+" : ""
  const change = `${sign}${Math.abs(value).toFixed(digits)}%`
  const moved = c.verdict_kind === "better" || c.verdict_kind === "worse"
  const text = `${format(c.base)} → ${format(c.head)} (${moved ? `**${change}**` : change})`
  return c.verdict_kind === "worse" ? `${text} ⚠️` : text
}

const pairs = [...new Set(rows.map((s) => s.pairs).filter((n): n is number => typeof n === "number"))]
const pairText =
  pairs.length === 0
    ? "no pairs"
    : pairs.length === 1
      ? `${pairs[0]} pairs each`
      : `${pairs.at(0)}–${pairs.at(-1)} pairs`

console.log(heading)
console.log("")
console.log("| Workload | CPU time | First geometry | Peak memory |")
console.log("|---|---:|---:|---:|")
for (const s of rows) {
  console.log(
    `| **${s.case}** | ${cell(metric(s, "cpu.work"), duration)} | ${cell(
      metric(s, "metric.first_batch_us"),
      (us) => duration(us / 1000),
    )} | ${cell(metric(s, "memory.peak"), memory)} |`,
  )
}
console.log("")
console.log(`${pairText} · full report below`)
