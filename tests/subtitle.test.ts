import assert from 'node:assert/strict'
import test from 'node:test'
import { subtitleLines, type Subtitle } from '../src/presentation.ts'

test('a recognition segment stays in one subtitle block from draft to final', () => {
  const text = '「现在出发！」她说。价格是 3.14 元。下一站见。'
  const final: Subtitle = { text, stage: 'final', session: 1, segment: 8 }
  assert.deepEqual(subtitleLines(final), [text])
  assert.deepEqual(subtitleLines({ ...final, stage: 'draft' }), [text])
})

test('a final keeps all text in one block even when the translation includes a line break', () => {
  const text = '第一句。\n第二句！  最后一句尚未结束'
  assert.deepEqual(subtitleLines({ text, stage: 'final', session: 1, segment: 8 }), [text])
})
