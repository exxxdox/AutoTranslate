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

function finalLines(text: string) {
  return subtitleLines({ text, stage: 'final', session: 1, segment: 8 })
}

test('a named speaker attribution stays with the quotation before it', () => {
  assert.deepEqual(
    finalLines('“快上车！”小王喊道。车门马上就要关了。'),
    ['“快上车！”小王喊道。', '车门马上就要关了。'],
  )
  assert.deepEqual(
    finalLines('「会议推迟了！」 李老师低声说。秘书确认了时间。'),
    ['「会议推迟了！」 李老师低声说。', '秘书确认了时间。'],
  )
  assert.deepEqual(
    finalLines('“原地等我！”这是小说。真有意思。'),
    ['“原地等我！”', '这是小说。', '真有意思。'],
  )
})

test('connected speech stays together across punctuation inside and after balanced quotes', () => {
  assert.deepEqual(
    finalLines('她说：“快走！别回头！”然后关上了门。灯熄了。'),
    ['她说：“快走！别回头！”然后关上了门。', '灯熄了。'],
  )
  assert.deepEqual(
    finalLines('他问：「谁喊了『快走！』？外面有人吗？」没人回答。'),
    ['他问：「谁喊了『快走！』？外面有人吗？」', '没人回答。'],
  )
  assert.deepEqual(
    finalLines('“原地等我！” “知道了。”'),
    ['“原地等我！”', '“知道了。”'],
  )
  assert.deepEqual(
    finalLines('她说：“门关了。我们先回去。'),
    ['她说：“门关了。', '我们先回去。'],
  )
  assert.deepEqual(
    finalLines('她说：“你先走！”然后，他回到了屋里。'),
    ['她说：“你先走！”', '然后，他回到了屋里。'],
  )
})

test('English titles are kept with names while plain periods and hard line breaks are respected', () => {
  assert.deepEqual(
    finalLines('请让 Dr. Wang 先进去。其他人等一下。'),
    ['请让 Dr. Wang 先进去。', '其他人等一下。'],
  )
  assert.deepEqual(
    finalLines('请找 Prof. Chen 或 Ms. Li。 Meet here. Then wait.'),
    ['请找 Prof. Chen 或 Ms. Li。', 'Meet here.', 'Then wait.'],
  )
  assert.deepEqual(finalLines('称号是 Dr.\nWang 在下一行。'), ['称号是 Dr.', 'Wang 在下一行。'])
})
