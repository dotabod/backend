import { t } from 'i18next'
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'

import { createPacketStub } from '../../../__tests__/shared-mocks.ts'
import { commandHandler, makeMessage, resetState, state } from './setup-mocks.ts'

// Covers the simple, formatting-only commands (no GSI/DB coupling) dispatched
// via commandHandler.handleMessage(). Companion to commands.integration.test.ts.
const notLive = t('notLive', { emote: 'PauseChamp', lng: 'en' })
const unknownSteam = t('unknownSteam', { lng: 'en' })
const multiAccount = t('multiAccount', {
  lng: 'en',
  url: 'dotabod.com/dashboard/features',
})

beforeEach(() => {
  resetState()
  commandHandler.cooldowns.clear()
})

describe('!dotabod', () => {
  it('chats the dotabod info message', async () => {
    await commandHandler.handleMessage(makeMessage({ content: '!dotabod' }))
    expect(state.chatSayCalls).toHaveLength(1)
    expect(state.chatSayCalls[0].message).toContain('dotabod.com')
    expect(state.chatSayCalls[0].message).toContain('@techleed')
  })
})

describe('!commands', () => {
  it('chats a link to the channel commands page', async () => {
    await commandHandler.handleMessage(makeMessage({ content: '!commands' }))
    expect(state.chatSayCalls).toHaveLength(1)
    expect(state.chatSayCalls[0].message).toContain('dotabod.com/streamer')
  })
})

describe('!version', () => {
  const original = process.env.COMMIT_HASH

  afterEach(() => {
    if (original === undefined) {
      delete process.env.COMMIT_HASH
    } else {
      process.env.COMMIT_HASH = original
    }
  })

  it('reports the unknown-version message when COMMIT_HASH is unset', async () => {
    delete process.env.COMMIT_HASH
    await commandHandler.handleMessage(makeMessage({ content: '!version' }))
    expect(state.chatSayCalls).toHaveLength(1)
    expect(state.chatSayCalls[0].message).toContain('github.com/dotabod/backend')
  })

  it('reports the commit hash and compare URL when COMMIT_HASH is set', async () => {
    process.env.COMMIT_HASH = 'abc1234'
    await commandHandler.handleMessage(makeMessage({ content: '!version' }))
    expect(state.chatSayCalls).toHaveLength(1)
    expect(state.chatSayCalls[0].message).toContain('abc1234')
  })
})

describe('!steam', () => {
  it('chats the steamid.xyz link when a steam32Id is known', async () => {
    await commandHandler.handleMessage(makeMessage({ content: '!steam' }))
    expect(state.chatSayCalls).toHaveLength(1)
    expect(state.chatSayCalls[0].message).toBe('steamid.xyz/99999')
  })

  it('reports unknownSteam when no steam32Id and not multiAccount', async () => {
    await commandHandler.handleMessage(
      makeMessage({ clientOverrides: { steam32Id: null }, content: '!steam' })
    )
    expect(state.chatSayCalls).toHaveLength(1)
    expect(state.chatSayCalls[0].message).toBe(unknownSteam)
  })

  it('reports the multiAccount message when no steam32Id and multiAccount is set', async () => {
    await commandHandler.handleMessage(
      makeMessage({
        clientOverrides: { multiAccount: 440_614_454, steam32Id: null },
        content: '!steam',
      })
    )
    expect(state.chatSayCalls).toHaveLength(1)
    expect(state.chatSayCalls[0].message).toBe(multiAccount)
  })
})

