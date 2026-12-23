import type { SourceLanguageCode, TargetLanguageCode } from 'deepl-node'

// Slang DeepL misreads, spelled out in words it handles. Only add a term after
// checking that DeepL gets it wrong with the context and language we send: most
// lingo (рош, 肉山, 跳刀) is already fine, and extra rewrites make it worse.
const RUSSIAN_SLANG = new Map([
  ['аега', 'аегис'],
  ['аегой', 'аегисом'],
  ['аегу', 'аегис'],
  ['акс', 'Axe'],
  ['ам', 'Anti-Mage'],
  ['бара', 'Spirit Breaker'],
  ['бф', 'Battle Fury'],
  ['гем', 'Gem of True Sight'],
  ['го', 'давай'],
  ['гоу', 'давай'],
  ['кура', 'курьер'],
  ['куре', 'курьеру'],
  ['куру', 'курьера'],
  ['лега', 'Legion Commander'],
  ['ливнул', 'вышел из игры'],
  ['ливнула', 'вышла из игры'],
  ['ливнули', 'вышли из игры'],
  ['линка', "Linken's Sphere"],
  ['линку', "Linken's Sphere"],
  ['мисс', 'пропал'],
  ['мкб', 'Monkey King Bar'],
  ['сап', 'саппорт'],
  ['сапы', 'саппорты'],
  ['сейв', 'помощь'],
  ['ск', 'Sand King'],
  ['сс', 'пропал'],
  ['сф', 'Shadow Fiend'],
  ['тракса', 'Drow Ranger'],
  ['фура', "Nature's Prophet"],
  ['хг', 'хайграунд'],
  ['цм', 'Crystal Maiden'],
])

// Chinese has no spaces, so the first match wins: list 小鱼人 before 小鱼.
const CHINESE_SLANG = new Map([
  ['买鸡', '买信使'],
  ['假眼', 'Observer Ward'],
  ['冰女', 'Crystal Maiden'],
  ['剑圣', 'Juggernaut'],
  ['小强', 'Nyx Assassin'],
  ['小牛', 'Earthshaker'],
  ['小鱼人', 'Slark'],
  ['小鱼', 'Slark'],
  ['小黑', 'Drow Ranger'],
  ['屠夫', 'Pudge'],
  ['开雾', '使用诡计之雾'],
  ['拍拍', 'Ursa'],
  ['敌法', 'Anti-Mage'],
  ['水人', 'Morphling'],
  ['火女', 'Lina'],
  ['火枪', 'Sniper'],
  ['电魂', 'Razor'],
  ['白牛', 'Spirit Breaker'],
  ['真眼', 'Sentry Ward'],
  ['羊刀', 'Scythe of Vyse'],
  ['老鹿', 'Leshrac'],
  ['船长', 'Kunkka'],
  ['蓝猫', 'Storm Spirit'],
  ['蚂蚁', 'Weaver'],
  ['骷髅王', 'Wraith King'],
  ['黑鸟', 'Outworld Destroyer'],
])

const SPANISH_SLANG = new Map([
  ['feedea', 'muere mucho'],
  ['feedeando', 'muriendo mucho'],
  ['feedear', 'morir'],
  ['feedees', 'mueras'],
  ['gankeen', 'hagan gank'],
  ['manco', 'noob'],
  ['mancos', 'noobs'],
  ['pusheen', 'hagan push'],
  ['smokeen', 'usen smoke'],
  ['tepea', 'usa tp'],
  ['tepeen', 'usen tp'],
])

const PORTUGUESE_SLANG = new Map([
  ['bora', 'vamos'],
  ['cade', 'cadê'],
  ['nao', 'não'],
  ['vc', 'você'],
  ['vcs', 'vocês'],
])

const LATIN_SLANG: [SourceLanguageCode, Map<string, string>][] = [
  ['es', SPANISH_SLANG],
  ['pt', PORTUGUESE_SLANG],
]

const WORD = /[\p{L}\p{M}\p{N}]+/gu
const CHINESE_TERMS = new RegExp([...CHINESE_SLANG.keys()].join('|'), 'gu')
// Ukrainian, Belarusian, Serbian, Macedonian and Kazakh letters.
const NON_RUSSIAN_CYRILLIC = /[іїєґўјљњћђџѓќѕәғқңөұүһ]/iu

const expandWords = function expandWords(message: string, slang: Map<string, string>): string {
  return message.replaceAll(WORD, (word) => slang.get(word.toLowerCase()) ?? word)
}

interface PreparedLingo {
  // Null lets DeepL detect the language.
  sourceLanguage: SourceLanguageCode | null
  text: string
}

// DeepL guesses Bulgarian, Kyrgyz or Japanese for two-word Russian and Chinese
// messages, so name the language when the script or the slang gives it away.
export const prepareDotaLingo = function prepareDotaLingo(
  message: string,
  targetLanguage: TargetLanguageCode
): PreparedLingo {
  const unchanged: PreparedLingo = { sourceLanguage: null, text: message }

  if (/\p{Script=Cyrillic}/u.test(message)) {
    return targetLanguage === 'ru' || NON_RUSSIAN_CYRILLIC.test(message)
      ? unchanged
      : { sourceLanguage: 'ru', text: expandWords(message, RUSSIAN_SLANG) }
  }

  if (/\p{Script=Han}/u.test(message)) {
    const isJapanese = /[\p{Script=Hiragana}\p{Script=Katakana}]/u.test(message)
    if (isJapanese || targetLanguage.startsWith('zh')) {
      return unchanged
    }
    const text = message.replaceAll(CHINESE_TERMS, (term) => CHINESE_SLANG.get(term) ?? term)
    return { sourceLanguage: 'zh', text }
  }

  for (const [language, slang] of LATIN_SLANG) {
    const text = expandWords(message, slang)
    if (text !== message && !targetLanguage.startsWith(language)) {
      return { sourceLanguage: language, text }
    }
  }
  return unchanged
}
