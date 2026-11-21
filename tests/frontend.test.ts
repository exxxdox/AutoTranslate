import assert from 'node:assert/strict'
import test from 'node:test'
import { getLocale, nextSubtitle, type Subtitle } from '../src/presentation.ts'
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

test('the chosen settings language overrides the system language', () => {
  assert.equal(getLocale('en', 'zh-TW'), 'en')
  assert.equal(getLocale(null, 'zh-CN'), 'zh-CN')
  assert.equal(getLocale(null, 'de-DE'), 'en')
})

test('recognition defaults to automatic acceleration', () => {
  assert.equal(defaults.acceleration, 'auto')
})
