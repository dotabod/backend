import { createHash } from 'node:crypto'

import { asText } from '../json.js'
import type { Json, Row } from '../json.js'

export interface Change {
  kind: 'DELETE' | 'INSERT' | 'UPDATE'
  old: Row
  record: Row
  /** The columns the writer named. */
  set: Row
  table: string
}

interface Relation {
  /** Column of the embedded table. */
  column: string
  one: boolean
  /** Column of the table that embeds it. */
  parentColumn: string
  table: string
}

const ownedByUser = (table: string, one = false): Relation => ({
  column: 'userId',
  one,
  parentColumn: 'id',
  table,
})

// Embedded tables by the table that embeds them.
export const RELATIONS = new Map<string, Map<string, Relation>>([
  [
    'admin',
    new Map([['users', { column: 'id', one: true, parentColumn: 'userId', table: 'users' }]]),
  ],
  [
    'steam_accounts',
    new Map([['users', { column: 'id', one: true, parentColumn: 'userId', table: 'users' }]]),
  ],
  [
    'users',
    new Map([
      ['accounts', ownedByUser('accounts', true)],
      ['settings', ownedByUser('settings')],
      ['steam_accounts', ownedByUser('steam_accounts')],
      ['subscriptions', ownedByUser('subscriptions')],
    ]),
  ],
])

// Columns whose combination identifies a row. The first set is also the primary identity.
const UNIQUE = new Map([
  ['MessageDelivery', ['scheduledMessageId', 'userId']],
  ['accounts', ['provider', 'providerAccountId']],
  ['cosmetic_loadouts', ['userId', 'heroId']],
  ['matches', ['matchId', 'userId']],
  ['settings', ['userId', 'key']],
  ['steam_accounts', ['steam32Id']],
])

const now = (): string => new Date().toISOString()

const DEFAULTS = new Map<string, () => Row>([
  ['MessageDelivery', () => ({ createdAt: now(), deliveredAt: null, status: 'PENDING' })],
  ['ScheduledMessage', () => ({ createdAt: now(), isForAllUsers: false, status: 'PENDING' })],
  [
    'accounts',
    () => ({
      created_at: now(),
      expires_at: null,
      expires_in: null,
      obtainment_timestamp: null,
      provider: 'twitch',
      requires_refresh: false,
      scope: null,
      type: 'oauth',
      updated_at: now(),
    }),
  ],
  ['cosmetic_loadouts', () => ({ updated_at: now() })],
  [
    'disable_notifications',
    () => ({
      acknowledged: false,
      auto_resolved: false,
      created_at: now(),
      metadata: null,
      resolved_at: null,
    }),
  ],
  [
    'gift_subscriptions',
    () => ({
      created_at: now(),
      giftMessage: null,
      giftQuantity: 1,
      giftType: 'monthly',
      gifterId: null,
      senderName: 'Anonymous',
      updated_at: now(),
    }),
  ],
  [
    'matches',
    () => ({
      created_at: now(),
      dire_score: null,
      game_mode: null,
      hero_name: null,
      hero_slot: null,
      is_doubledown: false,
      is_party: false,
      kda: null,
      lobby_type: null,
      predictionId: null,
      radiant_score: null,
      steam32Id: null,
      updated_at: now(),
      verification: null,
      verified_at: null,
      won: null,
    }),
  ],
  [
    'notifications',
    () => ({
      created_at: now(),
      giftSubscriptionId: null,
      isRead: false,
      type: 'GIFT_SUBSCRIPTION',
      updated_at: now(),
    }),
  ],
  [
    'settings',
    () => ({
      auto_disabled_at: null,
      auto_disabled_by: null,
      created_at: now(),
      disable_metadata: null,
      disable_reason: null,
      updated_at: now(),
      value: null,
    }),
  ],
  [
    'steam_accounts',
    () => ({
      connectedUserIds: [],
      created_at: now(),
      leaderboard_rank: null,
      mmr: 0,
      name: null,
      updated_at: now(),
    }),
  ],
  [
    'subscriptions',
    () => ({
      cancelAtPeriodEnd: false,
      created_at: now(),
      isGift: false,
      status: 'ACTIVE',
      tier: 'PRO',
      transactionType: 'RECURRING',
      updated_at: now(),
    }),
  ],
  [
    'users',
    () => ({
      banned_at: null,
      beta_tester: false,
      created_at: now(),
      displayName: null,
      email: null,
      locale: 'en',
      mmr: 0,
      steam32Id: null,
      stream_online: false,
      stream_start_date: null,
      updated_at: now(),
    }),
  ],
  ['win_loss_adjustments', () => ({ created_at: now() })],
])

