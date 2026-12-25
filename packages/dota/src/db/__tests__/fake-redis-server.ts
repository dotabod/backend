import { once } from 'node:events'
import { createServer } from 'node:net'
import type { Server, Socket } from 'node:net'

const CRLF = '\r\n'
const bulk = (value: string | undefined) =>
  value === undefined ? `$-1${CRLF}` : `$${Buffer.byteLength(value)}${CRLF}${value}${CRLF}`

// Takes one complete RESP command off the front of `input`.
const takeCommand = function takeCommand(input: string): { args: string[]; rest: string } | null {
  const headerEnd = input.indexOf(CRLF)
  if (headerEnd === -1) {
    return null
  }
  const args: string[] = []
  let position = headerEnd + 2
  for (let left = Number(input.slice(1, headerEnd)); left > 0; left -= 1) {
    const lengthEnd = input.indexOf(CRLF, position)
    if (lengthEnd === -1) {
      return null
    }
    const start = lengthEnd + 2
    const end = start + Number(input.slice(position + 1, lengthEnd))
    if (input.length < end + 2) {
      return null
    }
    args.push(input.slice(start, end))
    position = end + 2
  }
  return { args, rest: input.slice(position) }
}

/** In-process Redis with the few commands dota uses. Data survives stop() and start(). */
export class FakeRedisServer {
  readonly data = new Map<string, string>()
  /** Accept connections and commands without ever replying. */
  hanging = false
  /** Reply with an error to commands whose "NAME key" matches. */
  reject: RegExp | null = null
  connections = 0
  private server: Server | null = null
  private readonly host: string
  private readonly sockets = new Set<Socket>()
  private readonly subscribers = new Map<string, Set<Socket>>()

  constructor(host: string) {
    this.host = host
  }

  async start(): Promise<void> {
    this.server = createServer((socket) => {
      this.accept(socket)
    })
    this.server.listen(6379, this.host)
    await once(this.server, 'listening')
  }

  async stop(): Promise<void> {
    const { server } = this
    this.server = null
    this.drop()
    if (server !== null) {
      server.close()
      await once(server, 'close')
    }
  }

  drop(): void {
    for (const socket of this.sockets) {
      socket.destroy()
    }
  }

  publish(channel: string, message: string): void {
    for (const socket of this.subscribers.get(channel) ?? []) {
      socket.write(`*3${CRLF}${bulk('message')}${bulk(channel)}${bulk(message)}`)
    }
  }

  private accept(socket: Socket): void {
    this.connections += 1
    this.sockets.add(socket)
    let input = ''
    let queued: string[][] | null = null
    socket.on('error', () => {})
    socket.on('close', () => {
      this.sockets.delete(socket)
      for (const sockets of this.subscribers.values()) {
        sockets.delete(socket)
      }
    })
    socket.on('data', (chunk) => {
      if (this.hanging) {
        return
      }
      input += chunk.toString()
      let output = ''
      for (let next = takeCommand(input); next !== null; next = takeCommand(input)) {
        input = next.rest
        // node-redis sends pub/sub command names in lower case
        next.args[0] = next.args[0].toUpperCase()
        const [name] = next.args
        if (name === 'MULTI') {
          queued = []
          output += `+OK${CRLF}`
        } else if (name === 'EXEC') {
          const replies: string[] = (queued ?? []).map((args) => this.run(args, socket))
          queued = null
          output += `*${replies.length}${CRLF}${replies.join('')}`
        } else if (queued === null) {
          output += this.run(next.args, socket)
        } else {
          queued.push(next.args)
          output += `+QUEUED${CRLF}`
        }
      }
      if (output.length > 0) {
        socket.write(output)
      }
    })
  }

  private run([name, key, ...rest]: string[], socket: Socket): string {
    if (this.reject?.test(`${name} ${key}`) === true) {
      return `-ERR rejected by test${CRLF}`
    }
    switch (name) {
      case 'GET':
      case 'JSON.GET': {
        return bulk(this.data.get(key))
      }
      case 'SET':
      case 'SETEX':
      case 'JSON.SET': {
        this.data.set(key, rest[name === 'SET' ? 0 : 1])
        return `+OK${CRLF}`
      }
      case 'DEL':
      case 'JSON.DEL': {
        return `:${this.data.delete(key) ? 1 : 0}${CRLF}`
      }
      case 'SUBSCRIBE': {
        const sockets = this.subscribers.get(key) ?? new Set<Socket>()
        this.subscribers.set(key, sockets.add(socket))
        return `*3${CRLF}${bulk('subscribe')}${bulk(key)}:1${CRLF}`
      }
      case 'PING': {
        const subscribed = [...this.subscribers.values()].some((sockets) => sockets.has(socket))
        return subscribed ? `*2${CRLF}${bulk('pong')}${bulk('')}` : `+PONG${CRLF}`
      }
      default: {
        return `+OK${CRLF}`
      }
    }
  }
}
