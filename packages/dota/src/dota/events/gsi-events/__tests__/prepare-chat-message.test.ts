import { describe, expect, it, vi } from 'vitest'

import {
  createPacketStub,
  createSocketClientStub,
  PRO_SUB,
} from '../../../../__tests__/shared-mocks.js'
import { prepareChatMessage } from '../prepare-chat-message.js'

const features = { chatting: false, translation: true }
const local = { message: '  идём мид  ', player_id: 1 }
const teammate = { ...local, player_id: 2 }
const overlay = { key: 'translateOnOverlay', value: true }
const createClient = () =>
  createSocketClientStub({
    gsi: createPacketStub({ player: { player_slot: 1 } }),
    subscription: PRO_SUB,
  })

describe('in-game chat moderation', () => {
  it('skips unused local and teammate messages, disabled translation and unsupported targets', async () => {
    const moderate = vi.fn<(text?: string) => Promise<string>>()
    const client = createClient()
    await prepareChatMessage(client, local, features, moderate)
    await prepareChatMessage(client, teammate, features, moderate)
    client.settings = [overlay]
    await prepareChatMessage(client, local, { chatting: false, translation: false }, moderate)
    client.settings.push({ key: 'translationLanguage', value: 'th-TH' })
    await prepareChatMessage(client, teammate, features, moderate)
    expect(moderate).not.toHaveBeenCalled()
  })

  it('honors subscription access even with translation configured', async () => {
    const moderate = vi.fn<(text?: string) => Promise<string>>()
    const client = createSocketClientStub({ settings: [overlay] })
    await prepareChatMessage(client, teammate, features, moderate)
    expect(moderate).not.toHaveBeenCalled()
  })

  it('rejects flagged messages before counting or translating', async () => {
    const moderate = vi.fn<(text?: string) => Promise<string>>().mockResolvedValue('***')
    const client = createClient()
    client.settings = [{ key: 'autoTranslate', value: true }]
    await expect(prepareChatMessage(client, teammate, features, moderate)).resolves.toBeNull()
    expect(moderate).toHaveBeenCalledExactlyOnceWith('идём мид')
  })

  it('passes only the moderated text to a supported overlay translation', async () => {
    const moderate = vi.fn<(text?: string) => Promise<string>>().mockResolvedValue('filtered')
    const client = createClient()
    client.settings = [overlay, { key: 'translationLanguage', value: 'pt-BR' }]
    await expect(prepareChatMessage(client, teammate, features, moderate)).resolves.toStrictEqual({
      countChatting: false,
      message: 'filtered',
      translation: { language: 'pt-BR', translateInChat: false, translateOnOverlay: true },
    })
  })

  it('counts only local moderated messages when chatting alerts are enabled', async () => {
    const moderate = vi.fn<(text?: string) => Promise<string>>().mockResolvedValue('filtered')
    const client = createClient()
    client.settings = [{ key: 'chatters', value: { chattingSpamEmote: { enabled: true } } }]
    const chatting = { chatting: true, translation: false }
    await expect(prepareChatMessage(client, teammate, chatting, moderate)).resolves.toBeNull()
    await expect(prepareChatMessage(client, local, chatting, moderate)).resolves.toStrictEqual({
      countChatting: true,
      message: 'filtered',
      translation: null,
    })
    expect(moderate).toHaveBeenCalledExactlyOnceWith('идём мид')
  })
})
