import { heroes } from './hero-list'
import type { HeroEntry } from './hero-list'

export type HeroNames = `npc_dota_hero_${string}`

const HERO_PREFIX = 'npc_dota_hero_'
const VALID_HERO_SLUG = /^[a-z][a-z0-9_]*$/u
const UNKNOWN_HERO_NAME = 'Unknown Hero'

const formatFallbackHeroName = function formatFallbackHeroName(name: string): string {
  if (!name.startsWith(HERO_PREFIX)) {
    return UNKNOWN_HERO_NAME
  }

  const slug = name.slice(HERO_PREFIX.length)
  if (!VALID_HERO_SLUG.test(slug)) {
    return UNKNOWN_HERO_NAME
  }

  return slug
    .split('_')
    .filter((part) => part.length > 0)
    .map((part) => part[0].toUpperCase() + part.slice(1))
    .join(' ')
}

export const isKnownHero = function isKnownHero(name?: string | null): boolean {
  return name !== null && name !== undefined && Object.hasOwn(heroes, name)
}

export default function handleGetHero(name?: string | null): HeroEntry | null {
  if (name === null || name === undefined || name.length < 3) {
    return null
  }

  if (Object.hasOwn(heroes, name)) {
    return heroes[name]
  }

  return {
    alias: [],
    id: 0,
    localized_name: formatFallbackHeroName(name),
  }
}
