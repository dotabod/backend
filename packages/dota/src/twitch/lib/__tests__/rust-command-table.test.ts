import { describe, expect, it } from 'vitest'

import rust from '../../../../../dota-rs/data/commands.json' with { type: 'json' }
import { DelayedCommands } from '../../../dota/lib/delayed-commands.ts'
import { commandHandler } from './setup-mocks.ts'

await import('../../command-loader.ts')
const { commandClusters } = await import('../suggest-command.ts')

// Only these tests load it. The service does not.
const UNUSED = 'clearsharing'

describe('command table shared with the Rust service', () => {
  it('has the same commands', () => {
    const names = new Set(commandHandler.commands.keys())
    names.delete(UNUSED)

    expect(new Set(rust.commands.map(({ name }) => name))).toStrictEqual(names)
  })

  it.each(rust.commands)('has the same rules for !$name', (command) => {
    const options = commandHandler.commands.get(command.name)

    expect(command).toStrictEqual({
      aliases: options?.aliases ?? [],
      cooldown: options?.cooldown ?? 15_000,
      name: command.name,
      onlyOnline: options?.onlyOnline ?? false,
      permission: options?.permission ?? 0,
      setting: options?.dbkey ?? null,
    })
  })

  it('has the same commands for a new match', () => {
    expect(rust.matchCommands).toStrictEqual(
      DelayedCommands.map(({ command, key }) => [command, key])
    )
  })

  it('has the same suggestions', () => {
    expect(rust.clusters).toStrictEqual(commandClusters)
  })
})
