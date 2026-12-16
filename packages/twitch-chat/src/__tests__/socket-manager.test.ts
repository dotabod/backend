import { io as connect } from 'socket.io-client'
import { afterAll, describe, expect, it, vi } from 'vitest'

import {
  emitChatMessage,
  hasDotabodSocket,
  io,
  setupSocketServer,
} from '../utils/socket-manager.ts'

const PORT = 15_005

const send = (text: string) => {
  emitChatMessage('channel', 'viewer', text, {
    channelId: '1',
    commandMessageId: text,
    messageId: text,
    userInfo: { isBroadcaster: false, isMod: false, isSubscriber: true, userId: '2' },
  })
}

describe(setupSocketServer, () => {
  afterAll(async () => {
    await io.close()
  })

  // Prod 2026-09-26: dota reconnected 0.26s after a twitch-chat restart, before the
  // connection handlers were attached, and every command went unanswered for 22h.
  it('hands a client that connects the moment the port opens to its handlers', async () => {
    const onSay = vi.fn<(providerAccountId: string, text: string) => void>()
    setupSocketServer((socket) => {
      socket.on('say', onSay)
    }, PORT)

    const client = connect(`http://localhost:${PORT}`, { transports: ['websocket'] })
    client.emit('say', '123', 'hello')

    await vi.waitFor(() => {
      expect(onSay).toHaveBeenCalledWith('123', 'hello')
    })
    expect(hasDotabodSocket()).toBeTruthy()
    const peer = connect(`http://127.0.0.1:${PORT}`, { transports: ['websocket'] })
    const primary: string[] = []
    const secondary: string[] = []
    client.on('msg', (_channel: string, _viewer: string, text: string) => {
      primary.push(text)
    })
    peer.on('msg', (_channel: string, _viewer: string, text: string) => {
      secondary.push(text)
    })
    try {
      await vi.waitFor(() => {
        expect(io.sockets.sockets.size).toBe(2)
      })
      send('both')
      await vi.waitFor(() => {
        expect(secondary).toStrictEqual(['both'])
      })
      peer.close()
      await vi.waitFor(() => {
        expect(io.sockets.sockets.size).toBe(1)
      })
      send('one')
      await vi.waitFor(() => {
        expect(primary).toStrictEqual(['both', 'one'])
      })
    } finally {
      client.close()
      peer.close()
    }
    await vi.waitFor(() => {
      expect(hasDotabodSocket()).toBeFalsy()
    })
  })
})
