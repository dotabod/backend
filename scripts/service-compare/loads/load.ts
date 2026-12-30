import type { Fakes } from '../fakes/index.js'
import type { World } from '../world.js'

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
