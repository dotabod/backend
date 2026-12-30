import { mkdir, writeFile } from 'node:fs/promises'
import { setTimeout as sleep } from 'node:timers/promises'
import { parseArgs } from 'node:util'

import { compareRecordings } from './compare.js'
import type { Entry } from './recorder.js'
import { suites } from './scenarios/index.js'
import type { Suite } from './scenarios/index.js'
import { Stage } from './stage.js'
import type { Scenario } from './stage.js'
import { readVersion, SERVICES } from './versions.js'
import type { Service, Version } from './versions.js'
import { closeWorldsOnExit, startWorld, until } from './world.js'

const SETTLED_MS = 700
// Most of a scenario is waiting, so several fit on a few cores.
const WORLDS_AT_ONCE = 12
/** Keeps the scenarios of one service from all acting in the same moment. */
const START_GAP_MS = 120
const SCENARIOS_PER_WORLD = 20

interface Group {
  name: string
  scenarios: Scenario[]
}

interface Job {
  group: Group
  index: number
  version: Version
}

interface Setup {
  /** Folder for the log of every service. */
  logs?: string
  service: Service
  suite: Suite
}

export interface Run {
  entries: Entry[]
  /** Scenarios that could not finish, with the reason. */
  failures: string[]
}

const describeError = (error: Parameters<typeof String>[0]): string =>
  error instanceof Error ? (error.stack ?? error.message) : String(error)

const runGroup = async (
  { group, index, version }: Job,
  { logs: logFolder, service, suite }: Setup
): Promise<Run> => {
  const { scenarios } = group
  const failures: string[] = []
  const world = await startWorld({
    cpus: 2,
    env: Object.fromEntries(scenarios.flatMap(({ env = {} }) => Object.entries(env))),
    seed: (fakes) => {
      suite.seed(fakes)
      for (const scenario of scenarios) {
        scenario.seed?.(fakes, scenario.name)
      }
    },
    service,
    version,
  })
  try {
    await suite.prepare?.(world)
    await Promise.all(scenarios.map(async ({ name, prepare }) => await prepare?.(world, name)))
    await world.start(async () => await suite.isReady(world.host))
    // Startup work goes on after the service first answers.
    const { recorder } = world.fakes
    await until('the service to settle', () => {
      const isSettled = suite.isSettled(world.fakes)
      return isSettled && Date.now() - recorder.lastAnyAt() > SETTLED_MS ? true : null
    })
    await Promise.all(
      scenarios.map(async (scenario, place) => {
        await sleep(place * START_GAP_MS)
        const stage = new Stage(
          world,
          scenario.name,
          scenario.isStateless === true ? undefined : suite.snapshot
        )
        try {
          await scenario.run(stage)
        } catch (error) {
          failures.push(`${scenario.name}: ${describeError(error)}`)
        } finally {
          stage.close()
        }
      })
    )
    const { ExitCode, Running } = await world.state()
    if (!Running && !scenarios.some(({ stops }) => stops === true)) {
      failures.push(`${group.name}: the service stopped with code ${ExitCode}`)
    }
    const logs = await world.logs()
    if (logFolder !== undefined) {
      await writeFile(`${logFolder}/${group.name}-${index}.log`, logs)
    }
    const refused = logs.match(/^Refused a connection.*$/gmu) ?? []
    return {
      entries: [...world.fakes.recorder.entries],
      failures: [...failures, ...refused, ...world.fakes.failures],
    }
  } finally {
    await world.close()
  }
}

