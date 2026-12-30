// Vision's database. The harness talks to it with psql inside its container, so it needs no client.
import { z } from 'zod'

import { execInContainer } from './docker.js'
import { rowSchema } from './json.js'
import type { Row } from './json.js'

export const POSTGRES_IMAGE = 'postgres:14'
export const DATABASE_URL = 'postgresql://postgres:postgres@postgres:5432/clip_processor'
export const POSTGRES_ENV = { POSTGRES_DB: 'clip_processor', POSTGRES_PASSWORD: 'postgres' }

const rowsSchema = z.array(rowSchema)

export interface Postgres {
  /** Runs statements, such as the rows a scenario starts with. */
  execute: (statements: string) => Promise<void>
  /** Returns the rows of one query. */
  query: (query: string) => Promise<Row[]>
}

export const postgresClient = (container: string): Postgres => {
  const psql = async (statement: string): Promise<string> => {
    // Only the server that has finished its setup listens on the network.
    const { code, output } = await execInContainer(container, [
      'psql',
      '-h',
      '127.0.0.1',
      '-U',
      'postgres',
      '-d',
      'clip_processor',
      '-XAtq',
      '-v',
      'ON_ERROR_STOP=1',
      '-c',
      statement,
    ])
    if (code !== 0) {
      throw new Error(`PostgreSQL refused a statement: ${output}`)
    }
    return output
  }
  return {
    execute: async (statements: string): Promise<void> => {
      await psql(statements)
    },
    query: async (query: string): Promise<Row[]> => {
      const output = await psql(`SELECT coalesce(json_agg(t), '[]') FROM (${query}) t`)
      return rowsSchema.parse(JSON.parse(output))
    },
  }
}
