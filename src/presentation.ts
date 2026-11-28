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

export function subtitleLines(subtitle: Subtitle): string[] {
  if (subtitle.stage === 'draft') return [subtitle.text]
  if (subtitle.stage === 'clear') return []
  // Sentence breaks belong to the translated text. The entire recognition window still reaches MT as context.
  const lines: string[] = []
  for (const item of sentenceSegmenter.segment(subtitle.text)) {
    const line = item.segment.trim()
    if (!line) continue
    const previous = lines.at(-1)
    // Keep a short speaker tag with its preceding quote.
    if (previous && /[」』”’"]$/u.test(previous) && /^(?:[他她我你您](?:们)?)(?:说道|问道|回答|说|问|答|喊|道)[，。！？,.!?]?$/u.test(line)) {
      lines[lines.length - 1] = previous + line
    } else {
      lines.push(line)
    }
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
