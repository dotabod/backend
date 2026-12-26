import { logger } from '@dotabod/shared-utils'
import axios from 'axios'
import { t } from 'i18next'

import { gsiHandlers } from './lib/consts'
import { say } from './say'

// Store the latest patch info so we can compare with new checks
let latestPatchInfo: { version: string; timestamp: number } | null = null
// Store the last check timestamp
let lastCheckTimestamp = 0
// Dota's site often fails for one check. Only report it once it has been down for a while.
const FAILURES_BEFORE_REPORT = 6
let consecutiveFailures = 0

// API endpoints for Dota 2 patch notes
const DOTA_PATCH_LIST_URL = 'https://www.dota2.com/datafeed/patchnoteslist?language=english'

interface DotaPatchListResponse {
  patches: {
    patch_name: string
    patch_timestamp: number
  }[]
}

const checkForNewDotaPatch = async function checkForNewDotaPatch(): Promise<{
  isNewPatch: boolean
  version: string | null
}> {
  try {
    // Get the list of patches
    const response = await axios.get<DotaPatchListResponse>(DOTA_PATCH_LIST_URL)
    consecutiveFailures = 0

    if (response.data.patches.length === 0) {
      logger.warn('[DotaPatchChecker] No patch data found in API response')
      return { isNewPatch: false, version: null }
    }

    // Get the latest patch from the sorted list (patches are sorted with oldest first, newest last)
    const { patches } = response.data
    const latestPatch = patches.at(-1)
    if (latestPatch === undefined) {
      return { isNewPatch: false, version: null }
    }
    const currentVersion = latestPatch.patch_name
    const currentTimestamp = latestPatch.patch_timestamp

    // Current timestamp for logging
    const now = Math.floor(Date.now() / 1000)

    // If this is the first time checking or after a reboot
    if (latestPatchInfo === null) {
      logger.info(
        `[DotaPatchChecker] Initial patch version: ${currentVersion} (timestamp: ${currentTimestamp})`
      )
      latestPatchInfo = { timestamp: currentTimestamp, version: currentVersion }
      lastCheckTimestamp = now
      return { isNewPatch: false, version: currentVersion }
    }

    // Get current time
    const timeSinceLastCheck = now - lastCheckTimestamp
    lastCheckTimestamp = now

    // Check if there's a new patch by comparing timestamps
    // A patch is new if it's newer than our last known patch AND it was published after our last check
    const isNew =
      currentTimestamp > latestPatchInfo.timestamp &&
      currentTimestamp > lastCheckTimestamp - timeSinceLastCheck

    if (isNew) {
      logger.info(
        `[DotaPatchChecker] New patch detected: ${currentVersion} (timestamp: ${currentTimestamp}, previous: ${latestPatchInfo.version})`
      )
      latestPatchInfo = { timestamp: currentTimestamp, version: currentVersion }
      return { isNewPatch: true, version: currentVersion }
    }

    return { isNewPatch: false, version: currentVersion }
  } catch (error) {
    consecutiveFailures += 1
    const log = consecutiveFailures === FAILURES_BEFORE_REPORT ? logger.error : logger.warn
    log('[DotaPatchChecker] Error checking for new Dota 2 patch:', { error })
    return { isNewPatch: false, version: null }
  }
}

const notifyClientsAboutNewPatch = function notifyClientsAboutNewPatch(version: string): void {
  // Iterate through all connected clients
  for (const [_token, handler] of gsiHandlers.entries()) {
    if (!handler.disabled && handler.client.stream_online) {
      say(
        handler.client,
        t('dotapatch.newPatch', {
          emote: 'PogChamp',
          lng: handler.client.locale,
          version,
        }),
        {
          chattersKey: 'dotapatch',
        }
      )
    }
  }
}

export const initDotaPatchChecker = function initDotaPatchChecker(checkIntervalMinutes = 30): void {
  // Store the current time as the initialization time
  lastCheckTimestamp = Math.floor(Date.now() / 1000)

  // Do an initial check to get the current version without notifying
  checkForNewDotaPatch().catch((error) => {
    logger.error('[DotaPatchChecker] Error during initial patch check:', { error })
  })

  // Set up a repeating timer to check for new patches
  const checkIntervalMs = checkIntervalMinutes * 60 * 1000
  setInterval(async () => {
    try {
      const { isNewPatch, version } = await checkForNewDotaPatch()

      if (isNewPatch && version !== null && version.length > 0) {
        // Notify all connected clients about the new patch
        notifyClientsAboutNewPatch(version)
      }
    } catch (error) {
      logger.error('[DotaPatchChecker] Error in patch check interval:', { error })
    }
  }, checkIntervalMs)

  logger.info(`[DotaPatchChecker] Initialized, checking every ${checkIntervalMinutes} minutes`)
}
