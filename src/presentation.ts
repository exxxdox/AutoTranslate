export type Subtitle = {
  text: string
  stage: 'draft' | 'final' | 'clear'
  session: number
  segment: number
  revision?: number
  backlogged?: boolean
}

export type SubtitleRoll = { latest: Subtitle; visible: readonly Subtitle[] }

const MAX_VISIBLE_SUBTITLES = 3
const MAX_BACKLOG_SUBTITLES = 6
const sentenceSegmenter = new Intl.Segmenter('zh-CN', { granularity: 'sentence' })
const quoteEnds = new Map([['「', '」'], ['『', '』'], ['“', '”'], ['‘', '’'], ['"', '"']])
const shortSpeaker = /^(?:(?:[他她我你您](?:们)?|[小老阿]\p{Script=Han})(?:说道|问道|回答|说|问|答|喊|道)|\p{Script=Han}{1,8}(?:说道|问道|答道|喊道|反问道|补充道|解释道|低声说|大声说))[，。！？,.!?]?$/u
const titlePeriod = /(?<![\p{L}\p{N}])(?:Dr|Mr|Mrs|Ms|Prof|Rev|Capt|Lt|Col|Sgt)\.$/u
const quoteContinuation = /^(?:之前|以后|之后|的时候|(?:然后|接着|随后)(?=\p{Script=Han}))/u

function matchedQuotes(text: string): [start: number, end: number][] {
  const open: { index: number; expected: string }[] = []
  const matched: [number, number][] = []
  // Match pairs before suppressing boundaries so an unclosed quote cannot absorb later sentences.
  for (let index = 0; index < text.length; index++) {
    const mark = text[index]
    const previous = open.at(-1)
    if (previous && previous.expected === mark) {
      // A curly apostrophe inside an English word does not close a quotation.
      if (mark === '’' && /[A-Za-z]’[A-Za-z]/u.test(text.slice(index - 1, index + 2))) continue
      matched.push([previous.index, index + 1])
      open.pop()
    } else {
      const expected = quoteEnds.get(mark)
      if (expected) open.push({ index, expected })
    }
  }
  return matched
}

export function subtitleLines(subtitle: Subtitle): string[] {
  if (subtitle.stage === 'draft') return [subtitle.text]
  if (subtitle.stage === 'clear') return []
  // Sentence breaks belong to the translated text. The entire recognition window still reaches MT as context.
  const { text } = subtitle
  const parts = [...sentenceSegmenter.segment(text)]
  const quotes = matchedQuotes(text)
  const lines: string[] = []
  let start = 0
  for (const [index, { index: offset, segment }] of parts.entries()) {
    const end = offset + segment.length
    const next = parts[index + 1]?.segment.trim()
    const content = segment.trimEnd()
    if (next && !/[\r\n\u2028\u2029]\s*$/u.test(segment)) {
      if (quotes.some(([opening, closing]) => opening < end && end < closing)) continue
      if (titlePeriod.test(content) && /^\p{Lu}/u.test(next)) continue
      if (/[」』”’"]$/u.test(content)) {
        if (shortSpeaker.test(next)) continue
        const quote = quotes.find(([, closing]) => closing === offset + content.length)
        // A continuation after a reported quotation can still belong to the enclosing sentence.
        if (quote && /[:：]\s*$/u.test(text.slice(start, quote[0])) && quoteContinuation.test(next)) continue
      }
    }
    const line = text.slice(start, end).trim()
    if (line) lines.push(line)
    start = end
  }
  return lines
}

export function nextSubtitle(current: Subtitle, incoming: Subtitle): Subtitle {
  // Older preview messages have no revision ordering and cannot overwrite streamed text.
  if (incoming.stage !== 'draft' && incoming.stage !== 'final' && incoming.stage !== 'clear') return current
  // Prevent a late reply from putting expired text back in the overlay.
  const order = incoming.session - current.session || incoming.segment - current.segment
  if (order !== 0) return order > 0 ? incoming : current
  if (current.stage === 'clear') {
    // A nonzero clear revision means an unfinalized draft timed out.
    const expiredDraft = current.revision ?? 0
    return expiredDraft > 0 && incoming.stage === 'final' && (incoming.revision ?? 0) > expiredDraft
      ? incoming : current
  }
  if (incoming.stage === 'clear') return incoming
  const revision = (incoming.revision ?? 0) - (current.revision ?? 0)
  return revision > 0 || (revision === 0 && current.stage === 'draft' && incoming.stage === 'final') ? incoming : current
}

export function rollSubtitles(current: SubtitleRoll, incoming: Subtitle): SubtitleRoll {
  const latest = nextSubtitle(current.latest, incoming)
  if (incoming.stage !== 'clear') {
    const existing = current.visible.find(line => line.session === incoming.session && line.segment === incoming.segment)
    if (existing) {
      if (nextSubtitle(existing, incoming) === existing) return current
      return { latest, visible: current.visible.map(line => line === existing ? incoming : line) }
    }
  }
  if (latest === current.latest) return current
  if (latest.stage === 'clear') return { latest, visible: [] }

  const previous = latest.session === current.latest.session ? current.visible : []
  // Keep the extra rows until the burst clears so the last queued result does not remove them.
  const limit = latest.backlogged || previous.some(line => line.backlogged) || previous.length > MAX_VISIBLE_SUBTITLES
    ? MAX_BACKLOG_SUBTITLES : MAX_VISIBLE_SUBTITLES
  return { latest, visible: [...previous, latest].slice(-limit) }
}

export function getLocale(choice: string | null, browserLanguage: string): 'zh-CN' | 'en' {
  if (choice === 'en' || choice === 'zh-CN') return choice
  if (choice === 'zh') return 'zh-CN'
  return /^zh(?:-|$)/i.test(browserLanguage) ? 'zh-CN' : 'en'
}

export function formatSpeechLanguages(locale: 'zh-CN' | 'en', detected: string | null, supported: readonly string[]) {
  const names = new Intl.DisplayNames(locale, { type: 'language' })
  function name(code: string): string {
    try {
      return names.of(code) ?? code
    } catch {
      // Whisper codes outside the formatter's repertoire remain visible.
      return code
    }
  }
  return {
    detected: detected ? name(detected) : null,
    supported: new Intl.ListFormat(locale).format(supported.map(name)),
  }
}
