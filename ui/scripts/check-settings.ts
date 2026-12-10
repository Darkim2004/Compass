import assert from 'node:assert/strict'
import {
  CATEGORIES,
  DEFAULT_HOTKEY,
  hotkeyParts,
  initialSettings,
  isOpen,
  keyName,
  readChord,
  stepSettings,
  updateText,
  type Chord,
  type SettingsEffect,
  type SettingsEvent,
  type SettingsState,
} from '../src/settings.ts'
import type { Settings, SettingsView } from '../src/types.ts'

const SETTINGS: Settings = {
  hotkey: 'Alt+Space',
  theme: 'system',
  limit: 50,
  autostart: true,
  fuzzy: true,
  history: true,
  updates: true,
}

function view(session: number, revision: number, change: Partial<Settings> = {}): SettingsView {
  return {
    session,
    revision,
    settings: { ...SETTINGS, ...change },
    active_hotkey: 'Alt+Space',
    hotkey_error: null,
    unsaved: [],
    errors: [],
    problem: null,
    installed: true,
    version: '1.0.0',
  }
}

class Driver {
  state: SettingsState = initialSettings()

  send(event: SettingsEvent): SettingsEffect[] {
    const next = stepSettings(this.state, event)
    this.state = next.state
    return next.effects
  }

  opened(session = 1): void {
    assert.deepEqual(this.send({ type: 'open' }), [{ type: 'open' }, { type: 'updateStatus' }])
    this.send({ type: 'opened', view: view(session, 1) })
  }
}

const US_VIRTUAL_KEY = (code: string) => (/^(Key|Digit)./.test(code) ? code.charCodeAt(code.length - 1) : 0)

function chord(code: string, modifiers: Partial<Chord> = {}, key = code): Chord {
  return { code, keyCode: US_VIRTUAL_KEY(code), key, ctrlKey: false, altKey: false, shiftKey: false, metaKey: false, ...modifiers }
}

function scenario(name: string, run: () => void) {
  try {
    run()
  } catch (error) {
    console.error(`FAIL ${name}`)
    throw error
  }
  console.log(`ok   ${name}`)
}

scenario('the gear opens the main page and the session arrives with the settings', () => {
  const d = new Driver()
  assert.equal(isOpen(d.state), false)
  d.opened(4)
  assert.equal(d.state.page, 'main')
  assert.equal(d.state.session, 4)
  assert.equal(d.state.view?.settings.limit, 50)
  assert.deepEqual(d.send({ type: 'open' }), [], 'opening again does nothing')
})

scenario('an edit before the session arrives sends nothing', () => {
  const d = new Driver()
  d.send({ type: 'open' })
  assert.deepEqual(d.send({ type: 'edit', edit: { field: 'fuzzy', value: false } }), [])
})

scenario('a sub-page sends its edits and commits once when it is left', () => {
  const d = new Driver()
  d.opened(2)
  d.send({ type: 'navigate', page: 'search' })
  assert.equal(d.state.page, 'search')
  assert.equal(d.state.direction, 'forward')
  assert.deepEqual(d.send({ type: 'edit', edit: { field: 'limit', value: 25 } }), [
    { type: 'edit', session: 2, edit: { field: 'limit', value: 25 } },
  ])
  assert.deepEqual(d.send({ type: 'back' }), [{ type: 'commit', session: 2 }])
  assert.equal(d.state.page, 'main')
  assert.equal(d.state.direction, 'back')
  assert.equal(d.state.selected, CATEGORIES.indexOf('search'))
})

scenario('back from the main page returns to the search without a commit', () => {
  const d = new Driver()
  d.opened()
  const closed = d.state.signals.closed
  assert.deepEqual(d.send({ type: 'back' }), [])
  assert.equal(d.state.page, null)
  assert.equal(d.state.signals.closed, closed + 1)
})

scenario('a hide closes the settings and leaves the commit to the host', () => {
  const d = new Driver()
  d.opened()
  d.send({ type: 'navigate', page: 'general' })
  d.send({ type: 'record', on: true })
  assert.deepEqual(d.send({ type: 'hidden' }), [])
  assert.equal(d.state.page, null)
  assert.equal(d.state.session, null)
  assert.equal(d.state.recording, 'off')
  assert.equal(d.state.signals.closed, 0, 'a hide does not refocus the search')
})

scenario('views of another session or an older revision are dropped', () => {
  const d = new Driver()
  d.opened(3)
  d.send({ type: 'view', view: view(3, 5, { limit: 30 }) })
  d.send({ type: 'view', view: view(3, 4, { limit: 20 }) })
  assert.equal(d.state.view?.settings.limit, 30)
  d.send({ type: 'view', view: view(2, 9, { limit: 10 }) })
  assert.equal(d.state.view?.settings.limit, 30)
})

scenario('the main page moves between categories and opens the selected one', () => {
  const d = new Driver()
  d.opened()
  d.send({ type: 'move', delta: -1 })
  assert.equal(d.state.selected, 0)
  d.send({ type: 'move', delta: 5 })
  assert.equal(d.state.selected, CATEGORIES.length - 1)
  d.send({ type: 'activate' })
  assert.equal(d.state.page, CATEGORIES[CATEGORIES.length - 1])
  d.send({ type: 'move', delta: -1 })
  assert.equal(d.state.selected, CATEGORIES.length - 1, 'a sub-page has no selection to move')
})

