import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { defaults, setSubtitleStyle, type Settings } from './state'
import { rollSubtitles, subtitleLines, type Subtitle, type SubtitleRoll } from './presentation'

export async function renderOverlay(root: HTMLElement, desktop: boolean) {
  document.documentElement.lang = 'zh-CN'
  document.body.dataset.view = 'overlay'
  root.innerHTML = '<div class="overlay-subtitles" role="log" aria-label="中文字幕" aria-relevant="additions text"></div>'
  const list = root.querySelector('.overlay-subtitles')!

  setSubtitleStyle(root, defaults)
  if (!desktop) return

  let current: SubtitleRoll = { latest: { text: '', stage: 'clear', session: -1, segment: -1 }, visible: [] }
  const rows = new Map<string, HTMLDivElement>()
  const allowMotion = matchMedia('(prefers-reduced-motion: no-preference)')
  let receivedSettings = false
  function applySubtitle(subtitleUpdate: Subtitle) {
    const next = rollSubtitles(current, subtitleUpdate)
    if (next === current) return

    const visible = new Map(next.visible.map(line => [`${line.session}:${line.segment}`, line]))
    const addsRow = Array.from(visible.keys()).some(key => !rows.has(key))
    const positions = new Map<HTMLDivElement, number>()
    if (allowMotion.matches && addsRow) {
      for (const row of rows.values()) positions.set(row, row.getBoundingClientRect().top)
    }
    for (const [key, row] of rows) {
      if (visible.has(key)) continue
      row.remove()
      rows.delete(key)
    }
    for (const [key, subtitle] of visible) {
      let group = rows.get(key)
      if (!group) {
        group = document.createElement('div')
        group.className = 'overlay-segment'
        rows.set(key, group)
        list.append(group)
      }
      const lines = subtitleLines(subtitle)
      if (lines.length === group.children.length && lines.every((text, index) => group!.children[index].textContent === text)) continue
      // Replace the sentences atomically while preserving the recognition window's revision and position.
      group.replaceChildren(...lines.map(text => {
        const row = document.createElement('p')
        row.className = 'subtitle-surface overlay-text'
        row.textContent = text
        return row
      }))
    }

    if (allowMotion.matches && addsRow) {
      for (const row of rows.values()) {
        // Start each move at the last painted position, including an interrupted animation.
        row.getAnimations().forEach(animation => animation.cancel())
        const previousTop = positions.get(row)
        const offset = previousTop === undefined ? 8 : previousTop - row.getBoundingClientRect().top
        if (offset) row.animate([{ transform: `translateY(${offset}px)` }, { transform: 'none' }], { duration: 150, easing: 'ease-out' })
      }
    }
    current = next
  }

  await Promise.all([
    listen<Subtitle>('subtitle', ({ payload }) => applySubtitle(payload)),
    listen<Settings>('settings', ({ payload }) => {
      receivedSettings = true
      setSubtitleStyle(root, payload)
    }),
  ])

  const [settings, subtitleSnapshot] = await Promise.all([
    invoke<Settings>('get_settings'),
    invoke<Subtitle>('get_subtitle'),
  ])
  if (!receivedSettings) setSubtitleStyle(root, settings)
  applySubtitle(subtitleSnapshot)
}
