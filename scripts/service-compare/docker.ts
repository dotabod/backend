import { request } from 'node:http'
import type { IncomingMessage } from 'node:http'
import { buffer } from 'node:stream/consumers'

import { z } from 'zod'

type Body = boolean | number | string | undefined | Body[] | { [key: string]: Body }

const send = async (method: string, path: string, body?: Body): Promise<IncomingMessage> => {
  const { promise, reject, resolve } = Promise.withResolvers<IncomingMessage>()
  const outgoing = request(
    {
      headers: { 'Content-Type': 'application/json' },
      method,
      path,
      socketPath: '/var/run/docker.sock',
    },
    resolve
  )
  outgoing.on('error', reject)
  outgoing.end(body === undefined ? undefined : JSON.stringify(body))
  const response = await promise
  const status = response.statusCode ?? 0
  // 304: already started or stopped.
  if (status >= 400) {
    const detail = await buffer(response)
    throw new Error(`Docker answered ${status} to ${method} ${path}: ${detail.toString()}`)
  }
  return response
}

const call = async <T>(
  schema: z.ZodType<T>,
  method: string,
  path: string,
  body?: Body
): Promise<T> => {
  const response = await send(method, path, body)
  const text = await buffer(response)
  return schema.parse(JSON.parse(text.toString()))
}

const run = async (method: string, path: string, body?: Body): Promise<void> => {
  const response = await send(method, path, body)
  await buffer(response)
}

const networkSchema = z.object({
  NetworkSettings: z.object({
    Networks: z.record(z.string(), z.object({ IPAddress: z.string() })),
  }),
})
const stateSchema = z.object({
  State: z.object({
    ExitCode: z.number(),
    Pid: z.number(),
    Running: z.boolean(),
    StartedAt: z.string(),
  }),
})
const imageSchema = z.object({ Architecture: z.string(), Id: z.string(), Size: z.number() })
const statsSchema = z.object({
  cpu_stats: z.object({ cpu_usage: z.object({ total_usage: z.number() }) }),
  memory_stats: z.object({ stats: z.object({ anon: z.number() }).optional() }),
})

export interface ContainerOptions {
  alias: string
  command?: string[]
  cpus?: number
  env?: Record<string, string>
  image: string
  memoryMb?: number
  name: string
  network: string
  tmpfs?: string[]
  volumes?: string[]
}

/** Creates a network without a route to the outside. */
export const createNetwork = async (name: string): Promise<void> => {
  await run('POST', '/networks/create', { Driver: 'bridge', Internal: true, Name: name })
}

export const removeNetwork = async (name: string): Promise<void> => {
  await run('DELETE', `/networks/${name}`)
}

/** Joins a container to a network and returns its address there. */
export const joinNetwork = async (
  network: string,
  container: string,
  alias: string
): Promise<string> => {
  await run('POST', `/networks/${network}/connect`, {
    Container: container,
    EndpointConfig: { Aliases: [alias] },
  })
  const { NetworkSettings } = await call(networkSchema, 'GET', `/containers/${container}/json`)
  return NetworkSettings.Networks[network].IPAddress
}

export const leaveNetwork = async (network: string, container: string): Promise<void> => {
  await run('POST', `/networks/${network}/disconnect`, { Container: container, Force: true })
}

export const startContainer = async (options: ContainerOptions): Promise<void> => {
  await run('POST', `/containers/create?name=${options.name}`, {
    Cmd: options.command,
    Env: Object.entries(options.env ?? {}).map(([key, value]) => `${key}=${value}`),
    // Health checks start extra processes, which would count towards the service.
    Healthcheck: { Test: ['NONE'] },
    HostConfig: {
      Binds: options.volumes,
      Memory: (options.memoryMb ?? 1024) * 2 ** 20,
      NanoCpus: (options.cpus ?? 1) * 1e9,
      Tmpfs: Object.fromEntries((options.tmpfs ?? []).map((path) => [path, ''])),
    },
    Image: options.image,
    NetworkingConfig: { EndpointsConfig: { [options.network]: { Aliases: [options.alias] } } },
  })
  await run('POST', `/containers/${options.name}/start`)
}

export const stopContainer = async (name: string, seconds = 10): Promise<void> => {
  await run('POST', `/containers/${name}/stop?t=${seconds}`)
}

export const resumeContainer = async (name: string): Promise<void> => {
  await run('POST', `/containers/${name}/start`)
}

export const removeContainer = async (name: string): Promise<void> => {
  await run('DELETE', `/containers/${name}?force=true&v=true`)
}

export const containerState = async (name: string) => {
  const { State } = await call(stateSchema, 'GET', `/containers/${name}/json`)
  return State
}

/** CPU time used so far and memory that belongs to the container alone. */
export const containerUsage = async (name: string) => {
  const stats = await call(
    statsSchema,
    'GET',
    `/containers/${name}/stats?stream=false&one-shot=true`
  )
  return {
    anonymousBytes: stats.memory_stats.stats?.anon ?? 0,
    cpuNanoseconds: stats.cpu_stats.cpu_usage.total_usage,
  }
}

export const inspectImage = async (image: string) =>
  await call(imageSchema, 'GET', `/images/${encodeURIComponent(image)}/json`)

/** Everything the container wrote to stdout and stderr. */
export const containerLogs = async (name: string): Promise<string> => {
  const response = await send('GET', `/containers/${name}/logs?stdout=true&stderr=true`)
  const bytes = await buffer(response)
  const parts: string[] = []
  // Each piece has an eight byte header that ends with its length.
  for (let at = 0; at + 8 <= bytes.length; at += 8 + bytes.readUInt32BE(at + 4)) {
    parts.push(bytes.toString('utf-8', at + 8, at + 8 + bytes.readUInt32BE(at + 4)))
  }
  return parts.join('')
}

/** Reads one file from a container. Works in images without a shell. */
export const readFileInContainer = async (name: string, path: string): Promise<string> => {
  const response = await send('GET', `/containers/${name}/archive?path=${encodeURIComponent(path)}`)
  // A tar archive with one file: a header of 512 bytes with an octal size, then the contents.
  const archive = await buffer(response)
  const size = Number.parseInt(archive.toString('latin1', 124, 135), 8)
  return archive.toString('utf-8', 512, 512 + size)
}
