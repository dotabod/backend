import { beforeEach, describe, expect, it, vi } from 'vitest'

interface AccountRow {
  provider: string
  providerAccountId: string
  requires_refresh: boolean
  scope: string
}

interface PageResult {
  data: { providerAccountId: string }[] | null
  error: Error | null
}

interface AccountQuery {
  eq: (column: 'provider', value: string) => AccountQuery
  gt: (column: 'providerAccountId', value: string) => AccountQuery
  ilike: (column: 'scope', pattern: string) => AccountQuery
  limit: (count: number) => Promise<PageResult>
  neq: (column: 'requires_refresh', value: boolean) => AccountQuery
  order: (column: 'providerAccountId', options: { ascending: boolean }) => AccountQuery
}

const db = {
  accounts: new Map<string, AccountRow>(),
  beforePage: (_page: number): Error | null => null,
  cursors: [] as (string | null)[],
  maxRows: 1000,
  selects: [] as string[],
}

const byId = (left: AccountRow, right: AccountRow): number =>
  left.providerAccountId < right.providerAccountId ? -1 : 1

// Applies the filters the query asks for, so dropping one changes the result.
const accountQuery = function accountQuery(): AccountQuery {
  const filters: ((row: AccountRow) => boolean)[] = []
  let cursor: string | null = null
  let isOrdered = false
  const query: AccountQuery = {
    eq: (column, value) => {
      filters.push((row) => row[column] === value)
      return query
    },
    gt: (column, value) => {
      cursor = value
      filters.push((row) => row[column] > value)
      return query
    },
    ilike: (column, pattern) => {
      const needle = pattern.replaceAll('%', '').toLowerCase()
      filters.push((row) => row[column].toLowerCase().includes(needle))
      return query
    },
    limit: async (count) => {
      db.cursors.push(cursor)
      const error = db.beforePage(db.cursors.length)
      if (error !== null) {
        return await Promise.resolve({ data: null, error })
      }
      const rows = [...db.accounts.values()].filter((row) => filters.every((keep) => keep(row)))
      const sorted = isOrdered ? rows.toSorted(byId) : rows
      const data = sorted
        .slice(0, Math.min(count, db.maxRows))
        .map(({ providerAccountId }) => ({ providerAccountId }))
      return await Promise.resolve({ data, error: null })
    },
    neq: (column, value) => {
      filters.push((row) => row[column] !== value)
      return query
    },
    order: (_column, options) => {
      isOrdered = options.ascending
      return query
    },
  }
  return query
}

const logError = vi.hoisted(() => vi.fn())

vi.mock('@dotabod/shared-utils', () => ({
  logger: { error: logError, info: vi.fn() },
  supabase: {
    from: () => ({
      select: (columns: string) => {
        db.selects.push(columns)
        return accountQuery()
      },
    }),
  },
}))

const { getAccountIds } = await import('../get-account-ids')

const accountId = (index: number): string => String(100_000 + index)

const addAccount = function addAccount(id: string, overrides: Partial<AccountRow> = {}): void {
  db.accounts.set(id, {
    provider: 'twitch',
    providerAccountId: id,
    requires_refresh: false,
    scope: 'openid channel:bot',
    ...overrides,
  })
}

// Inserted in reverse so the result depends on the query's own ordering.
const seedAccounts = function seedAccounts(count: number): string[] {
  const ids = Array.from({ length: count }, (_, index) => accountId(index))
  for (const id of ids.toReversed()) {
    addAccount(id)
  }
  return ids
}

describe(getAccountIds, () => {
  beforeEach(() => {
    db.accounts.clear()
    db.beforePage = () => null
    db.cursors = []
    db.maxRows = 1000
    db.selects = []
    logError.mockReset()
  })

  it('collects every account across several pages with a short last page', async () => {
    const ids = seedAccounts(2500)

    await expect(getAccountIds()).resolves.toStrictEqual(ids)
    expect(db.cursors).toStrictEqual([null, accountId(999), accountId(1999), accountId(2499)])
    expect(new Set(db.selects)).toStrictEqual(new Set(['providerAccountId']))
  })

  it('stops after an empty page when the count is an exact multiple of the page size', async () => {
    const ids = seedAccounts(2000)

    await expect(getAccountIds()).resolves.toStrictEqual(ids)
    expect(db.cursors).toStrictEqual([null, accountId(999), accountId(1999)])
  })

  it('returns nothing when no account is eligible', async () => {
    await expect(getAccountIds()).resolves.toStrictEqual([])
    expect(db.cursors).toStrictEqual([null])
  })

  it('collects every account when the server caps pages below the requested size', async () => {
    db.maxRows = 400
    const ids = seedAccounts(1000)

    await expect(getAccountIds()).resolves.toStrictEqual(ids)
  })

  it('skips accounts that fail a filter', async () => {
    const ids = seedAccounts(2)
    addAccount('200001', { provider: 'other' })
    addAccount('200002', { requires_refresh: true })
    addAccount('200003', { scope: 'openid' })

    await expect(getAccountIds()).resolves.toStrictEqual(ids)
  })

  it('rejects instead of returning a partial list when page two fails', async () => {
    seedAccounts(1500)
    db.beforePage = (page) => (page === 2 ? new Error('statement timeout') : null)

    await expect(getAccountIds()).rejects.toThrow('statement timeout')
    expect(db.cursors).toHaveLength(2)
    expect(logError).toHaveBeenCalledWith('[TWITCHEVENTS] getAccountIds query failed', {
      error: 'statement timeout',
    })
  })

  it('keeps every other account when one loses eligibility between pages', async () => {
    const ids = seedAccounts(1500)
    db.beforePage = (page) => {
      if (page === 2) {
        addAccount(accountId(0), { requires_refresh: true })
      }
      return null
    }

    await expect(getAccountIds()).resolves.toStrictEqual(ids)
  })

  it('returns no duplicates when an account becomes eligible between pages', async () => {
    const ids = seedAccounts(1500)
    db.beforePage = (page) => {
      if (page === 2) {
        addAccount('000001')
      }
      return null
    }

    await expect(getAccountIds()).resolves.toStrictEqual(ids)
  })
})
