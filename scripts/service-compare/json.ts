import { z } from 'zod'

export type Json = boolean | null | number | string | Json[] | { [key: string]: Json }

export interface Row {
  [column: string]: Json
}

export const rowSchema: z.ZodType<Row> = z.record(z.string(), z.json())

export const asText = (value: Json): string =>
  value instanceof Object ? JSON.stringify(value) : String(value)
