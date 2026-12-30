// Writes the parts of dotaconstants that the Rust service uses. Run it after updating the
// package, then format the files:
//   tsx packages/dota/src/scripts/export-rust-game-data.ts
import { writeFileSync } from 'node:fs'

import DOTA_ABILITIES from 'dotaconstants/build/abilities.json' with { type: 'json' }
import DOTA_AGHS from 'dotaconstants/build/aghs_desc.json' with { type: 'json' }
import DOTA_HERO_ABILITIES from 'dotaconstants/build/hero_abilities.json' with { type: 'json' }
import DOTA_ITEM_IDS from 'dotaconstants/build/item_ids.json' with { type: 'json' }
import DOTA_ITEMS from 'dotaconstants/build/items.json' with { type: 'json' }
import { z } from 'zod'

interface Skill {
  description: string
  title: string
}

const abilities = z
  .record(
    z.string(),
    z.object({
      desc: z.string().optional(),
      dname: z.string().optional(),
      is_innate: z.boolean().optional(),
    })
  )
  .parse(DOTA_ABILITIES)
const items = z.record(z.string(), z.object({ dname: z.string().optional() })).parse(DOTA_ITEMS)

const findInnate = function findInnate(names: string[]): Skill | null {
  for (const name of names) {
    const ability = abilities[name]
    if (ability?.is_innate === true && ability.dname !== undefined && ability.desc !== undefined) {
      return { description: ability.desc, title: ability.dname }
    }
  }
  return null
}

export const buildHeroSkills = function buildHeroSkills() {
  const innates = new Map(
    Object.entries(DOTA_HERO_ABILITIES).map(([hero, entry]) => [hero, findInnate(entry.abilities)])
  )
  return DOTA_AGHS.map((hero) => ({
    hero: hero.hero_name,
    innate: innates.get(hero.hero_name) ?? null,
    scepter: hero.has_scepter
      ? { description: hero.scepter_desc, title: hero.scepter_skill_name }
      : null,
    shard: hero.has_shard ? { description: hero.shard_desc, title: hero.shard_skill_name } : null,
  }))
}

export const buildItems = function buildItems() {
  return Object.entries(DOTA_ITEM_IDS).map(([id, key]) => ({
    id: Number(id),
    key,
    name: items[key]?.dname ?? null,
  }))
}

if (process.argv[1] === import.meta.filename) {
  const folder = new URL('../../../dota-rs/data/', import.meta.url)
  writeFileSync(new URL('hero_skills.json', folder), JSON.stringify(buildHeroSkills()))
  writeFileSync(new URL('items.json', folder), JSON.stringify(buildItems()))
}
