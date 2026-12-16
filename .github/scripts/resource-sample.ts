// Shared by the isolated processes on the ARM runner. Each package resolves
// its own dependencies. The two revisions use the same harness.
import assert from 'node:assert/strict'
import { mock } from 'node:test'

const noop = (): void => {
  // Suppress service logs in the JSON output stream.
}

export const isolate = function isolate(sharedUtilsUrl: string): void {
  mock.module(sharedUtilsUrl, {
    namedExports: {
      checkBotStatus: async () => await Promise.resolve(false),
      getTwitchHeaders: async () => await Promise.resolve({}),
      logger: { debug: noop, error: noop, info: noop, warn: noop },
      supabase: { from: () => ({ upsert: async () => await Promise.resolve({ error: null }) }) },
    },
  })
  globalThis.fetch = () => {
    throw new Error('Unexpected outbound request')
  }
}

export const collectHeap = function collectHeap(): number {
  assert.ok(globalThis.gc)
  globalThis.gc()
  return process.memoryUsage().heapUsed
}

type WorkloadOutput = number | readonly object[]

interface Sample {
  cpu: number
  drained?: number
  heap: number
  idle: number
  output: WorkloadOutput
  pending?: number
  rss: number
}

let start: NodeJS.CpuUsage
let idle: number

export const begin = function begin(): void {
  idle = collectHeap()
  start = process.cpuUsage()
}

export const measure = function measure(count: number, output: WorkloadOutput): Sample {
  const cpu = process.cpuUsage(start)
  const { rss } = process.memoryUsage()
  const heap = collectHeap()
  return { cpu: (cpu.user + cpu.system) / count, heap, idle, output, rss }
}

export const report = function report(result: Sample): void {
  process.stdout.write(`${JSON.stringify(result)}\n`, () => {
    process.exit(0)
  })
}
