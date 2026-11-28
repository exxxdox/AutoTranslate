import assert from 'node:assert/strict'
import test from 'node:test'
import { subtitleLines, type Subtitle } from '../src/presentation.ts'

test('a translated final renders complete sentences independently of its recognition window', () => {
  const text = '「现在出发！」她说。价格是 3.14 元。下一站见。'
  const final: Subtitle = { text, stage: 'final', session: 1, segment: 8 }
  assert.deepEqual(subtitleLines(final), ['「现在出发！」她说。', '价格是 3.14 元。', '下一站见。'])
  assert.deepEqual(subtitleLines({ ...final, stage: 'draft' }), [text])
})

test('sentence rows keep translated line breaks and never lose the last unfinished sentence', () => {
  const final: Subtitle = { text: '第一句。\n第二句！  最后一句尚未结束', stage: 'final', session: 1, segment: 8 }
  assert.deepEqual(subtitleLines(final), ['第一句。', '第二句！', '最后一句尚未结束'])
})