type Listener = (change: Change) => void

const addToIndex = (index: Map<string, Set<Row>>, value: Json | undefined, row: Row): void => {
  const text = asText(value ?? null)
  const rows = index.get(text) ?? new Set()
  index.set(text, rows.add(row))
}

/** Tables in memory with the defaults and unique columns the services depend on. */
export class Database {
  /** Rows by the text of a column, for each table and column that was searched before. */
  private readonly indexes = new Map<string, Map<string, Map<string, Set<Row>>>>()
  private readonly listeners: Listener[] = []
  private readonly tables = new Map<string, Set<Row>>()

  onChange(listener: Listener): void {
    this.listeners.push(listener)
  }

  rows(table: string): Set<Row> {
    let rows = this.tables.get(table)
    if (rows === undefined) {
      rows = new Set()
      this.tables.set(table, rows)
    }
    return rows
  }

  /** Adds a row without telling anyone, as if it had always been there. */
  seed(table: string, values: Row) {
    const row: Row = { ...DEFAULTS.get(table)?.(), ...values }
    row.id ??= this.createId(table, row)
    this.rows(table).add(row)
    for (const [column, index] of this.indexes.get(table) ?? []) {
      addToIndex(index, row[column], row)
    }
    return row
  }

  private lookUp(table: string, column: string, text: string): Set<Row> | undefined {
    const tableIndexes = this.indexes.get(table) ?? new Map<string, Map<string, Set<Row>>>()
    this.indexes.set(table, tableIndexes)
    let index = tableIndexes.get(column)
    if (index === undefined) {
      index = new Map()
      tableIndexes.set(column, index)
      for (const row of this.rows(table)) {
        addToIndex(index, row[column], row)
      }
    }
    return index.get(text)
  }

  /** Rows with this text in a column. */
  find(table: string, column: string, text: string): Row[] {
    return [...(this.lookUp(table, column, text) ?? [])]
  }

  /** How many rows have this text in a column. */
  count(table: string, column: string, text: string): number {
    return this.lookUp(table, column, text)?.size ?? 0
  }

  /** Returns null if the row breaks a unique constraint. */
  insert(table: string, values: Row): Row | null {
    if (this.findDuplicate(table, values, UNIQUE.get(table)) !== undefined) {
      return null
    }
    const row = this.seed(table, values)
    this.publish({ kind: 'INSERT', old: {}, record: { ...row }, set: values, table })
    return row
  }

  update(table: string, row: Row, values: Row): void {
    const old = { ...row }
    Object.assign(row, values)
    for (const [column, index] of this.indexes.get(table) ?? []) {
      if (old[column] !== row[column]) {
        index.get(asText(old[column] ?? null))?.delete(row)
        addToIndex(index, row[column], row)
      }
    }
    this.publish({ kind: 'UPDATE', old, record: { ...row }, set: values, table })
  }

  delete(table: string, row: Row): void {
    this.rows(table).delete(row)
    for (const [column, index] of this.indexes.get(table) ?? []) {
      index.get(asText(row[column] ?? null))?.delete(row)
    }
    this.publish({ kind: 'DELETE', old: { ...row }, record: {}, set: {}, table })
  }

  findDuplicate(table: string, values: Row, columns: string[] = []): Row | undefined {
    if (columns.length === 0) {
      return undefined
    }
    const [first] = columns
    return this.find(table, first, asText(values[first] ?? null)).find((row) =>
      columns.every((column) => row[column] === values[column])
    )
  }

  private publish(change: Change): void {
    for (const listener of this.listeners) {
      listener(change)
    }
  }

  // The same row gets the same ID in every run, so that runs can be compared.
  private createId(table: string, row: Row): string {
    const owner = row.userId ?? row.user_id ?? null
    const identity = UNIQUE.get(table)?.map((column) => row[column]) ?? [
      owner,
      this.find(table, row.user_id === undefined ? 'userId' : 'user_id', asText(owner)).length,
    ]
    const digest = createHash('sha256')
      .update(JSON.stringify([table, identity]))
      .digest('hex')
    return `${digest.slice(0, 8)}-${digest.slice(8, 12)}-8${digest.slice(13, 16)}-8${digest.slice(17, 20)}-${digest.slice(20, 32)}`
  }
}