/** Runs the scenarios against each version, several services at a time. */
export const replay = async (
  service: Service,
  versions: Version[],
  isWanted: (scenario: Scenario) => boolean,
  logs?: string
): Promise<Run[]> => {
  const suite = suites.get(service)
  const scenarios = suite?.scenarios.filter(isWanted) ?? []
  if (suite === undefined || scenarios.length === 0) {
    throw new Error(`No matching scenarios for ${service}`)
  }
  const shared = scenarios.filter(({ alone }) => alone !== true)
  const groups: Group[] = scenarios
    .filter(({ alone }) => alone === true)
    .map((scenario) => ({ name: scenario.name, scenarios: [scenario] }))
  if (shared.length > 0) {
    // Many scenarios fit in one service. A few services at once take less time.
    const count = Math.ceil(shared.length / SCENARIOS_PER_WORLD)
    const parts = Array.from({ length: count }, (_, part) => ({
      name: `shared ${part + 1}`,
      scenarios: shared.filter((_scenario, index) => index % count === part),
    }))
    groups.unshift(...parts)
  }
  const runs: Run[] = versions.map(() => ({ entries: [], failures: [] }))
  // Both versions of a group run side by side, so they see the same machine.
  const jobs = groups.flatMap((group) =>
    versions.map((version, index) => ({ group, index, version }))
  )
  const work = async (): Promise<void> => {
    const job = jobs.shift()
    if (job === undefined) {
      return
    }
    const run = runs[job.index]
    try {
      const { entries, failures } = await runGroup(job, { logs, service, suite })
      run.entries.push(...entries)
      run.failures.push(...failures)
    } catch (error) {
      run.failures.push(`${job.group.name}: ${describeError(error)}`)
    }
    await work()
  }
  await Promise.all(Array.from({ length: WORLDS_AT_ONCE }, work))
  return runs
}

const main = async (): Promise<void> => {
  const { positionals, values } = parseArgs({
    allowPositionals: true,
    options: {
      list: { type: 'boolean' },
      logs: { type: 'string' },
      only: { type: 'string' },
      show: { type: 'boolean' },
      slow: { type: 'boolean' },
      versions: { multiple: true, type: 'string' },
    },
  })
  const [name, ...versionNames] = positionals
  const service = SERVICES.find((candidate) => candidate === name)
  if (service === undefined || (versionNames.length !== 2 && values.list !== true)) {
    throw new Error(
      'Usage: replay.ts <service> <version> <version> [--only text] [--slow] [--show] [--logs folder]'
    )
  }
  const { only } = values
  const isWanted = (scenario: Scenario): boolean => {
    if (only === undefined) {
      return scenario.slow !== true || values.slow === true
    }
    return only === 'shared' ? scenario.alone !== true : scenario.name.includes(only)
  }
  if (values.list === true) {
    for (const scenario of suites.get(service)?.scenarios ?? []) {
      console.log(scenario.slow === true ? `${scenario.name} (slow)` : scenario.name)
    }
    return
  }

  const versions = versionNames.map((version) =>
    readVersion(version, service, values.versions ?? [])
  )
  if (values.logs !== undefined) {
    await mkdir(values.logs, { recursive: true })
  }
  const startedAt = Date.now()
  const runs = await replay(service, versions, isWanted, values.logs)
  if (values.show === true) {
    for (const { channel, data, name: output, owner, step, time } of runs[0].entries) {
      console.log(`${owner} › ${step} +${time} ${channel} ${output} ${JSON.stringify(data)}`)
    }
  }
  for (const [index, { entries, failures }] of runs.entries()) {
    console.log(`${versionNames[index]}: ${entries.length} outputs recorded`)
    for (const failure of failures) {
      console.log(`  failed: ${failure}`)
    }
  }
  // Without all scenarios on both sides, most differences would only repeat the failure.
  const isComplete = runs.every(({ failures }) => failures.length === 0)
  const differences = isComplete ? compareRecordings(runs[0].entries, runs[1].entries) : []
  for (const { details, place } of differences) {
    console.log(`${place}\n    ${details.join('\n    ')}`)
  }
  const seconds = Math.round((Date.now() - startedAt) / 1000)
  const outcome = isComplete ? `${differences.length} differences` : 'No comparison'
  console.log(`${outcome} between ${versionNames.join(' and ')} in ${seconds} s`)
  if (differences.length > 0 || !isComplete) {
    process.exitCode = 1
  }
}

if (process.argv[1]?.endsWith('replay.ts')) {
  closeWorldsOnExit()
  await main()
  // Sockets to the stopped services may still be closing.
  process.stdout.write('', () => {
    process.exit()
  })
}
