import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { defaults, setSubtitleStyle, type Settings } from './desktop'
import { rollSubtitles, type Subtitle, type SubtitleRoll } from './presentation'

export async function renderOverlay(root: HTMLElement, desktop: boolean) {
  document.documentElement.lang = 'zh-CN'
  document.body.dataset.view = 'overlay'
  root.innerHTML = '<div class="overlay-subtitles" role="log" aria-label="中文字幕" aria-relevant="additions"></div>'
  const list = root.querySelector('.overlay-subtitles')!

  function applySettings(value: Settings) {
    setSubtitleStyle(root, value)
    root.style.setProperty('--subtitle-position', `${value.position}%`)
  }

  applySettings(defaults)
  if (!desktop) return

  let current: SubtitleRoll = { latest: { text: '', stage: 'clear', session: -1, segment: -1 }, visible: [] }
  const rows = new Map<Subtitle, HTMLParagraphElement>()
  const allowMotion = matchMedia('(prefers-reduced-motion: no-preference)')
  let receivedSettings = false
  function applySubtitle(subtitleUpdate: Subtitle) {
    const next = rollSubtitles(current, subtitleUpdate)
    if (next === current) return

    // Preserve existing nodes so assistive technology only announces the new subtitle.
    const positions = new Map<HTMLParagraphElement, number>()
    if (allowMotion.matches && next.visible.length) {
      for (const row of rows.values()) positions.set(row, row.getBoundingClientRect().top)
    }
    for (const [line, row] of rows) {
      if (next.visible.includes(line)) continue
      row.remove()
      rows.delete(line)
    }
    if (next.latest.stage === 'final') {
      const row = document.createElement('p')
      row.className = 'subtitle-surface overlay-text'
      row.textContent = next.latest.text
      rows.set(next.latest, row)
      list.append(row)
    }

    if (allowMotion.matches) {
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
      applySettings(payload)
    }),
  ])

  const [settings, subtitleSnapshot] = await Promise.all([
    invoke<Settings>('get_settings'),
    invoke<Subtitle>('get_subtitle'),
  ])
  if (!receivedSettings) applySettings(settings)
  applySubtitle(subtitleSnapshot)
}
