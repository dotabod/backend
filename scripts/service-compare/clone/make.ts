// Writes packets and what happens around them, for run.ts to replay.
//   make.ts saved <second>      the matches in MongoDB's `dump`, on accounts of the clone
//   make.ts scenarios <second>  recorded matches, bent into situations that are rare
// The second since 1970 is the one that run.ts gets as `--from`.
import { readLines } from './data.js'
import { playSaved } from './saved.js'
import { playScenarios } from './scenarios.js'
import { Script, targetsSchema } from './script.js'
import type { Target } from './script.js'

const readTargets = async (): Promise<Target[]> => {
  const lines = await Array.fromAsync(readLines('targets.json'))
  return targetsSchema.parse(JSON.parse(lines.join('')))
}

const [name, start] = process.argv.slice(2)
const script = new Script(Number(start))
const targets = await readTargets()
await (name === 'saved' ? playSaved(script, targets) : playScenarios(script, targets))
script.save(name)
