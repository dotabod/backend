import { afterAll, beforeEach, describe, expect, it, vi } from 'vitest'

import { getAccountIds } from '../get-account-ids.ts'

interface AccountRow {
  isRefreshRequired: boolean
  provider: string
  providerAccountId: string
  scope: string
}

interface FakeDatabase {
  // Kept in ascending ID order, as the unique index returns them.
  accounts: AccountRow[]
  // The `gt` filter of each request, or null when it had none.
  cursors: (string | null)[]
  failingPage: number | null
  maxRows: number
  onPage: (page: number) => void
}

const db: FakeDatabase = {
  accounts: [],
  cursors: [],
  failingPage: null,
  maxRows: 1000,
  onPage: () => {},
}

const accountId = (index: number): string => String(100_000 + index)

const account = (providerAccountId: string, overrides: Partial<AccountRow> = {}): AccountRow => ({
  isRefreshRequired: false,
  provider: 'twitch',
  providerAccountId,
  scope: 'openid channel:bot',
  ...overrides,
})

const seedAccounts = function seedAccounts(count: number): string[] {
  const ids = Array.from({ length: count }, (_, index) => accountId(index))
  db.accounts = ids.map((id) => account(id))
  return ids
}

const ELIGIBILITY_FILTERS = [
  {
    column: 'provider',
    filter: 'eq.twitch',
    matches: (row: AccountRow): boolean => row.provider === 'twitch',
  },
  {
    column: 'requires_refresh',
    filter: 'neq.true',
    matches: (row: AccountRow): boolean => !row.isRefreshRequired,
  },
  {
    column: 'scope',
    filter: 'ilike.%channel:bot%',
    matches: (row: AccountRow): boolean => row.scope.includes('channel:bot'),
  },
]

// Answers like PostgREST, applying only the filters present in the request.
const respondToAccountQuery = function respondToAccountQuery(params: URLSearchParams): Response {
  const cursor = params.get('providerAccountId')?.replace('gt.', '') ?? null
  db.cursors.push(cursor)
  const page = db.cursors.length
  db.onPage(page)
  if (page === db.failingPage) {
    return Response.json({ message: 'statement timeout' }, { status: 500 })
  }
  if (
    params.get('select') !== 'providerAccountId' ||
    params.get('order') !== 'providerAccountId.asc'
  ) {
    return Response.json({ message: `unexpected query ${params.toString()}` }, { status: 400 })
  }

  let rows = db.accounts.filter((row) => cursor === null || row.providerAccountId > cursor)
  for (const { column, filter, matches } of ELIGIBILITY_FILTERS) {
    if (params.get(column) === filter) {
      rows = rows.filter((row) => matches(row))
    }
  }
  const limit = Math.min(Number(params.get('limit')), db.maxRows)
  return Response.json(rows.slice(0, limit).map(({ providerAccountId }) => ({ providerAccountId })))
}

const fetchSpy = vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
  const url = new URL(input instanceof Request ? input.url : input)
  return await Promise.resolve(respondToAccountQuery(url.searchParams))
})

describe(getAccountIds, () => {
  beforeEach(() => {
    db.accounts = []
    db.cursors = []
    db.failingPage = null
    db.maxRows = 1000
    db.onPage = () => {}
  })

  afterAll(() => {
    fetchSpy.mockRestore()
  })

  it('collects every account across several pages with a short last page', async () => {
    const ids = seedAccounts(2500)

    await expect(getAccountIds()).resolves.toStrictEqual(ids)
    expect(db.cursors).toStrictEqual([null, accountId(999), accountId(1999), accountId(2499)])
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
    db.accounts.push(
      account('200001', { provider: 'other' }),
      account('200002', { isRefreshRequired: true }),
      account('200003', { scope: 'openid' })
    )

    await expect(getAccountIds()).resolves.toStrictEqual(ids)
  })

  it('rejects instead of returning a partial list when page two fails', async () => {
    seedAccounts(1500)
    db.failingPage = 2

    await expect(getAccountIds()).rejects.toMatchObject({ message: 'statement timeout' })
    expect(db.cursors).toHaveLength(2)
  })

  it('keeps every other account when one loses eligibility between pages', async () => {
    const ids = seedAccounts(1500)
    db.onPage = (page) => {
      if (page === 2) {
        db.accounts[0] = account(accountId(0), { isRefreshRequired: true })
      }
    }

    await expect(getAccountIds()).resolves.toStrictEqual(ids)
  })

  it('returns no duplicates when an account becomes eligible between pages', async () => {
    const ids = seedAccounts(1500)
    db.onPage = (page) => {
      if (page === 2) {
        db.accounts.unshift(account('000001'))
      }
    }

    await expect(getAccountIds()).resolves.toStrictEqual(ids)
  })
})