describe('!match', () => {
  it('reports that no current match id exists when there is no live match', async () => {
    await commandHandler.handleMessage(makeMessage({ content: '!match' }))
    expect(state.chatSayCalls).toHaveLength(1)
    expect(state.chatSayCalls[0].message).toBe(t('currentMatchIdNotFound', { lng: 'en' }))
  })

  it('chats the match id when fresh GSI says a match is active', async () => {
    await commandHandler.handleMessage(
      makeMessage({
        clientOverrides: {
          gsi: createPacketStub({
            map: {
              game_state: 'DOTA_GAMERULES_STATE_GAME_IN_PROGRESS',
              matchid: '7777777777',
              win_team: 'none',
            },
            player: { activity: 'playing' },
          }),
          gsiUpdatedAt: Date.now(),
        },
        content: '!match',
      })
    )
    expect(state.chatSayCalls).toHaveLength(1)
    expect(state.chatSayCalls[0].message).toContain('7777777777')
  })

  it('chats the live match id while the streamer is spectating', async () => {
    await commandHandler.handleMessage(
      makeMessage({
        clientOverrides: {
          gsi: createPacketStub({
            hero: { team2: {} },
            map: {
              game_state: 'DOTA_GAMERULES_STATE_GAME_IN_PROGRESS',
              matchid: '8980144969',
              win_team: 'none',
            },
            player: { activity: 'watching', team2: {}, team_name: 'spectator' },
          }),
          gsiUpdatedAt: Date.now(),
        },
        content: '!match',
      })
    )
    expect(state.chatSayCalls).toHaveLength(1)
    expect(state.chatSayCalls[0].message).toBe(t('matchId', { lng: 'en', matchId: '8980144969' }))
  })

  it('explains that Hero Demo does not expose a public match id', async () => {
    await commandHandler.handleMessage(
      makeMessage({
        clientOverrides: {
          gsi: createPacketStub({
            hero: { id: 1 },
            map: {
              customgamename: 'hero_demo',
              game_state: 'DOTA_GAMERULES_STATE_GAME_IN_PROGRESS',
              matchid: '0',
              win_team: 'none',
            },
            player: { activity: 'playing' },
          }),
          gsiUpdatedAt: Date.now(),
        },
        content: '!match',
      })
    )
    expect(state.chatSayCalls).toHaveLength(1)
    expect(state.chatSayCalls[0].message).toBe(t('customGameNoMatchId', { lng: 'en' }))
  })

  it.each([
    ['zero match id', { map: { matchid: '0' }, player: { activity: 'playing' } }, Date.now()],
    [
      'post-game state',
      {
        map: {
          game_state: 'DOTA_GAMERULES_STATE_POST_GAME',
          matchid: '7777777777',
          win_team: 'radiant',
        },
        player: { activity: 'playing' },
      },
      Date.now(),
    ],
    [
      'stale packet',
      {
        map: {
          game_state: 'DOTA_GAMERULES_STATE_GAME_IN_PROGRESS',
          matchid: '7777777777',
          win_team: 'none',
        },
        player: { activity: 'playing' },
      },
      Date.now() - 120_000,
    ],
    [
      'packet without a server receive timestamp',
      {
        map: {
          game_state: 'DOTA_GAMERULES_STATE_GAME_IN_PROGRESS',
          matchid: '7777777777',
          win_team: 'none',
        },
        player: { activity: 'playing' },
      },
      undefined,
    ],
  ])('reports that no current match id exists for a %s', async (_label, gsi, gsiUpdatedAt) => {
    await commandHandler.handleMessage(
      makeMessage({
        clientOverrides: { gsi: createPacketStub(gsi), gsiUpdatedAt },
        content: '!match',
      })
    )
    expect(state.chatSayCalls).toHaveLength(1)
    expect(state.chatSayCalls[0].message).toBe(t('currentMatchIdNotFound', { lng: 'en' }))
  })

  it('blocks when the stream is offline (onlyOnline gate)', async () => {
    await commandHandler.handleMessage(
      makeMessage({
        clientOverrides: { stream_online: false },
        content: '!match',
      })
    )
    expect(state.chatSayCalls).toHaveLength(1)
    expect(state.chatSayCalls[0].message).toBe(notLive)
  })
})

