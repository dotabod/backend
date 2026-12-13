// Leave room for the two UTF-16 units twitch-chat adds on a duplicate retry.
export const TWITCH_REPLY_LIMIT = 500 - 2

type FormatReply = (text: string) => string

export const fitChatPart = function fitChatPart(
  part: string,
  format: FormatReply,
  limit = TWITCH_REPLY_LIMIT
): string {
  if (format(part).length <= limit) {
    return part
  }

  // Search at code point boundaries, but measure the complete localized line
  // in UTF-16 units, including any prefix, disclaimer and ellipsis.
  const characters: string[] = []
  for (const character of part) {
    characters.push(character)
  }
  let left = 0
  let right = characters.length
  let best = ''
  while (left <= right) {
    const mid = Math.floor((left + right) / 2)
    const candidate = `${characters.slice(0, mid).join('')}…`
    if (format(candidate).length <= limit) {
      best = candidate
      left = mid + 1
    } else {
      right = mid - 1
    }
  }
  return best
}

// Keep each hero stat or speaker's line whole unless it cannot fit by itself.
export const splitChatReplies = function splitChatReplies(
  parts: string[],
  separator: string,
  format: FormatReply = (text) => text,
  limit = TWITCH_REPLY_LIMIT
): string[] {
  const replies: string[] = []
  let current = ''

  for (const part of parts) {
    const candidate = current ? `${current}${separator}${part}` : part
    if (format(candidate).length <= limit) {
      current = candidate
      continue
    }

    if (current) {
      replies.push(format(current))
    }
    current = fitChatPart(part, format, limit)
  }

  if (current) {
    replies.push(format(current))
  }
  return replies
}
