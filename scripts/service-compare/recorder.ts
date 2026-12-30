import type { Json } from './json.js'

export interface Entry {
  at: number
  /** Where it was seen, such as `helix` or `overlay`. */
  channel: string
  data: Json
  name: string
  /** The scenario it belongs to, or an empty string. */
  owner: string
  /** When the run began and its data was written. */
  startedAt: number
  step: string
  /** Milliseconds since that step began, or null if the service may choose the time. */
  time: number | null
}

interface Step {
  at: number
  isTimed: boolean
  name: string
}

/** Everything a service sent to the outside, in order. */
export class Recorder {
  readonly entries: Entry[] = []
  /** Off during benchmarks, where only the load itself should take time. */
  enabled = true
  private readonly lastAt = new Map<string, number>()
  private readonly startedAt = Date.now()
  private readonly owners = new Map<string, string>()
  private readonly steps = new Map<string, Step>()

  /** Entries that carry one of these IDs belong to this scenario. */
  own(owner: string, ids: string[]): void {
    for (const id of ids) {
      this.owners.set(id, owner)
    }
  }

  beginStep(owner: string, name: string, isTimed = true): void {
    this.steps.set(owner, { at: Date.now(), isTimed, name })
  }

  /** When the scenario last caused an entry. */
  lastEntryAt(owner: string): number {
    return this.lastAt.get(owner) ?? 0
  }

  /** When anything was last recorded. */
  lastAnyAt(): number {
    return this.entries.at(-1)?.at ?? 0
  }

  add(channel: string, name: string, data: Json, ids: string[] = []): void {
    if (!this.enabled) {
      return
    }
    const id = ids.find((candidate) => this.owners.has(candidate))
    this.addFor(id === undefined ? '' : (this.owners.get(id) ?? ''), channel, name, data)
  }

  addFor(owner: string, channel: string, name: string, data: Json): void {
    const at = Date.now()
    // Versions start at different speeds, so startup begins with the first output.
    const step = this.steps.get(owner) ?? { at, isTimed: true, name: 'startup' }
    this.steps.set(owner, step)
    this.lastAt.set(owner, at)
    this.entries.push({
      at,
      channel,
      data,
      name,
      owner,
      startedAt: this.startedAt,
      step: step.name,
      time: step.isTimed && owner !== '' ? at - step.at : null,
    })
  }
}
