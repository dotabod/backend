import { z } from 'zod'

import { asText, rowSchema } from '../json.js'
import type { Json, Row } from '../json.js'
import { RELATIONS } from './database.js'
import type { Database } from './database.js'
import type { Call, Reply } from './http.js'

interface Column {
  alias: string
  embed?: Column[]
  name: string
}

const bodySchema = z.union([z.array(rowSchema), rowSchema.transform((row) => [row])])
const OPTIONS = new Set(['columns', 'limit', 'offset', 'on_conflict', 'order', 'select'])

/** Splits at commas that are not inside brackets. */
const splitList = (list: string): string[] => {
  const parts: string[] = []
  let depth = 0
  let part = ''
  for (const character of list) {
    if (character === ',' && depth === 0) {
      parts.push(part)
      part = ''
      continue
    }
    if (character === '(') {
      depth += 1
    } else if (character === ')') {
      depth -= 1
    }
    part += character
  }
  return part === '' ? parts : [...parts, part]
}

const parseColumns = (list: string): Column[] =>
  splitList(list).map((part) => {
    const match = /^(?:(?<alias>\w+):)?(?<name>[\w*]+)(?:\((?<embed>.*)\))?$/u.exec(part)
    const name = match?.groups?.name
    if (name === undefined) {
      throw new Error(`Cannot select ${part}`)
    }
    const embed = match?.groups?.embed
    const alias = match?.groups?.alias ?? name
    return embed === undefined ? { alias, name } : { alias, embed: parseColumns(embed), name }
  })

const project = (database: Database, table: string, row: Row, columns: Column[]): Row => {
  const projected: Row = {}
  for (const { alias, embed, name } of columns) {
    if (name === '*') {
      Object.assign(projected, row)
    } else if (embed === undefined) {
      projected[alias] = row[name] ?? null
    } else {
      const relation = RELATIONS.get(table)?.get(name)
      if (relation === undefined) {
        throw new Error(`No relation from ${table} to ${name}`)
      }
      const parent = asText(row[relation.parentColumn] ?? null)
      const rows = database
        .find(relation.table, relation.column, parent)
        .map((other) => project(database, relation.table, other, embed))
      projected[alias] = relation.one ? (rows[0] ?? null) : rows
    }
  }
  return projected
}

/** Numbers and times sort by value, everything else as text. */
const compare = (left: Json, right: string): number => {
  const text = asText(left)
  const numbers = [Number(text), Number(right)]
  if (numbers.every(Number.isFinite)) {
    return numbers[0] - numbers[1]
  }
  const times = [Date.parse(text), Date.parse(right)]
  if (text.includes('T') && times.every(Number.isFinite)) {
    return times[0] - times[1]
  }
  return text < right ? -1 : Number(text > right)
}

const matches = (value: Json, filter: string): boolean => {
  const [operator, ...rest] = filter.split('.')
  const operand = rest.join('.')
  if (operator === 'not') {
    return !matches(value, operand)
  }
  if (operator === 'is') {
    return asText(value) === operand
  }
  // As in SQL, null does not compare with anything.
  if (value === null) {
    return false
  }
  switch (operator) {
    case 'eq': {
      return asText(value) === operand
    }
    case 'neq': {
      return asText(value) !== operand
    }
    case 'gt': {
      return compare(value, operand) > 0
    }
    case 'gte': {
      return compare(value, operand) >= 0
    }
    case 'lt': {
      return compare(value, operand) < 0
    }
    case 'lte': {
      return compare(value, operand) <= 0
    }
    case 'in': {
      const options = operand.slice(1, -1).split(',')
      return options.map((option) => option.replaceAll('"', '')).includes(asText(value))
    }
    case 'ilike': {
      const pattern = operand
        .replaceAll(/[$()+.?[\\\]^{|}]/gu, String.raw`\$&`)
        .replaceAll(/[%*]/gu, '.*')
        .replaceAll('_', '.')
      return new RegExp(`^${pattern}$`, 'isu').test(asText(value))
    }
    default: {
      throw new Error(`Cannot filter with ${filter}`)
    }
  }
}

const findRows = (database: Database, table: string, query: URLSearchParams): Row[] => {
  const filters = [...query].filter(([key]) => !OPTIONS.has(key))
  // As in PostgreSQL, the order of the filters must not decide how much work a query is.
  const [exact] = filters
    .filter(([, filter]) => filter.startsWith('eq.'))
    .map(([column, filter]) => ({ column, text: filter.slice(3) }))
    .map((filter) => ({ ...filter, count: database.count(table, filter.column, filter.text) }))
    .toSorted((left, right) => left.count - right.count)
  const candidates =
    exact === undefined ? [...database.rows(table)] : database.find(table, exact.column, exact.text)
  let rows = candidates.filter((row) =>
    filters.every(([column, filter]) => matches(row[column] ?? null, filter))
  )
  const order = query.get('order')
  if (order !== null) {
    const keys = order.split(',').map((key) => key.split('.'))
    rows = rows.toSorted((left, right) => {
      for (const [column, direction] of keys) {
        const difference = compare(left[column] ?? null, asText(right[column] ?? null))
        if (difference !== 0) {
          return direction === 'desc' ? -difference : difference
        }
      }
      return 0
    })
  }
  const start = Number(query.get('offset') ?? 0)
  // PostgREST is set up to return at most this many rows.
  return rows.slice(start, start + Math.min(Number(query.get('limit') ?? 1000), 1000))
}