describe('!song', () => {
  const realFetch = globalThis.fetch
  const origApiKey = process.env.LASTFM_API_KEY

  const lastFmSettings = [
    { key: 'commandLastFm', value: true },
    { key: 'lastFmUsername', value: 'someuser' },
  ]

  const mockLastFm = function mockLastFm(payload: unknown) {
    globalThis.fetch = vi.fn<typeof fetch>(
      async () =>
        await Promise.resolve(
          new Response(JSON.stringify(payload), {
            headers: { 'Content-Type': 'application/json' },
            status: 200,
          })
        )
    )
  }

  beforeAll(() => {
    process.env.LASTFM_API_KEY = 'test-key'
  })

  afterAll(() => {
    if (origApiKey === undefined) {
      delete process.env.LASTFM_API_KEY
    } else {
      process.env.LASTFM_API_KEY = origApiKey
    }
  })

  afterEach(() => {
    globalThis.fetch = realFetch
  })

  it('reports lastFmNotConfigured when the command is enabled but no username is set', async () => {
    await commandHandler.handleMessage(
      makeMessage({
        clientOverrides: { settings: [{ key: 'commandLastFm', value: true }] },
        content: '!song',
      })
    )
    expect(state.chatSayCalls).toHaveLength(1)
    expect(state.chatSayCalls[0].message).toBe(t('lastFmNotConfigured', { lng: 'en' }))
  })

  it('blocks when the stream is offline (onlyOnline gate)', async () => {
    await commandHandler.handleMessage(
      makeMessage({
        clientOverrides: { stream_online: false },
        content: '!song',
      })
    )
    expect(state.chatSayCalls).toHaveLength(1)
    expect(state.chatSayCalls[0].message).toBe(notLive)
  })

  // Last.fm returns HTML-encoded entities in track/artist/album names
  // (e.g. `&#39;` for `'`, `&amp;` for `&`). Forwarding those to chat verbatim
  // shows up as the literal `&#39;` — observed in production on
  // "Fuck Wit Dre Day (And Everybody&#39;s Celebratin&#39;)".
  it('decodes HTML entities from Last.fm in the chat message', async () => {
    // Simulate the wire format Last.fm actually sends.
    mockLastFm({
      recenttracks: {
        '@attr': {},
        track: [
          {
            '@attr': { nowplaying: 'true' },
            album: { '#text': 'The Chronic' },
            artist: { '#text': 'Dr. Dre &amp; Friends' },
            name: 'Fuck Wit Dre Day (And Everybody&#39;s Celebratin&#39;)',
          },
        ],
      },
    })

    await commandHandler.handleMessage(
      makeMessage({
        clientOverrides: { settings: lastFmSettings },
        content: '!song',
      })
    )

    expect(state.chatSayCalls).toHaveLength(1)
    const msg = state.chatSayCalls[0].message
    expect(msg).not.toContain('&#39;')
    expect(msg).not.toContain('&amp;')
    expect(msg).toContain("Everybody's Celebratin'")
    expect(msg).toContain('Dr. Dre & Friends')
    expect(msg).toContain('[The Chronic]')
  })

  it('runs artist/title/album through moderateText before emitting', async () => {
    state.moderateTextOverride = (text?: string | string[]) => {
      if (typeof text !== 'string') {
        return text
      }
      // Pretend the filter redacted these fields.
      if (text === 'Bad Artist') {
        return '***'
      }
      if (text === 'Bad Title') {
        return '***'
      }
      if (text === 'Bad Album') {
        return '***'
      }
      return text
    }
    mockLastFm({
      recenttracks: {
        '@attr': {},
        track: [
          {
            '@attr': { nowplaying: 'true' },
            album: { '#text': 'Bad Album' },
            artist: { '#text': 'Bad Artist' },
            name: 'Bad Title',
          },
        ],
      },
    })

    await commandHandler.handleMessage(
      makeMessage({
        clientOverrides: { settings: lastFmSettings },
        content: '!song',
      })
    )

    expect(state.chatSayCalls).toHaveLength(1)
    const msg = state.chatSayCalls[0].message
    expect(msg).not.toContain('Bad Artist')
    expect(msg).not.toContain('Bad Title')
    expect(msg).not.toContain('Bad Album')
    expect(msg).toContain('***')
  })

  it('reports songError when Last.fm answers with an error', async () => {
    mockLastFm({ error: 6, message: 'User not found' })

    await commandHandler.handleMessage(
      makeMessage({ clientOverrides: { settings: lastFmSettings }, content: '!song' })
    )

    expect(state.chatSayCalls).toHaveLength(1)
    expect(state.chatSayCalls[0].message).toBe(t('songError', { lng: 'en' }))
  })

  it('reports songNotPlaying when Last.fm has no current track', async () => {
    mockLastFm({
      recenttracks: {
        '@attr': {},
        track: [
          {
            artist: { '#text': 'Dr. Dre' },
            name: 'Nuthin But A G Thang',
            album: { '#text': 'The Chronic' },
            // no @attr.nowplaying → not currently playing
            date: { '#text': '...', uts: '1700000000' },
          },
        ],
      },
    })

    await commandHandler.handleMessage(
      makeMessage({
        clientOverrides: { settings: lastFmSettings },
        content: '!song',
      })
    )

    expect(state.chatSayCalls).toHaveLength(1)
    expect(state.chatSayCalls[0].message).toBe(t('songNotPlaying', { lng: 'en' }))
  })
})
