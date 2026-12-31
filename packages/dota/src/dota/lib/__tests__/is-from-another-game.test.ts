import { describe, expect, it } from 'vitest'

import { createPacketStub } from '../../../__tests__/shared-mocks'
import { FOLLOW_MATCH_FOR_MS, isFromAnotherGame } from '../is-from-another-game'

const MAIN = '76561197960265729'
const SMURF = '76561197960265730'
const RUNNING = { customgamename: '', matchid: '101', win_team: 'none' }
const NOW = 1_000_000

const game = (steamid: string, map = RUNNING) =>
  createPacketStub({ map, player: { activity: 'playing', steamid, team_name: 'radiant' } })
const following = (map = RUNNING, multiAccount?: number) => ({
  gsi: game(MAIN, map),
  gsiUpdatedAt: NOW,
  multiAccount,
})
const menu = createPacketStub({})
const leaving = (steamid: string) => createPacketStub({ previously: { player: { steamid } } })

describe(isFromAnotherGame, () => {
  it('ignores other PCs while a match runs', () => {
    expect(isFromAnotherGame(following(), game(SMURF), NOW)).toBeTruthy()
    expect(isFromAnotherGame(following(), menu, NOW)).toBeTruthy()
    expect(isFromAnotherGame(following(), leaving(SMURF), NOW)).toBeTruthy()
  })

  it('accepts everything from the PC of the match', () => {
    const next = game(MAIN, { ...RUNNING, matchid: '102' })
    expect(isFromAnotherGame(following(), next, NOW)).toBeFalsy()
    expect(isFromAnotherGame(following(), leaving(MAIN), NOW)).toBeFalsy()
  })

  it('accepts other PCs once the match is over or its PC is silent', () => {
    const over = { ...RUNNING, win_team: 'radiant' }
    expect(isFromAnotherGame(following(over), game(SMURF), NOW)).toBeFalsy()
    const later = NOW + FOLLOW_MATCH_FOR_MS
    expect(isFromAnotherGame(following(), game(SMURF), later)).toBeTruthy()
    expect(isFromAnotherGame(following(), game(SMURF), later + 1)).toBeFalsy()
  })

  it('does not hold on to anything but a match of the streamer', () => {
    expect(isFromAnotherGame({}, game(SMURF), NOW)).toBeFalsy()
    expect(isFromAnotherGame({ gsi: menu, gsiUpdatedAt: NOW }, game(SMURF), NOW)).toBeFalsy()
    const bots = { ...RUNNING, matchid: '0' }
    expect(isFromAnotherGame(following(bots), game(SMURF), NOW)).toBeFalsy()
    expect(isFromAnotherGame(following(RUNNING, 5), game(SMURF), NOW)).toBeFalsy()
  })
})
