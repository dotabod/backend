import { mkdir, writeFile } from 'node:fs/promises'
import { setTimeout as sleep } from 'node:timers/promises'
import { parseArgs } from 'node:util'

import { compareRecordings } from './compare.js'
import type { Difference } from './compare.js'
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
const GROUPS_AT_ONCE = 6
/** Keeps the scenarios of one service from all acting in the same moment. */
const START_GAP_MS = 120
const SCENARIOS_PER_WORLD = 20

interface Group {
  name: string
  scenarios: Scenario[]
}

/** What both versions did in one group. */
interface Result {
  differences: Difference[]
  group: Group
  /** Differences that did not come back when the group ran again. */
  once: Difference[]
  runs: Run[]
}

interface Setup {
  /** Folder for the log of every service. */
  logs?: string
  service: Service
  suite: Suite
  versions: Version[]
}

interface Run {
  entries: Entry[]
  /** Scenarios that could not finish, with the reason. */
  failures: string[]
}

const describeError = (error: Parameters<typeof String>[0]): string =>
  error instanceof Error ? (error.stack ?? error.message) : String(error)

const runGroup = async (
  group: Group,
  index: number,
  { logs: logFolder, service, suite, versions }: Setup
): Promise<Run> => {
  const { scenarios } = group
  const failures: string[] = []
  const world = await startWorld({
    cpus: 2,
    memoryMb: suite.memoryMb,
    env: Object.fromEntries(scenarios.flatMap(({ env = {} }) => Object.entries(env))),
    seed: (fakes) => {
      suite.seed(fakes)
      for (const scenario of scenarios) {
        scenario.seed?.(fakes, scenario.name)
      }
    },
    service,
    version: versions[index],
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

const splitScenarios = (scenarios: Scenario[]): Group[] => {
  const alone = scenarios.filter((scenario) => scenario.alone === true)
  const shared = scenarios.filter((scenario) => scenario.alone !== true)
  // Many scenarios fit in one service. A few services at once take less time.
  const count = Math.ceil(shared.length / SCENARIOS_PER_WORLD)
  const parts = Array.from({ length: count }, (_, part) => ({
    name: `shared ${part + 1}`,
    scenarios: shared.filter((_scenario, index) => index % count === part),
  }))
  return [...parts, ...alone.map((scenario) => ({ name: scenario.name, scenarios: [scenario] }))]
}

/** Runs a group with both versions side by side, so that they see the same machine. */
const compareGroup = async (group: Group, setup: Setup): Promise<Result> => {
  const runs = await Promise.all(
    setup.versions.map(async (_, index): Promise<Run> => {
      try {
        return await runGroup(group, index, setup)
      } catch (error) {
        return { entries: [], failures: [`${group.name}: ${describeError(error)}`] }
      }
    })
  )
  // Without all scenarios on both sides, most differences would only repeat the failure.
  const isComplete = runs.every(({ failures }) => failures.length === 0)
  const differences = isComplete ? compareRecordings(runs[0].entries, runs[1].entries) : []
  return { differences, group, once: [], runs }
}

/** Compares several groups at a time. */
const compareGroups = async (groups: Group[], setup: Setup): Promise<Result[]> => {
  const atOnce = setup.suite.groupsAtOnce ?? GROUPS_AT_ONCE
  const waiting = [...groups]
  const results: Result[] = []
  const work = async (): Promise<void> => {
    const group = waiting.shift()
    if (group !== undefined) {
      results.push(await compareGroup(group, setup))
      await work()
    }
  }
  await Promise.all(Array.from({ length: atOnce }, work))
  return results
}

/**
 * Compares everything, and then the groups with differences once more. On a busy machine two
 * things that happen together can change places. That does not repeat, but a real difference does.
 */
const replay = async (scenarios: Scenario[], setup: Setup): Promise<Result[]> => {
  const results = await compareGroups(splitScenarios(scenarios), setup)
  const doubtful = results.filter(({ differences }) => differences.length > 0)
  const repeated = await compareGroups(
    doubtful.map(({ group }) => group),
    setup
  )
  return results.map((first) => {
    const second = repeated.find(({ group }) => group === first.group)
    if (second === undefined) {
      return first
    }
    const places = new Set(second.differences.map(({ place }) => place))
    return {
      ...first,
      differences: first.differences.filter(({ place }) => places.has(place)),
      once: first.differences.filter(({ place }) => !places.has(place)),
      runs: [...first.runs, ...second.runs],
    }
  })
}

const report = (title: string, differences: Difference[]): void => {
  for (const { details, place } of differences) {
    console.log(`${title}${place}\n    ${details.join('\n    ')}`)
  }
}

const showOutputs = (results: Result[]): void => {
  const entries = results.flatMap(({ runs }) => runs[0].entries)
  for (const { channel, data, name, owner, step, time } of entries) {
    console.log(`${owner} › ${step} +${time} ${channel} ${name} ${JSON.stringify(data)}`)
  }
}

/** Prints the outcome and returns whether both versions did the same. */
const summarize = (results: Result[], versionNames: string[], seconds: number): boolean => {
  const failures = results.flatMap(({ runs }) => runs.flatMap((run) => run.failures))
  for (const failure of failures) {
    console.log(`failed: ${failure}`)
  }
  const once = results.flatMap((result) => result.once)
  const differences = results.flatMap((result) => result.differences)
  report('only once: ', once)
  report('', differences)
  for (const [index, versionName] of versionNames.entries()) {
    const count = results.reduce((sum, { runs }) => sum + runs[index].entries.length, 0)
    console.log(`${versionName}: ${count} outputs recorded`)
  }
  const outcome =
    failures.length === 0 ? `${differences.length} differences` : 'No complete comparison'
  const aside = once.length === 0 ? '' : `, ${once.length} more that did not repeat`
  console.log(`${outcome} between ${versionNames.join(' and ')} in ${seconds} s${aside}`)
  return differences.length === 0 && failures.length === 0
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
  const suite = suites.get(service)
  const scenarios = suite?.scenarios.filter(isWanted) ?? []
  if (suite === undefined || scenarios.length === 0) {
    throw new Error(`No matching scenarios for ${service}`)
  }

  const startedAt = Date.now()
  const results = await replay(scenarios, { logs: values.logs, service, suite, versions })
  if (values.show === true) {
    showOutputs(results)
  }
  const seconds = Math.round((Date.now() - startedAt) / 1000)
  if (!summarize(results, versionNames, seconds)) {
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
