import assert from 'node:assert/strict'
import test from 'node:test'
import { getLocale, nextSubtitle, type Subtitle } from '../src/presentation.ts'
import { defaults } from '../src/desktop.ts'

const preview = { session: 2, segment: 5, stage: 'preview', text: '我会去。' } satisfies Subtitle
const final = { ...preview, stage: 'final', text: '我不会去。' } satisfies Subtitle

test('a final subtitle replaces its preview once', () => {
  assert.equal(nextSubtitle(preview, final), final)
  assert.equal(nextSubtitle(final, preview), final)
})

test('an earlier session or segment cannot restore a stale subtitle', () => {
  const clear = { session: 3, segment: 0, stage: 'clear', text: '' } satisfies Subtitle
  assert.equal(nextSubtitle(clear, final), clear)
  assert.equal(nextSubtitle(final, { ...preview, segment: 4 }), final)
  assert.equal(nextSubtitle(clear, { ...preview, session: 3, segment: 1 }).text, '我会去。')
})

test('a clear event ends the subtitle and rejects a duplicate result', () => {
  const clear = { ...final, stage: 'clear', text: '' } satisfies Subtitle
  assert.equal(nextSubtitle(final, clear), clear)
  assert.equal(nextSubtitle(clear, final), clear)
})

test('a final result may still arrive after its earlier preview clears', () => {
  const clear = { ...preview, stage: 'clear', text: '' } satisfies Subtitle
  const blank = nextSubtitle(preview, clear)
  assert.equal(blank.stage, 'clear')
  assert.equal(nextSubtitle(blank, preview), blank)
  assert.equal(nextSubtitle(blank, final), final)
})

test('the chosen settings language overrides the system language', () => {
  assert.equal(getLocale('en', 'zh-TW'), 'en')
  assert.equal(getLocale(null, 'zh-CN'), 'zh-CN')
  assert.equal(getLocale(null, 'de-DE'), 'en')
})

test('recognition defaults to automatic acceleration', () => {
  assert.equal(defaults.acceleration, 'auto')
})
