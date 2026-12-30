import type { Json } from './json.js'

export interface Entry {
  at: number
  /** Where it was seen, such as `helix` or `overlay`. */
  channel: string
  data: Json
  name: string
  /** The streamer it belongs to, or an empty string. */
  owner: string
}

/** Everything a service sent to the outside, in order. */
export class Recorder {
  entries: Entry[] = []
  enabled = true
  lastAt = 0
  private readonly owners = new Map<string, string>()

  /** Entries that carry one of these IDs belong to this streamer. */
  own(owner: string, ids: string[]): void {
    for (const id of ids) {
      this.owners.set(id, owner)
    }
  }

  add(channel: string, name: string, data: Json, ids: string[] = []): void {
    this.lastAt = Date.now()
    if (!this.enabled) {
      return
    }
    const id = ids.find((candidate) => this.owners.has(candidate))
    const owner = id === undefined ? '' : (this.owners.get(id) ?? '')
    this.entries.push({ at: this.lastAt, channel, data, name, owner })
  }
}
