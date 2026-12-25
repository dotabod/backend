import { sendExtensionPubSubBroadcastMessage } from '@twurple/ebs-helper'

import { redisClient } from '../../../db/redis-instance'
import type { GSIHandlerType } from '../../gsi-handler-types'

export const sendExtensionPubSubBroadcastMessageIfChanged = async (
  dotaClient: GSIHandlerType,
  messageToSend: unknown
) => {
  const { client } = dotaClient
  const redisKey = `${client.token}:lastMessage`

  const prevMessageString = await redisClient.client.get(redisKey)

  const currentMessageString = JSON.stringify(messageToSend)

  if (currentMessageString !== prevMessageString) {
    const accountId = client.Account?.providerAccountId ?? ''
    if (!accountId) {
      return
    }

    await sendExtensionPubSubBroadcastMessage(tooltipsConfig, accountId, currentMessageString)
    await redisClient.client.set(redisKey, currentMessageString)
  }
}

const tooltipsConfig = {
  clientId: process.env.TWITCH_EXT_CLIENT_ID ?? '',
  ownerId: process.env.TWITCH_BOT_PROVIDERID ?? '',
  secret: process.env.TWITCH_EXT_SECRET ?? '',
}
