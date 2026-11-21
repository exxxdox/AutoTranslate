import assert from 'node:assert/strict'
import test from 'node:test'
import { formatSpeechLanguages, getLocale, nextSubtitle, rollSubtitles, type Subtitle, type SubtitleRoll } from '../src/presentation.ts'
import { defaults } from '../src/desktop.ts'

const final = { session: 2, segment: 5, stage: 'final', text: '我不会去。' } satisfies Subtitle

test('a provisional event from an older runtime is ignored even for a new segment', () => {
  const draft = { ...final, segment: 6, stage: 'preview', text: '我会去。' } as unknown as Subtitle
  assert.equal(nextSubtitle(final, draft), final)
})

test('an earlier session or segment cannot restore a stale subtitle', () => {
  const clear = { session: 3, segment: 0, stage: 'clear', text: '' } satisfies Subtitle
  assert.equal(nextSubtitle(clear, final), clear)
  assert.equal(nextSubtitle(final, { ...final, segment: 4 }), final)
  assert.equal(nextSubtitle(clear, { ...final, session: 3, segment: 1 }).text, final.text)
})

test('a clear event ends the subtitle and rejects a duplicate result', () => {
  const clear = { ...final, stage: 'clear', text: '' } satisfies Subtitle
  assert.equal(nextSubtitle(final, clear), clear)
  assert.equal(nextSubtitle(clear, final), clear)
})

test('new subtitles keep up to three segments in reading order', () => {
  const empty: SubtitleRoll = { latest: { ...final, segment: 0, stage: 'clear' }, visible: [] }
  const lines = [5, 6, 7, 8].map(segment => ({ ...final, segment, text: String(segment) }))
  let roll = rollSubtitles(empty, lines[0])
  roll = rollSubtitles(roll, lines[1])
  assert.deepEqual(roll.visible, lines.slice(0, 2))
  roll = rollSubtitles(roll, lines[2])
  const filled = rollSubtitles(roll, lines[3])
  assert.deepEqual(filled.visible, lines.slice(1))
  assert.equal(rollSubtitles(filled, lines[2]), filled)
  assert.equal(rollSubtitles(filled, lines[3]), filled)
})

test('clearing or receiving a new session removes the old subtitle history', () => {
  const existing: SubtitleRoll = { latest: final, visible: [final] }
  const clear: Subtitle = { ...final, stage: 'clear', text: '' }
  const cleared = rollSubtitles(existing, clear)
  assert.deepEqual(cleared.visible, [])
  assert.equal(rollSubtitles(cleared, final), cleared)
  const newSession = { ...final, session: 3, segment: 1, text: '新的场景。' }
  assert.deepEqual(rollSubtitles(existing, newSession).visible, [newSession])
})

test('the chosen settings language overrides the system language', () => {
  assert.equal(getLocale('en', 'zh-TW'), 'en')
  assert.equal(getLocale(null, 'zh-CN'), 'zh-CN')
  assert.equal(getLocale(null, 'de-DE'), 'en')
})

test('recognition defaults to automatic acceleration', () => {
  assert.equal(defaults.acceleration, 'auto')
})

test('recognition defaults to the lightweight Whisper Base preset', () => {
  assert.equal(defaults.asrModel, 'low')
})

test('speech language names follow the interface locale and distinguish unsupported detections', () => {
  const supported = ['zh', 'en', 'ja', 'ko']
  assert.deepEqual(formatSpeechLanguages('zh-CN', 'ja', supported), {
    detected: '日语', supported: '中文、英语、日语和韩语',
  })
  assert.deepEqual(formatSpeechLanguages('en', 'fr', supported), {
    detected: 'French', supported: 'Chinese, English, Japanese, and Korean',
  })
  assert.equal(formatSpeechLanguages('en', null, supported).detected, null)
  assert.equal(formatSpeechLanguages('en', 'invalid_code', supported).detected, 'invalid_code')
})
