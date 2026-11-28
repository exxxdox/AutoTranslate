import assert from 'node:assert/strict'
import test from 'node:test'
import { formatSpeechLanguages, getLocale, nextSubtitle, rollSubtitles, type Subtitle, type SubtitleRoll } from '../src/presentation.ts'
import { defaults, gpuDraftInstallNotice, modelDownloadState, setSubtitleStyle, type Timing } from '../src/state.ts'
import { applyTrace, emptyTrace } from '../src/trace.ts'
import { dashboardTiming, pipelineSteps } from '../src/dashboard.ts'

test('the dashboard preserves the last timing through stop and waits for the next run', () => {
  const sample: Timing = { session: 2, segment: 3, speechMs: 100, segmentationMs: 0, asrQueueMs: 0,
    asrMs: 0, translationQueueMs: 0, translationMs: 0, dispatchMs: 0, endToDispatchMs: 0 }
  assert.equal(dashboardTiming(sample, 'running', 2), sample)
  assert.equal(dashboardTiming(sample, 'stopping', 3), sample)
  assert.equal(dashboardTiming(sample, 'idle', 4), sample)
  assert.equal(dashboardTiming(sample, 'starting', 5), null)
  assert.equal(dashboardTiming(sample, 'running', 5), null)
  assert.equal(dashboardTiming(null, 'running', 5), null)
})

test('the capture station waits until the running pipeline opens the audio device', () => {
  assert.equal(pipelineSteps('en', true, emptyTrace, null, false).capture.label, 'captureWaiting')
  assert.equal(pipelineSteps('en', true, emptyTrace, null, true).capture.label, 'stepMonitoring')
})

test('the dashboard identifies which stage dropped audio or a final', () => {
  const trace = applyTrace(emptyTrace, { kind: 'loss', session: 2, captureMs: 250, recognitionFinals: 1, translationFinals: 2 })
  const stations = pipelineSteps('en', true, trace, null, true)
  assert.equal(stations.capture.note, 'Dropped audio · 250 ms')
  assert.equal(stations.asrStation.note, 'Dropped finals · 1')
  assert.equal(stations.translationStation.note, 'Dropped finals · 2')
})

test('the dashboard preserves the latest cut and each worker’s current segment while new audio buffers', () => {
  const steps = pipelineSteps('en', true, {
    session: 2,
    audio: { kind: 'audio', session: 2, speech: false, rms: 0, gain: 1, probability: 0, bufferedMs: 600, silenceMs: 200, endSilenceMs: 300 },
    turn: { kind: 'turn', session: 2, segment: 9, probability: 0.18, accepted: false },
    segment: { kind: 'segment', session: 2, segment: 8, phase: 'draft', audioMs: 900, speechMs: 700, cut: 'preview', pending: 2 },
    recognition: { kind: 'recognition', session: 2, segment: 8, phase: 'draft', state: 'working' },
    translation: { kind: 'translation', session: 2, segment: 7, phase: 'final', state: 'working', route: 'hyMt' },
    dispatch: { kind: 'dispatch', session: 2, segment: 6, phase: 'final' },
  }, null, true)
  assert.deepEqual(steps.vadStation, { state: 'idle', label: 'stepQuiet', detail: '0%' })
  assert.deepEqual(steps.smartTurnLive, { state: 'held', label: 'turnHeld', detail: '#9 · 18%' })
  assert.deepEqual(steps.segmentStation, { state: 'working', label: 'stepBuffering', detail: '600 ms', note: 'Latest cut #8 Draft' })
  assert.equal(steps.asrStation.detail, '#8 Draft')
  assert.equal(steps.translationStation.detail, '#7 Final')
  assert.equal(steps.translationStation.note, 'Hy-MT2 · CPU')
  assert.equal(steps.outputStation.detail, '#6 Final')
})

test('stopped dashboards clear live readings and work in progress', () => {
  const steps = pipelineSteps('zh-CN', false, applyTrace(emptyTrace, {
    session: 1, kind: 'recognition', segment: 3, phase: 'draft', state: 'working',
  }), null, false)
  assert.deepEqual(steps.asrStation, { state: 'idle', label: 'stepWaiting', detail: '—' })
  assert.equal(steps.smartTurnLive.label, 'stepWaiting')
})

