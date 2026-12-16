import { createRequire } from 'node:module'

import { describe, expect, it } from 'vitest'
import { z } from 'zod'

type Message =
  | { steamid: string; jobid_target: string }
  | { appid: number; msgtype: number; payload: Buffer }
type LoadSchema = () => { name: string }
interface SteamCodec {
  _encodeProto: (schema: LoadSchema, message: Message) => Buffer
  _decodeProto: (schema: LoadSchema, bytes: Buffer) => Message
}

const localRequire = createRequire(import.meta.url)
const codec = z
  .custom<SteamCodec>(
    (value) => value instanceof Object && '_encodeProto' in value && '_decodeProto' in value
  )
  .parse(localRequire('steam-user'))
const loader = z.custom<LoadSchema>((value) => z.function().safeParse(value).success)
const schemas = z
  .object({ CMsgGCClient: loader, CMsgProtoBufHeader: loader })
  .parse(localRequire('steam-user/protobufs/generated/_load.js'))

describe('Steam message schemas', () => {
  // Wire bytes from unmodified steam-user 5.3.0. Decode first as well as after
  // encoding, since Valve can send a message before we ever send that type.
  it.each([
    {
      hex: '09014c5e020100100159feffffffffffffff',
      message: { jobid_target: '18446744073709551614', steamid: '76561198000000001' },
      name: 'CMsgProtoBufHeader',
    },
    {
      hex: '08ba0410a69f8080081a03010203',
      message: { appid: 570, msgtype: 2_147_487_654, payload: Buffer.from([1, 2, 3]) },
      name: 'CMsgGCClient',
    },
  ] satisfies { hex: string; message: Message; name: keyof typeof schemas }[])(
    'preserves $name on first use and reuse',
    ({ hex, message, name }) => {
      const schema = schemas[name]
      const expected = Buffer.from(hex, 'hex')
      expect(codec._decodeProto(schema, expected)).toMatchObject(message)
      expect(schema()).toBe(schema())
      const bytes = codec._encodeProto(schema, message)
      expect(bytes).toStrictEqual(expected)
      expect(codec._decodeProto(schema, bytes)).toMatchObject(message)
    }
  )
})