scenario('recording waits for the host, and a chord sets the hotkey', () => {
  const d = new Driver()
  d.opened(6)
  d.send({ type: 'navigate', page: 'general' })
  assert.deepEqual(d.send({ type: 'record', on: true }), [{ type: 'record', session: 6, on: true }])
  assert.equal(d.state.recording, 'starting')
  assert.deepEqual(d.send({ type: 'chord', hotkey: 'Ctrl+K' }), [], 'not before the host agrees')
  d.send({ type: 'recordAnswer', on: true, allowed: true })
  assert.equal(d.state.recording, 'on')
  assert.deepEqual(d.send({ type: 'chord', hotkey: 'Ctrl+K' }), [{ type: 'setHotkey', session: 6, hotkey: 'Ctrl+K' }])
  assert.equal(d.state.recording, 'off')
})

scenario('a refused recording, Esc and the current hotkey end it', () => {
  const d = new Driver()
  d.opened(6)
  d.send({ type: 'navigate', page: 'general' })
  d.send({ type: 'record', on: true })
  d.send({ type: 'recordAnswer', on: true, allowed: false })
  assert.equal(d.state.recording, 'off')
  d.send({ type: 'record', on: true })
  d.send({ type: 'recordAnswer', on: true, allowed: true })
  assert.deepEqual(d.send({ type: 'back' }), [{ type: 'record', session: 6, on: false }])
  assert.equal(d.state.page, 'general', 'Esc while recording stays on the page')
  d.send({ type: 'record', on: true })
  d.send({ type: 'recordAnswer', on: true, allowed: true })
  assert.deepEqual(d.send({ type: 'sameHotkey' }), [{ type: 'record', session: 6, on: false }])
  assert.equal(d.state.recording, 'off')
})

scenario('a failure is shown until the next page or settings arrive', () => {
  const d = new Driver()
  d.opened(1)
  d.send({ type: 'failed', message: 'the settings are unavailable' })
  assert.equal(d.state.failure, 'the settings are unavailable')
  d.send({ type: 'navigate', page: 'updates' })
  assert.equal(d.state.failure, null)
  d.send({ type: 'failed', message: 'x' })
  d.send({ type: 'view', view: view(1, 2) })
  assert.equal(d.state.failure, null)
})

scenario('actions are sent only while the settings are open', () => {
  const d = new Driver()
  assert.deepEqual(d.send({ type: 'clearHistory' }), [])
  d.opened()
  assert.deepEqual(d.send({ type: 'clearHistory' }), [{ type: 'clearHistory' }])
  assert.deepEqual(d.send({ type: 'checkUpdates' }), [{ type: 'checkUpdates' }])
  assert.deepEqual(d.send({ type: 'openFile' }), [{ type: 'openFile' }])
  assert.deepEqual(d.send({ type: 'openLogs' }), [{ type: 'openLogs' }])
})

scenario('a chord is read from the physical key with its modifiers', () => {
  assert.deepEqual(readChord(chord('ControlLeft', { ctrlKey: true }, 'Control')), { kind: 'ignore' })
  assert.deepEqual(readChord(chord('KeyK', { ctrlKey: true, shiftKey: true }, 'K')), {
    kind: 'hotkey',
    hotkey: 'Ctrl+Shift+K',
  })
  assert.deepEqual(
    readChord(chord('KeyQ', { ctrlKey: true, keyCode: 65 }, 'a')),
    { kind: 'hotkey', hotkey: 'Ctrl+A' },
    'a letter is the virtual key of the layout, as Windows registers it (AZERTY)',
  )
  assert.deepEqual(
    readChord(chord('BracketLeft', { altKey: true, keyCode: 186 }, 'ü')),
    { kind: 'hotkey', hotkey: 'Alt+Semicolon' },
    'punctuation too (German Ü is VK_OEM_1)',
  )
  assert.deepEqual(
    readChord(chord('Numpad7', { ctrlKey: true, keyCode: 103 }, '7')),
    { kind: 'hotkey', hotkey: 'Ctrl+Numpad7' },
    'the numeric keypad keeps its own names',
  )
  assert.deepEqual(readChord(chord('Space', { altKey: true, metaKey: true }, ' ')), {
    kind: 'hotkey',
    hotkey: 'Win+Alt+Space',
  })
  assert.deepEqual(readChord(chord('Digit1', { altKey: true }, '1')), { kind: 'hotkey', hotkey: 'Alt+1' })
  assert.deepEqual(readChord(chord('Escape', {}, 'Escape')), { kind: 'cancel' })
  assert.deepEqual(readChord(chord('Backspace', {}, 'Backspace')), { kind: 'reset' })
  assert.deepEqual(readChord(chord('KeyK', {}, 'k')), { kind: 'ignore' }, 'a key alone is not a hotkey')
  assert.deepEqual(readChord(chord('IntlRo', { ctrlKey: true }, 'ro')), { kind: 'ignore' })
  assert.equal(keyName('ArrowUp'), 'Up')
  assert.equal(keyName('F24'), 'F24')
  assert.equal(keyName('F25'), null)
  assert.equal(keyName('Numpad7'), 'Numpad7')
})

scenario('a hotkey is shown as keycaps', () => {
  assert.deepEqual(hotkeyParts('super+alt+space'), ['Win', 'Alt', 'Space'])
  assert.deepEqual(hotkeyParts('Ctrl + Shift + k'), ['Ctrl', 'Shift', 'K'])
  assert.deepEqual(hotkeyParts(DEFAULT_HOTKEY), ['Alt', 'Space'])
})

scenario('the update state reads as a sentence', () => {
  assert.equal(updateText({ state: 'idle' }), null)
  assert.match(updateText({ state: 'ready', version: '1.2.0' }) ?? '', /1\.2\.0 is ready/)
})

console.log('all settings checks passed')
