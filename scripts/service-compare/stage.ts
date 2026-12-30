import { setTimeout as sleep } from 'node:timers/promises'

import type { Fakes } from './fakes/index.js'
import type { Json, Row } from './json.js'
import type { Socket } from './library-types.js'
import { connectSocket } from './packages.js'
import type { World } from './world.js'

const QUIET_MS = 300

export interface Scenario {
  /** Needs a service of its own, because it disturbs the other scenarios. */
  alone?: boolean
  env?: Record<string, string>
  /** Leaves out what is stored after each step, for long lists of questions. */
  isStateless?: boolean
  name: string
  /** Fills Redis and MongoDB before the service starts. */
  prepare?: (world: World, owner: string) => Promise<void>
  run: (stage: Stage) => Promise<void>
  /** Data that exists before the service starts. */
  seed?: (fakes: Fakes, owner: string) => void
  /** The service ends by itself. */
  stops?: boolean
  /** Takes longer than a minute, mostly waiting for a timer in the service. */
  slow?: boolean
}

/** Reads what the scenario left behind in Redis or MongoDB. */
export type Snapshot = (world: World, owner: string) => Promise<Row>

/** Runs the steps of one scenario and records what the service does in each. */
export class Stage {
  private readonly closers: (() => void)[] = []
  readonly fakes: Fakes
  readonly owner: string
  private readonly snapshot: Snapshot | undefined
  readonly world: World

  constructor(world: World, owner: string, snapshot?: Snapshot) {
    this.fakes = world.fakes
    this.owner = owner
    this.snapshot = snapshot
    this.world = world
  }

  record(channel: string, name: string, data: Json): void {
    this.fakes.recorder.addFor(this.owner, channel, name, data)
  }

  /** Waits for the given time and until the service has nothing more to do. */
  async settle(wait = 0): Promise<void> {
    const { recorder } = this.fakes
    const giveUpAt = Date.now() + wait + 10_000
    await sleep(Math.max(wait, QUIET_MS))
    const check = async (): Promise<void> => {
      const quietFor = Date.now() - recorder.lastEntryAt(this.owner)
      if (quietFor < QUIET_MS && Date.now() < giveUpAt) {
        await sleep(QUIET_MS - quietFor)
        await check()
      }
    }
    await check()
    if (this.snapshot !== undefined) {
      this.record('stored', 'state', await this.snapshot(this.world, this.owner))
    }
  }

  /** Starts a new step, acts and waits for the effects. */
  async step(
    name: string,
    act: () => Promise<void> | void,
    { isTimed = true, wait = 0 }: { isTimed?: boolean; wait?: number } = {}
  ): Promise<void> {
    this.fakes.recorder.beginStep(this.owner, name, isTimed)
    await act()
    await this.settle(wait)
  }

  /** Sends a request to the service and records the reply. */
  async request(
    path: string,
    { headers = {}, ...init }: RequestInit & { headers?: Record<string, string> } = {}
  ): Promise<{ body: string; status: number }> {
    const { method = 'GET' } = init
    try {
      const response = await fetch(`http://${this.world.address}${path}`, { headers, ...init })
      const body = await response.text()
      const kept = ['access-control-allow-origin', 'allow', 'cache-control', 'content-type', 'vary']
      this.record('http', `${method} ${path.split('?')[0]}`, {
        body,
        headers: Object.fromEntries(kept.map((name) => [name, response.headers.get(name)])),
        status: response.status,
      })
      return { body, status: response.status }
    } catch {
      this.record('http', `${method} ${path.split('?')[0]}`, 'no reply')
      return { body: '', status: 0 }
    }
  }

  /** Connects a Socket.IO client and records its events, or only those that mention `only`. */
  async connect(
    name: string,
    port: number,
    { auth = {}, only }: { auth?: Record<string, string>; only?: string } = {}
  ): Promise<Socket> {
    const socket = connectSocket(`http://${this.world.host}:${port}`, {
      auth,
      forceNew: true,
      reconnection: false,
      transports: ['websocket'],
    })
    this.closers.push(() => {
      socket.disconnect()
    })
    socket.onAny((event: string, ...args: Json[]) => {
      if (only === undefined || JSON.stringify(args).includes(only)) {
        this.record(name, event, args)
      }
    })
    const { promise, resolve } = Promise.withResolvers<null>()
    socket.on('connect', () => {
      this.record(name, 'connect', null)
      resolve(null)
    })
    socket.on('connect_error', (error) => {
      this.record(name, 'connect_error', error.message)
      resolve(null)
    })
    socket.on('disconnect', (reason) => {
      this.record(name, 'disconnect', reason)
    })
    await promise
    return socket
  }

  close(): void {
    for (const closer of this.closers) {
      closer()
    }
  }
}
