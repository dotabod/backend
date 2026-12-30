import { mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { cpus, loadavg, release } from 'node:os'
import path from 'node:path'
import { setTimeout as sleep } from 'node:timers/promises'
import { parseArgs } from 'node:util'

import { containerState, cpuNanoseconds, inspectImage, programSize } from './docker.js'
import { dotaLoad } from './loads/dota.js'
import type { Load, Work } from './loads/load.js'
import { chatLoad, eventsLoad, steamLoad } from './loads/twitch.js'
import { suites } from './scenarios/index.js'
import type { Suite } from './scenarios/index.js'
import { readVersion, SERVICES } from './versions.js'
import type { Service, Version } from './versions.js'
import { closeWorldsOnExit, startWorld, until } from './world.js'
import type { World } from './world.js'

const MIB = 2 ** 20
const LIMITS = { cpus: 1, memoryMb: 1024 }
const SECONDS = { afterLoad: 4, idle: 8, saturated: 8, settle: 4, usual: 20, warmUp: 8 }
/** Enough work to compile the code that matters before anything is measured. */
const WARM_UP_FACTOR = 4

const LOADS = new Map<Service, Load>([
  ['dota', dotaLoad],
  ['steam', steamLoad],
  ['twitch-chat', chatLoad],
  ['twitch-events', eventsLoad],
])

interface Round {
  afterAnonymous: number
  afterRss: number
  busyCpu: number
  busyCpuPerUnit: number
  idleCpu: number
  p50: number
  p99: number
  startAnonymous: number
  startMs: number
  startRss: number
  throughput: number
  usualAnonymous: number
  usualCpu: number
  usualCpuPerUnit: number
  usualRss: number
}

interface Contestant {
  name: string
  /** Bytes of the program itself, if the version names it. */
  program: number | null
  rounds: Round[]
  version: Version
}

/** The rows of the table: what they show, their title and how many digits matter. */
const ROWS: [keyof Round, string, number][] = [
  ['startMs', 'Start until it answers, ms', 0],
  ['idleCpu', 'Idle CPU, % of a core', 2],
  ['usualCpu', 'CPU at production load, % of a core', 2],
  ['usualCpuPerUnit', 'CPU per unit at production load, µs', 1],
  ['busyCpuPerUnit', 'CPU per unit when saturated, µs', 1],
  ['p50', 'Latency p50 at production load, ms', 2],
  ['p99', 'Latency p99 at production load, ms', 2],
  ['throughput', 'Throughput when saturated, units/s', 0],
  ['busyCpu', 'CPU while saturated, % of a core', 0],
  ['startRss', 'Memory after start, RSS MiB', 1],
  ['startAnonymous', 'Memory after start, anonymous MiB', 1],
  ['usualRss', 'Memory at production load, RSS MiB', 1],
  ['usualAnonymous', 'Memory at production load, anonymous MiB', 1],
  ['afterRss', 'Memory after saturation, RSS MiB', 1],
  ['afterAnonymous', 'Memory after saturation, anonymous MiB', 1],
]

const readMemory = async ({ name }: World) => {
  const { Pid } = await containerState(name)
  const status = readFileSync(`/proc/${Pid}/status`, 'utf-8')
  const read = (field: string): number => {
    const found = new RegExp(`${field}:\\s+(?<kib>\\d+)`, 'u').exec(status)?.groups?.kib
    return Number(found) / 1024
  }
  return { anonymous: read('RssAnon'), rss: read('VmRSS') }
}

const percentile = (values: number[], share: number): number =>
  values.toSorted((left, right) => left - right)[
    Math.min(values.length - 1, Math.floor(values.length * share))
  ]
const median = (values: number[]): number => {
  const sorted = values.toSorted((left, right) => left - right)
  const middle = Math.floor(sorted.length / 2)
  return sorted.length % 2 === 1 ? sorted[middle] : (sorted[middle - 1] + sorted[middle]) / 2
}

/** Runs some work and returns its CPU time in microseconds and as a share of one core. */
const measureCpu = async <T>({ name }: World, act: () => Promise<T>) => {
  const before = await cpuNanoseconds(name)
  const startedAt = performance.now()
  const result = await act()
  const after = await cpuNanoseconds(name)
  const seconds = (performance.now() - startedAt) / 1000
  const micros = (after - before) / 1000
  return { micros, percent: micros / seconds / 1e4, result, seconds }
}

const measureRound = async (
  service: Service,
  version: Version,
  suite: Suite,
  load: Load
): Promise<{ program: number | null; round: Round }> => {
  const world = await startWorld({ ...LIMITS, seed: load.seed, service, version })
  try {
    world.fakes.recorder.enabled = false
    await suite.prepare?.(world)
    const startMs = await world.start(async () => await suite.isReady(world.host))
    await until('the service to settle', () => (suite.isSettled(world.fakes) ? true : null))
    await sleep(SECONDS.settle * 1000)
    const start = await readMemory(world)
    const program =
      version.binary === undefined ? null : await programSize(world.name, version.binary)

    const driver = await load.connect(world)
    await driver.pace(load.rate * WARM_UP_FACTOR, SECONDS.warmUp)
    await sleep(SECONDS.settle * 1000)
    const idle = await measureCpu(world, async () => {
      await sleep(SECONDS.idle * 1000)
    })

    const memory: Awaited<ReturnType<typeof readMemory>>[] = []
    const sample = setInterval(() => {
      const read = async (): Promise<void> => {
        memory.push(await readMemory(world))
      }
      void read()
    }, 1000)
    const usual = await measureCpu(
      world,
      async (): Promise<Work> => await driver.pace(load.rate, SECONDS.usual)
    )
    clearInterval(sample)
    const busy = await measureCpu(
      world,
      async (): Promise<Work> => await driver.saturate(SECONDS.saturated)
    )
    await driver.close()
    await sleep(SECONDS.afterLoad * 1000)
    const after = await readMemory(world)
    const round = {
      afterAnonymous: after.anonymous,
      afterRss: after.rss,
      busyCpu: busy.percent,
      busyCpuPerUnit: busy.micros / busy.result.units,
      idleCpu: idle.percent,
      p50: percentile(usual.result.latencies, 0.5),
      p99: percentile(usual.result.latencies, 0.99),
      startAnonymous: start.anonymous,
      startMs,
      startRss: start.rss,
      throughput: busy.result.units / busy.seconds,
      usualAnonymous: median(memory.map(({ anonymous }) => anonymous)),
      usualCpu: usual.percent,
      usualCpuPerUnit: usual.micros / usual.result.units,
      usualRss: median(memory.map(({ rss }) => rss)),
    }
    return { program, round }
  } finally {
    await world.close()
  }
}

const row = (title: string, cells: string[]): string => `| ${title} | ${cells.join(' | ')} |`

/** Below this the clients or the fakes were the limit, and the service could have done more. */
const SATURATED_PERCENT = 90

const describe = (values: number[], digits: number): string => {
  const middle = median(values).toFixed(digits)
  const lowest = Math.min(...values).toFixed(digits)
  const highest = Math.max(...values).toFixed(digits)
  return values.length === 1 ? middle : `${middle} (${lowest}–${highest})`
}

const main = async (): Promise<void> => {
  const { positionals, values } = parseArgs({
    allowPositionals: true,
    options: {
      json: { type: 'string' },
      rounds: { default: '3', type: 'string' },
      versions: { multiple: true, type: 'string' },
    },
  })
  const [name, ...versionNames] = positionals
  const service = SERVICES.find((candidate) => candidate === name)
  const suite = service === undefined ? undefined : suites.get(service)
  const load = service === undefined ? undefined : LOADS.get(service)
  if (service === undefined || suite === undefined || load === undefined) {
    throw new Error('Usage: bench.ts <service> <version>... [--rounds 3] [--json file]')
  }

  const contestants = versionNames.map((versionName): Contestant => ({
    name: versionName,
    program: null,
    rounds: [],
    version: readVersion(versionName, service, values.versions ?? []),
  }))
  for (let round = 0; round < Number(values.rounds); round += 1) {
    // Whoever runs first can find a cooler or busier machine, so the order alternates.
    const order = round % 2 === 0 ? contestants : contestants.toReversed()
    for (const contestant of order) {
      const busyness = loadavg()[0].toFixed(1)
      // oxlint-disable-next-line no-await-in-loop -- Two versions at once would disturb each other.
      const measured = await measureRound(service, contestant.version, suite, load)
      contestant.rounds.push(measured.round)
      contestant.program = measured.program
      console.error(`Round ${round + 1}, ${contestant.name}, load average ${busyness} before it`)
    }
  }

  const sizes = await Promise.all(
    contestants.map(async ({ version }) => {
      const { Size } = await inspectImage(version.image)
      return (Size / MIB).toFixed(0)
    })
  )
  const lines = [
    `### ${service}`,
    '',
    `One unit is one ${load.unit}. Production load is ${load.rate} a second. Medians of ${values.rounds} rounds, with the lowest and highest.`,
    `${cpus()[0].model}, ${cpus().length} threads, ${process.arch}, kernel ${release()}. Each version had ${LIMITS.cpus} CPU and ${LIMITS.memoryMb} MiB.`,
    '',
    row('', versionNames),
    row(
      '---',
      versionNames.map(() => '---:')
    ),
    ...ROWS.map(([metric, title, digits]) =>
      row(
        title,
        contestants.map(({ rounds }) => {
          const text = describe(
            rounds.map((round) => round[metric]),
            digits
          )
          const isLimited = median(rounds.map(({ busyCpu }) => busyCpu)) < SATURATED_PERCENT
          return metric === 'throughput' && isLimited ? `at least ${text}` : text
        })
      )
    ),
    row('Image, MiB', sizes),
    row(
      'Program, MiB',
      contestants.map(({ program }) => (program === null ? '-' : (program / MIB).toFixed(2)))
    ),
  ]
  console.log(lines.join('\n'))
  if (values.json !== undefined) {
    const results = contestants.map(({ name: label, program, rounds }) => ({
      label,
      program,
      rounds,
    }))
    mkdirSync(path.dirname(values.json), { recursive: true })
    writeFileSync(values.json, JSON.stringify({ results, service }, null, 2))
  }
}

closeWorldsOnExit()
await main()
process.stdout.write('', () => {
  process.exit()
})