test('pipeline stations retain independent segment IDs and show the latest finished text during new work', () => {
  let trace = applyTrace(emptyTrace, {
    session: 2, kind: 'recognition', segment: 4, phase: 'final', state: 'done', text: 'Source',
  })
  trace = applyTrace(trace, { session: 2, kind: 'recognition', segment: 5, phase: 'draft', state: 'working' })
  trace = applyTrace(trace, {
    session: 2, kind: 'translation', segment: 4, phase: 'final', state: 'working', language: 'en', route: 'hyMt',
  })
  trace = applyTrace(trace, { session: 2, kind: 'turn', segment: 6, probability: 0.7, accepted: true })
  assert.equal(trace.recognition?.segment, 5)
  assert.equal(trace.recognitionResult?.text, 'Source')
  assert.equal(trace.translation?.segment, 4)
  assert.equal(trace.turn?.probability, 0.7)
  assert.deepEqual(applyTrace(trace, { session: 1, kind: 'reset' }), trace)
  const reset = applyTrace(trace, { session: 3, kind: 'reset' })
  assert.equal(reset.recognitionResult, undefined)
  assert.equal(reset.translation, undefined)
  assert.equal(reset.turn, undefined)
  assert.equal(applyTrace(reset, { session: 2, kind: 'dispatch', segment: 4, phase: 'final' }), reset)
  assert.equal(applyTrace(reset, { session: 3, kind: 'dispatch', segment: 1, phase: 'final' }).dispatch?.segment, 1)
})

test('each model row reports its own install, partial download or failure state', () => {
  assert.equal(modelDownloadState(undefined, false, false), 'modelStatusUnknown')
  assert.equal(modelDownloadState({ ready: false, installed: 0, total: 2 }, false, false), 'modelNotInstalled')
  assert.equal(modelDownloadState({ ready: false, installed: 1, total: 2 }, false, false), 'modelPartial')
  assert.equal(modelDownloadState({ ready: true, installed: 2, total: 2 }, false, false), 'modelInstalled')
  assert.equal(modelDownloadState(undefined, true, false), 'downloading')
  assert.equal(modelDownloadState(undefined, false, true), 'model_setup_failed')
})

test('GPU draft installation status tracks both the shared model and Vulkan runtime', () => {
  const ready = { ready: true, installed: 1, total: 1 }
  const missing = { ready: false, installed: 0, total: 1 }
  assert.equal(gpuDraftInstallNotice('auto', missing, missing), null)
  assert.equal(gpuDraftInstallNotice('cpu', ready, ready), null)
  assert.equal(gpuDraftInstallNotice('gpu', undefined, ready), null)
  assert.equal(gpuDraftInstallNotice('gpu', missing, ready), 'gpuDraftNeedsModel')
  assert.equal(gpuDraftInstallNotice('gpu', ready, missing), 'gpuDraftNeedsRuntime')
  assert.equal(gpuDraftInstallNotice('gpu', missing, missing), 'gpuDraftNeedsBoth')
  assert.equal(gpuDraftInstallNotice('gpu', ready, ready), 'gpuDraftFilesReady')
})

test('translation station reports the actual draft route and cancellation preserves the last translation', () => {
  const last = {
    session: 2, kind: 'translation', segment: 6, phase: 'draft', state: 'done', route: 'argos', text: '上一条',
  } as const
  const previous = applyTrace(emptyTrace, last)
  const next = {
    session: 2, kind: 'translation', segment: 7, phase: 'draft', state: 'working', route: 'hyMtVulkan',
  } as const

  const gpu = applyTrace(previous, next)
  assert.equal(pipelineSteps('en', true, gpu, null, true).translationStation.note, 'Hy-MT2 · Vulkan')
  const fallback = applyTrace(gpu, { ...next, route: 'argos' })
  assert.equal(pipelineSteps('en', true, fallback, null, true).translationStation.note, 'Argos · CPU')
  const cancelled = applyTrace(gpu, { ...next, state: 'cancelled' })
  assert.deepEqual(pipelineSteps('en', true, cancelled, null, true).translationStation, {
    state: 'cancelled', label: 'stepCancelled', detail: '#7 Draft', note: 'Hy-MT2 · Vulkan',
  })
  assert.equal(cancelled.translationResult, last)
})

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

