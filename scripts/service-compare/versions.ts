import { readFileSync } from 'node:fs'

import { z } from 'zod'

export const SERVICES = ['dota', 'steam', 'twitch-chat', 'twitch-events', 'vision'] as const
export type Service = (typeof SERVICES)[number]

const versionSchema = z.strictObject({
  /** Path of the program in the image, to report its size. */
  binary: z.string().optional(),
  /** Replaces the command of the image. */
  command: z.array(z.string()).optional(),
  env: z.record(z.string(), z.string()).optional(),
  image: z.string(),
  /** Set for Node and Python, which have fixed addresses. A preload sends those to the fakes. */
  redirect: z.boolean().default(false),
  /** Docker volumes or host paths, as in `docker run -v`. */
  volumes: z.array(z.string()).optional(),
})
export type Version = z.infer<typeof versionSchema>

/**
 * Reads one entry and fills in the service name wherever `{service}` stands. The given files come
 * first, so they can replace an entry of `versions.json`.
 */
export const readVersion = (name: string, service: Service, files: string[]): Version => {
  const paths = [...files, new URL('versions.json', import.meta.url)]
  for (const path of paths) {
    const text = readFileSync(path, 'utf-8').replaceAll('{service}', service)
    const versions = z.record(z.string(), versionSchema).parse(JSON.parse(text))
    if (Object.hasOwn(versions, name)) {
      return versions[name]
    }
  }
  throw new Error(`No version named ${name} in ${paths.join(', ')}`)
}
