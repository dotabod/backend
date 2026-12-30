import { cpuNanoseconds } from '../docker.js'
import type { Fakes } from '../fakes/index.js'
import type { World } from '../world.js'

/** How one service is measured. */
export interface Plan {
  /** A sentence under the title of the table. */
  about: string
  limits: { cpus: number; memoryMb: number }
  /** Measures a service that has just started, which took `startMs`. */
  measure: (world: World, startMs: number) => Promise<Record<string, number>>
  /** The rows of the table: what they show, their title and how many digits matter. */
  rows: [string, string, number][]
  seed: (fakes: Fakes) => void
  /** The row that only is a lower limit if the service still had CPU left. */
  throughput: string
}

export const median = (values: number[]): number => {
  const sorted = values.toSorted((left, right) => left - right)
  const middle = Math.floor(sorted.length / 2)
  return sorted.length % 2 === 1 ? sorted[middle] : (sorted[middle - 1] + sorted[middle]) / 2
}

/** Runs some work and returns its CPU time in microseconds and as a share of one core. */
export const measureCpu = async <T>({ name }: World, act: () => Promise<T>) => {
  const before = await cpuNanoseconds(name)
  const startedAt = performance.now()
  const result = await act()
  const after = await cpuNanoseconds(name)
  const seconds = (performance.now() - startedAt) / 1000
  const micros = (after - before) / 1000
  return { micros, percent: micros / seconds / 1e4, result, seconds }
}

export interface Work {
  /** Milliseconds each measured unit took. */
  latencies: number[]
  /** Units of work that were completed. */
  units: number
}

export interface Driver {
  close: () => Promise<void> | void
  /** Sends the usual mix at this many units per second. */
  pace: (rate: number, seconds: number) => Promise<Work>
  /** Sends as much as the service can take. */
  saturate: (seconds: number) => Promise<Work>
}

export interface Load {
  /** Brings the service into the state it has in production, and connects the clients. */
  connect: (world: World) => Promise<Driver>
  /** Units per second in production. */
  rate: number
  seed: (fakes: Fakes) => void
  /** What one unit of work is. */
  unit: string
}

/** Calls `send` at an even rate. */
export const pace = async (rate: number, seconds: number, send: () => void): Promise<void> => {
  const startedAt = performance.now()
  const total = Math.round(rate * seconds)
  let sent = 0
  const { promise, resolve } = Promise.withResolvers<null>()
  const timer = setInterval(() => {
    const due = Math.min(total, Math.ceil(((performance.now() - startedAt) / 1000) * rate))
    while (sent < due) {
      sent += 1
      send()
    }
    if (sent >= total) {
      clearInterval(timer)
      resolve(null)
    }
  }, 5)
  await promise
}

/** Keeps this many units on their way until the time is over. `send` returns when one is done. */
export const keepBusy = async (
  count: number,
  seconds: number,
  send: () => Promise<void>
): Promise<void> => {
  const until = performance.now() + seconds * 1000
  const repeat = async (): Promise<void> => {
    if (performance.now() < until) {
      await send()
      await repeat()
    }
  }
  await Promise.all(Array.from({ length: count }, repeat))
}
