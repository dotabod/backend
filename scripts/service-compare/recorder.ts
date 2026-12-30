import type { Json } from './json.js'

export interface Entry {
  at: number
  /** Where it was seen, such as `helix` or `overlay`. */
  channel: string
  data: Json
  name: string
  /** The scenario it belongs to, or an empty string. */
  owner: string
  step: string
  /** Milliseconds since that step began. */
  time: number
}

const NO_STEP = { at: 0, name: 'startup' }

/** Everything a service sent to the outside, in order. */
export class Recorder {
  readonly entries: Entry[] = []
  /** Off during benchmarks, where only the load itself should take time. */
  enabled = true
  private readonly lastAt = new Map<string, number>()
  private readonly owners = new Map<string, string>()
  private readonly steps = new Map<string, { at: number; name: string }>()
  private startedAt = Date.now()

  /** Entries that carry one of these IDs belong to this scenario. */
  own(owner: string, ids: string[]): void {
    for (const id of ids) {
      this.owners.set(id, owner)
    }
  }

  start(): void {
    this.startedAt = Date.now()
  }

  beginStep(owner: string, name: string): void {
    this.steps.set(owner, { at: Date.now(), name })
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
    const step = this.steps.get(owner) ?? { ...NO_STEP, at: this.startedAt }
    this.lastAt.set(owner, at)
    this.entries.push({ at, channel, data, name, owner, step: step.name, time: at - step.at })
  }
}
