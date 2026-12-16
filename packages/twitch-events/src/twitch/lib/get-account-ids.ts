import { logger, supabase } from '@dotabod/shared-utils'

// PostgREST caps unpaginated selects at 1000 rows. Ordering by followers desc
// meant only the top ~1000 most-followed channels were ever health-checked -
// any account below that cutoff could lose a subscription (e.g. a failed,
// non-retried channel.chat.message subscribe) and never get auto-repaired.
// Page through with .range() so every account is covered.
const PAGE_SIZE = 1000

const appendAccountPage = async function appendAccountPage(
  from: number,
  ids: string[]
): Promise<boolean> {
  const { data, error } = await supabase
    .from('accounts')
    .select('providerAccountId, users!inner(followers)')
    .eq('provider', 'twitch')
    .neq('requires_refresh', true)
    .ilike('scope', '%channel:bot%')
    .order('followers', { ascending: false, nullsFirst: false, referencedTable: 'users' })
    .order('providerAccountId', { ascending: true })
    .range(from, from + PAGE_SIZE - 1)

  if (error !== null) {
    logger.error('[TWITCHEVENTS] getAccountIds query failed', { error: error.message })
    throw error
  }

  for (const row of data) {
    if (row.providerAccountId.length > 0) {
      ids.push(row.providerAccountId)
    }
  }
  return data.length === PAGE_SIZE
}

// Retain only the selected IDs while requesting the next page.
const fetchAccountPage = async function fetchAccountPage(
  from: number,
  ids: string[]
): Promise<void> {
  if (await appendAccountPage(from, ids)) {
    await fetchAccountPage(from + PAGE_SIZE, ids)
  }
}

export const getAccountIds = async function getAccountIds(): Promise<string[]> {
  logger.info('[TWITCHSETUP] Running getAccountIds')
  const providerIds: string[] = []
  await fetchAccountPage(0, providerIds)

  if (providerIds.length < 10) {
    logger.info(`[TWITCHEVENTS] joining ${providerIds.length} channels`, { providerIds })
  }
  logger.info(`[TWITCHEVENTS] joining ${providerIds.length} channels`)
  return providerIds
}
