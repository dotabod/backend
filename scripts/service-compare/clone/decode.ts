// Turns what tshark prints into lines of JSON: decode.ts packets | messages
import { createInterface } from 'node:readline'

import type { Json } from '../json.js'

const TOKEN = /"auth"\s*:\s*\{[^}]*"token"\s*:\s*"(?<token>[^"]*)"/u
const print = (entry: Json): void => {
  process.stdout.write(`${JSON.stringify(entry)}\n`)
}
const toBytes = (hex: string): Buffer => Buffer.from(hex.replaceAll(':', ''), 'hex')

/** A post of a game: time, token, and the text as it was sent. */
const readPacket = (line: string): void => {
  const [time, hex] = line.split('\t')
  const body = toBytes(hex).toString('utf-8')
  print([Number(time), TOKEN.exec(body)?.groups?.token ?? null, body])
}

interface Flow {
  data: Buffer
  text: string
}
const flows = new Map<string, Flow>()
/** How many bytes hold the size of a frame when these values stand in its place. */
const SIZES = new Map([
  [126, 2],
  [127, 8],
])

/** Takes one WebSocket frame off the front, or returns null if it is not complete. */
const takeFrame = (data: Buffer) => {
  if (data.length < 2) {
    return null
  }
  const short = data[1] % 128
  const extra = SIZES.get(short) ?? 0
  const mask = data[1] >= 128 ? 4 : 0
  const start = 2 + extra + mask
  if (data.length < start) {
    return null
  }
  const size = extra === 0 ? short : Number.parseInt(data.toString('hex', 2, 2 + extra), 16)
  if (data.length < start + size) {
    return null
  }
  const key = data.subarray(start - mask, start)
  const masked = data.subarray(start, start + size)
  // oxlint-disable-next-line no-bitwise -- WebSocket masks with XOR.
  const body = mask === 0 ? masked : masked.map((byte, index) => byte ^ key[index % 4])
  return {
    isLast: data[0] >= 128,
    isText: data[0] % 16 <= 1,
    rest: data.subarray(start + size),
    text: Buffer.from(body).toString('utf-8'),
  }
}

/** A message between dota and another service: time, way and text. */
const readSegment = (line: string): void => {
  const [stream, time, from, to, payload] = line.split('\t')
  const way = Number(from) < 6000 ? `${from}>dota` : `dota>${to}`
  const flow = flows.get(`${stream} ${way}`) ?? { data: Buffer.alloc(0), text: '' }
  flows.set(`${stream} ${way}`, flow)
  flow.data = Buffer.concat([flow.data, toBytes(payload)])
  for (let frame = takeFrame(flow.data); frame !== null; frame = takeFrame(flow.data)) {
    flow.data = frame.rest
    if (frame.isText) {
      flow.text += frame.text
      if (frame.isLast) {
        print([Number(time), way, flow.text])
        flow.text = ''
      }
    }
  }
}

const read = process.argv[2] === 'packets' ? readPacket : readSegment
for await (const line of createInterface({ crlfDelay: Infinity, input: process.stdin })) {
  read(line)
}
