import { randomInt } from 'node:crypto'
import { request } from 'node:http'
import type { IncomingMessage } from 'node:http'
import { buffer } from 'node:stream/consumers'

import { z } from 'zod'

type Body = boolean | number | string | undefined | Body[] | { [key: string]: Body }

const send = async (
  method: string,
  path: string,
  body?: Body | Buffer
): Promise<IncomingMessage> => {
  const { promise, reject, resolve } = Promise.withResolvers<IncomingMessage>()
  const outgoing = request(
    {
      headers: { 'Content-Type': Buffer.isBuffer(body) ? 'application/x-tar' : 'application/json' },
      method,
      path,
      socketPath: '/var/run/docker.sock',
    },
    resolve
  )
  outgoing.on('error', reject)
  const isRaw = body === undefined || Buffer.isBuffer(body)
  outgoing.end(isRaw ? body : JSON.stringify(body))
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

const run = async (method: string, path: string, body?: Body | Buffer): Promise<void> => {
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
    OOMKilled: z.boolean(),
    Pid: z.number(),
    Running: z.boolean(),
    StartedAt: z.string(),
  }),
})
const imageSchema = z.object({ Architecture: z.string(), Id: z.string(), Size: z.number() })
const statsSchema = z.object({
  cpu_stats: z.object({ cpu_usage: z.object({ total_usage: z.number() }) }),
})

export interface ContainerOptions {
  alias: string
  command?: string[]
  cpus?: number
  env?: Record<string, string>
  /** Files to put in place before the container starts, by their path. */
  files?: Record<string, string>
  image: string
  memoryMb?: number
  name: string
  network: string
  tmpfs?: string[]
  volumes?: string[]
}

const TAR_BLOCK = 512

/** A tar archive of small text files, for Docker to unpack. */
const makeArchive = (files: Record<string, string>): Buffer => {
  const parts = Object.entries(files).flatMap(([path, text]) => {
    const contents = Buffer.from(text)
    const header = Buffer.alloc(TAR_BLOCK)
    const octal = (value: number, at: number, length: number): void => {
      header.write(value.toString(8).padStart(length - 1, '0'), at)
    }
    header.write(path.replace(/^\//u, ''), 0)
    octal(0o644, 100, 8)
    octal(0, 108, 8)
    octal(0, 116, 8)
    octal(contents.length, 124, 12)
    octal(0, 136, 12)
    header.write('0', 156)
    header.write('ustar\u000000', 257)
    // The checksum counts its own field as spaces.
    header.fill(' ', 148, 156)
    octal(
      header.reduce((sum, byte) => sum + byte, 0),
      148,
      7
    )
    const padding = Buffer.alloc((TAR_BLOCK - (contents.length % TAR_BLOCK)) % TAR_BLOCK)
    return [header, contents, padding]
  })
  return Buffer.concat([...parts, Buffer.alloc(2 * TAR_BLOCK)])
}

/**
 * Creates a network without a route to the outside. Docker only has about thirty networks of
 * its usual size, and several comparisons can run at once, so each gets a small one.
 */
export const createNetwork = async (name: string, attempts = 5): Promise<void> => {
  const subnet = `10.213.${randomInt(256)}.${randomInt(16) * 16}/28`
  try {
    await run('POST', '/networks/create', {
      Driver: 'bridge',
      IPAM: { Config: [{ Subnet: subnet }] },
      Internal: true,
      Name: name,
    })
  } catch (error) {
    // Another comparison may have the same one.
    if (attempts <= 1) {
      throw error
    }
    await createNetwork(name, attempts - 1)
  }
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
  if (options.files !== undefined) {
    await run('PUT', `/containers/${options.name}/archive?path=/`, makeArchive(options.files))
  }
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

/** CPU time the container has used so far. */
export const cpuNanoseconds = async (name: string): Promise<number> => {
  const stats = await call(
    statsSchema,
    'GET',
    `/containers/${name}/stats?stream=false&one-shot=true`
  )
  return stats.cpu_stats.cpu_usage.total_usage
}

export const inspectImage = async (image: string) =>
  await call(imageSchema, 'GET', `/images/${encodeURIComponent(image)}/json`)

/** Joins output in which each piece has an eight byte header that ends with its length. */
const readOutput = (bytes: Buffer): string => {
  const parts: string[] = []
  for (let at = 0; at + 8 <= bytes.length; at += 8 + bytes.readUInt32BE(at + 4)) {
    parts.push(bytes.toString('utf-8', at + 8, at + 8 + bytes.readUInt32BE(at + 4)))
  }
  return parts.join('')
}

/** Everything the container wrote to stdout and stderr. */
export const containerLogs = async (name: string): Promise<string> => {
  const response = await send('GET', `/containers/${name}/logs?stdout=true&stderr=true`)
  return readOutput(await buffer(response))
}

/** Runs a program in a running container and returns what it wrote. */
export const execInContainer = async (
  name: string,
  command: string[]
): Promise<{ code: number; output: string }> => {
  const { Id } = await call(z.object({ Id: z.string() }), 'POST', `/containers/${name}/exec`, {
    AttachStderr: true,
    AttachStdout: true,
    Cmd: command,
  })
  const response = await send('POST', `/exec/${Id}/start`, { Detach: false, Tty: false })
  const output = readOutput(await buffer(response))
  const { ExitCode } = await call(z.object({ ExitCode: z.number() }), 'GET', `/exec/${Id}/json`)
  return { code: ExitCode, output }
}

/** Reads the files under a path in a container. Works in images without a shell. */
const readFiles = async (name: string, path: string): Promise<Map<string, Buffer>> => {
  const response = await send('GET', `/containers/${name}/archive?path=${encodeURIComponent(path)}`)
  const archive = await buffer(response)
  const files = new Map<string, Buffer>()
  // Each entry is a header with an octal size, then the contents in whole blocks.
  let at = 0
  while (at + TAR_BLOCK <= archive.length && archive[at] !== 0) {
    const file = archive.toString('utf-8', at, at + 100).replace(/\0.*$/su, '')
    const size = Number.parseInt(archive.toString('latin1', at + 124, at + 135), 8)
    at += TAR_BLOCK
    files.set(file, archive.subarray(at, at + size))
    at += Math.ceil(size / TAR_BLOCK) * TAR_BLOCK
  }
  return files
}

/** Reads the files under a path in an image, without running it. */
export const readImageFiles = async (image: string, path: string): Promise<Map<string, Buffer>> => {
  const { Id } = await call(z.object({ Id: z.string() }), 'POST', '/containers/create', {
    Cmd: ['true'],
    Image: image,
  })
  try {
    const files = await readFiles(Id, path)
    // The archive names everything from the folder that was asked for.
    return new Map([...files].map(([name, bytes]) => [name.replace(/^[^/]*\//u, ''), bytes]))
  } finally {
    await removeContainer(Id)
  }
}

export const readFileInContainer = async (name: string, path: string): Promise<string> => {
  const files = await readFiles(name, path)
  const [contents] = files.values()
  return contents.toString()
}

/** Bytes of a program or a folder of scripts, without source maps. */
export const programSize = async (name: string, path: string): Promise<number> => {
  let bytes = 0
  for (const [file, contents] of await readFiles(name, path)) {
    bytes += file.endsWith('.map') ? 0 : contents.length
  }
  return bytes
}