test('an expired draft can receive its delayed final but rejects new drafts and stale revisions', () => {
  const draft: Subtitle = { ...final, stage: 'draft', revision: 2 }
  const expired: Subtitle = { ...draft, stage: 'clear', text: '' }
  const settled = { ...final, revision: 3 }
  const roll = rollSubtitles({ latest: draft, visible: [draft] }, expired)
  assert.deepEqual(roll.visible, [])
  assert.equal(rollSubtitles(roll, { ...draft, revision: 3 }), roll)
  assert.equal(rollSubtitles(roll, { ...settled, revision: 2 }), roll)
  assert.deepEqual(rollSubtitles(roll, settled).visible, [settled])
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

test('a backlog can show more than three subtitles until the overlay clears', () => {
  const empty: SubtitleRoll = { latest: { ...final, segment: 0, stage: 'clear' }, visible: [] }
  const lines: Subtitle[] = Array.from({ length: 8 }, (_, index) => ({
    ...final, segment: index + 1, backlogged: index === 2,
  }))
  const filled = lines.reduce(rollSubtitles, empty)
  assert.deepEqual(filled.visible, lines.slice(-6))
  const cleared = rollSubtitles(filled, { ...filled.latest, stage: 'clear', revision: 0 })
  assert.deepEqual(lines.slice(0, 4).map(line => ({
    ...line, segment: line.segment + lines.length, backlogged: false,
  })).reduce(rollSubtitles, cleared).visible.map(line => line.segment), [10, 11, 12])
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

test('streaming revisions replace the same subtitle and stale revisions do not roll it back', () => {
  const empty: SubtitleRoll = { latest: { ...final, segment: 0, stage: 'clear' }, visible: [] }
  const draft: Subtitle = { ...final, stage: 'draft', revision: 1, text: '我会' }
  const correction: Subtitle = { ...draft, revision: 2, text: '我不会' }
  const first = rollSubtitles(empty, draft)
  assert.deepEqual(first.visible, [draft])
  const revised = rollSubtitles(first, correction)
  assert.deepEqual(revised.visible, [correction])
  assert.equal(rollSubtitles(revised, draft), revised)
  const finished = { ...final, revision: 2 }
  assert.deepEqual(rollSubtitles(revised, finished).visible, [finished])
})

test('a correction only changes its visible row and cannot reopen an evicted or cleared row', () => {
  const lines = [5, 6, 7, 8].map(segment => ({ ...final, segment, text: String(segment), revision: 1 }))
  const current: SubtitleRoll = { latest: lines[2], visible: lines.slice(0, 3) }
  const incoming = { ...lines[0], text: '修正', revision: 2 }
  const corrected = rollSubtitles(current, incoming)
  assert.deepEqual(corrected.visible, [incoming, lines[1], lines[2]])
  assert.equal(corrected.latest, lines[2])
  assert.equal(rollSubtitles(corrected, { ...lines[0], stage: 'clear' }), corrected)
  assert.equal(rollSubtitles(corrected, { ...incoming, session: 1 }), corrected)
  const evicted = rollSubtitles(corrected, lines[3])
  assert.equal(rollSubtitles(evicted, { ...incoming, revision: 3 }), evicted)
  const cleared = rollSubtitles(evicted, { ...lines[3], stage: 'clear', revision: undefined })
  assert.deepEqual(cleared.visible, [])
  assert.equal(rollSubtitles(cleared, { ...lines[3], stage: 'draft', revision: 9 }), cleared)
})

test('the chosen settings language overrides the system language', () => {
  assert.equal(getLocale('en', 'zh-TW'), 'en')
  assert.equal(getLocale(null, 'zh-CN'), 'zh-CN')
  assert.equal(getLocale(null, 'de-DE'), 'en')
})

test('recognition defaults to automatic acceleration', () => {
  assert.equal(defaults.acceleration, 'auto')
})

test('the subtitle preview and overlay share size, opacity and vertical position', () => {
  const properties = new Map<string, string>()
  const target = { style: { setProperty: properties.set.bind(properties) } } as unknown as HTMLElement
  setSubtitleStyle(target, { ...defaults, fontSize: 64, opacity: 0, position: 100 })
  assert.deepEqual(Object.fromEntries(properties), {
    '--subtitle-size': '64px',
    '--subtitle-opacity': '0',
    '--subtitle-position': '100%',
  })
})

test('recognition defaults to the low Qwen3-ASR preset', () => {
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
