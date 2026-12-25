import { logger } from '@dotabod/shared-utils'

import { redisClient } from '../../db/redis-instance'
import { events } from '../global-event-emitter'
import type { GsiEventData } from '../gsi-event'
import type { GSIHandlerType } from '../gsi-handler-types'
import { gsiHandlers } from '../lib/consts'

interface EventOptions<T = unknown> {
  // oxlint-disable-next-line typescript/method-signature-style -- The bus is untyped. A method lets each registration declare its own payload.
  handler(dotaClient: GSIHandlerType, data: T): Promise<void> | void
  allowMultiAccount?: boolean
}

const runHandler = async (
  options: EventOptions,
  client: GSIHandlerType,
  data: GsiEventData,
  eventName: string
): Promise<void> => {
  try {
    await options.handler(client, data)
  } catch (error) {
    // Every packet fails while Redis is down or, after a restart, still loading
    // its data. The connection logs the outage once.
    const isLoading = error instanceof Error && error.message.startsWith('LOADING')
    if (redisClient.isDown || isLoading) {
      return
    }
    logger.error('Error handling event', { error, eventName, token: client.client.token })
  }
}

class EventHandler {
  registerEvent = <T = unknown>(eventName: string, options: EventOptions<T>) => {
    events.on(eventName, (data, token) => {
      if (!gsiHandlers.has(token)) {
        return
      }
      const client = gsiHandlers.get(token)

      if (!client) {
        return
      }

      // if we disabled the backend processing from somewhere else
      // we shouldn't process events
      if (client.disabled) {
        return
      }

      // if we r offline don't process events
      if (!client.client.stream_online) {
        return
      }

      // dont send events if someone is sharing a computer for another steam account
      if (
        client.client.multiAccount !== undefined &&
        client.client.multiAccount !== 0 &&
        options.allowMultiAccount !== true
      ) {
        return
      }

      // the global emitter is untyped; each registration declares the payload type
      void runHandler(options, client, data, eventName)
    })
  }
}

const eventHandler = new EventHandler()

export default eventHandler