const groupBets = (database: Database, { channel_id, start_date }: Row): Row[] => {
  const account = database.findDuplicate('accounts', { providerAccountId: channel_id }, [
    'providerAccountId',
  ])
  const groups = new Map<string, Row>()
  for (const match of database.find('matches', 'userId', asText(account?.userId ?? null))) {
    const isResult = match.won !== null && [0, 7].includes(Number(match.lobby_type ?? -1))
    const isRecent = compare(match.created_at, asText(start_date)) >= 0
    if (!isResult || !isRecent) {
      continue
    }
    const { is_doubledown, is_party, lobby_type, won } = match
    const key = JSON.stringify([won, lobby_type, is_party, is_doubledown])
    const count = Number(groups.get(key)?._count_won ?? 0) + 1
    const counts = { _count_is_doubledown: count, _count_is_party: count, _count_won: count }
    groups.set(key, { ...counts, is_doubledown, is_party, lobby_type, won })
  }
  return [...groups.values()]
}

const failure = (status: number, code: string, message: string): Reply => ({
  body: { code, details: null, hint: null, message },
  status,
})

const answerRows = (call: Call, status: number, rows: Row[]): Reply => {
  if (call.headers.accept?.includes('vnd.pgrst.object') !== true) {
    return { body: rows, status }
  }
  const [row] = rows
  return rows.length === 1
    ? { body: row, status }
    : {
        body: {
          code: 'PGRST116',
          details: `The result contains ${rows.length} rows`,
          hint: null,
          message: 'Cannot coerce the result to a single JSON object',
        },
        status: 406,
      }
}

const write = (database: Database, table: string, call: Call): Row[] | null => {
  const prefer = call.headers.prefer?.toString() ?? ''
  const conflict = call.query.get('on_conflict')?.split(',')
  const columns = conflict?.map((column) => column.trim())
  const written: Row[] = []
  for (const values of bodySchema.parse(JSON.parse(call.body))) {
    const existing = database.findDuplicate(table, values, columns)
    if (existing === undefined) {
      const row = database.insert(table, values)
      if (row === null) {
        return null
      }
      written.push(row)
    } else if (prefer.includes('resolution=merge-duplicates')) {
      database.update(table, existing, values)
      written.push(existing)
    }
  }
  return written
}

/** Answers the part of the PostgREST interface that the services use. */
export const answerRest = (database: Database, call: Call): Reply => {
  const table = call.path.replace('/rest/v1/', '')
  if (table === 'rpc/get_grouped_bets') {
    return { body: groupBets(database, rowSchema.parse(JSON.parse(call.body))), status: 200 }
  }

  const prefer = call.headers.prefer?.toString() ?? ''
  const columns = parseColumns((call.query.get('select') ?? '*').replaceAll(/\s/gu, ''))
  const select = (rows: Row[]): Row[] => rows.map((row) => project(database, table, row, columns))
  const answer = (rows: Row[], status: number): Reply => {
    if (prefer.includes('return=representation')) {
      return answerRows(call, status, select(rows))
    }
    return { status: status === 200 ? 204 : status }
  }

  if (call.method === 'POST') {
    const written = write(database, table, call)
    return written === null
      ? failure(409, '23505', 'duplicate key value violates unique constraint')
      : answer(written, 201)
  }

  const rows = findRows(database, table, call.query)
  switch (call.method) {
    case 'GET':
    case 'HEAD': {
      const count = prefer.includes('count=exact') ? String(rows.length) : '*'
      const range = rows.length === 0 ? '*' : `0-${rows.length - 1}`
      return {
        ...answerRows(call, 200, select(rows)),
        headers: { 'Content-Range': `${range}/${count}` },
      }
    }
    case 'PATCH': {
      const values = rowSchema.parse(JSON.parse(call.body))
      for (const row of rows) {
        database.update(table, row, values)
      }
      return answer(rows, 200)
    }
    case 'DELETE': {
      for (const row of rows) {
        database.delete(table, row)
      }
      return answer(rows, 200)
    }
    default: {
      return failure(405, 'PGRST117', `Unsupported method ${call.method}`)
    }
  }
}
