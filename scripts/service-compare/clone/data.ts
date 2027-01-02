// Files of the clone. They came from production, so they stay outside of the repository.
import { createReadStream } from 'node:fs'
import { createInterface } from 'node:readline'
import { createZstdDecompress } from 'node:zlib'

import { z } from 'zod'

export const DATA = '/clone'

export const readLines = (path: string): AsyncIterable<string> => {
  const file = createReadStream(`${DATA}/${path}`)
  const input = path.endsWith('.zst') ? file.pipe(createZstdDecompress()) : file
  return createInterface({ crlfDelay: Infinity, input })
}

/** The part of a recording to replay, in seconds since 1970. */
export interface Period {
  from: number
  until: number
}

const ALWAYS: Period = { from: 0, until: Infinity }

/** When a packet arrived, the token in it, and its text as Dota sent it. */
const packetSchema = z.tuple([z.number(), z.string().nullable(), z.string()])
export type Packet = z.infer<typeof packetSchema>

export const readPackets = async function* readPackets(
  path: string,
  { from, until }: Period = ALWAYS
): AsyncGenerator<Packet> {
  for await (const line of readLines(path)) {
    // Reading only the time first saves most of the work for packets before the start.
    const at = Number(line.slice(1, line.indexOf(',')))
    if (at >= until) {
      return
    }
    if (at >= from) {
      yield packetSchema.parse(JSON.parse(line))
    }
  }
}
