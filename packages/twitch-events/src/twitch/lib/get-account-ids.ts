import { logger, supabase } from '@dotabod/shared-utils'

// PostgREST caps unpaginated selects at 1000 rows, so page through every account.
// Seeking past the last ID keeps each page cheap, and an account that changes
// eligibility mid-sweep cannot shift others across a page boundary.
const PAGE_SIZE = 1000

const appendAccountPage = async function appendAccountPage(
  ids: string[],
  after?: string
): Promise<string | undefined> {
  const eligibleAccounts = supabase
    .from('accounts')
    .select('providerAccountId')
    .eq('provider', 'twitch')
    .neq('requires_refresh', true)
    .ilike('scope', '%channel:bot%')
  const remainingAccounts =
    after === undefined ? eligibleAccounts : eligibleAccounts.gt('providerAccountId', after)
  const { data, error } = await remainingAccounts
    .order('providerAccountId', { ascending: true })
    .limit(PAGE_SIZE)

  if (error !== null) {
    logger.error('[TWITCHEVENTS] getAccountIds query failed', { error: error.message })
    throw error
  }

  for (const row of data) {
    if (row.providerAccountId.length > 0) {
      ids.push(row.providerAccountId)
    }
  }
  return data.at(-1)?.providerAccountId
}

// Retain only the selected IDs while requesting the next page. Only an empty page
// ends the sweep: a short one may just mean the server caps rows below PAGE_SIZE.
const fetchAccountPage = async function fetchAccountPage(
  ids: string[],
  after?: string
): Promise<void> {
  const last = await appendAccountPage(ids, after)
  if (last !== undefined) {
    await fetchAccountPage(ids, last)
  }
}

export const getAccountIds = async function getAccountIds(): Promise<string[]> {
  logger.info('[TWITCHSETUP] Running getAccountIds')
  const providerIds: string[] = []
  await fetchAccountPage(providerIds)

  if (providerIds.length < 10) {
    logger.info(`[TWITCHEVENTS] joining ${providerIds.length} channels`, { providerIds })
  }
  logger.info(`[TWITCHEVENTS] joining ${providerIds.length} channels`)
  return providerIds
}
