import assert from 'node:assert/strict'
import {
  CATEGORIES,
  createSerial,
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
    const request = this.state.request + 1
    assert.deepEqual(this.send({ type: 'open' }), [{ type: 'open', request }, { type: 'updateStatus' }])
    assert.deepEqual(this.send({ type: 'opened', request, view: view(session, 1) }), [])
  }
}

const US_VIRTUAL_KEY = (code: string) => (/^(Key|Digit)./.test(code) ? code.charCodeAt(code.length - 1) : 0)

function chord(code: string, modifiers: Partial<Chord> = {}, key = code): Chord {
  return { code, keyCode: US_VIRTUAL_KEY(code), key, ctrlKey: false, altKey: false, shiftKey: false, metaKey: false, ...modifiers }
}

async function scenario(name: string, run: () => void | Promise<void>) {
  try {
    await run()
  } catch (error) {
    console.error(`FAIL ${name}`)
    throw error
  }
  console.log(`ok   ${name}`)
}

await scenario('the gear opens the main page and the session arrives with the settings', () => {
  const d = new Driver()
  assert.equal(isOpen(d.state), false)
  d.opened(4)
  assert.equal(d.state.page, 'main')
  assert.equal(d.state.session, 4)
  assert.equal(d.state.view?.settings.limit, 50)
  assert.deepEqual(d.send({ type: 'open' }), [], 'opening again does nothing')
})

await scenario('an edit before the session arrives sends nothing', () => {
  const d = new Driver()
  d.send({ type: 'open' })
  assert.deepEqual(d.send({ type: 'edit', edit: { field: 'fuzzy', value: false } }), [])
})

await scenario('a sub-page sends its edits and commits once when it is left', () => {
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

await scenario('back from the main page returns to the search and closes the session', () => {
  const d = new Driver()
  d.opened(5)
  const closed = d.state.signals.closed
  assert.deepEqual(d.send({ type: 'back' }), [{ type: 'close', session: 5 }])
  assert.equal(d.state.page, null)
  assert.equal(d.state.session, null)
  assert.equal(d.state.signals.closed, closed + 1)
})

await scenario('back before the session arrives closes it when it arrives', () => {
  const d = new Driver()
  d.send({ type: 'open' })
  assert.deepEqual(d.send({ type: 'back' }), [])
  assert.equal(d.state.page, null)
  assert.deepEqual(d.send({ type: 'opened', request: 1, view: view(4, 1) }), [{ type: 'close', session: 4 }])
  assert.equal(d.state.page, null)
  assert.equal(d.state.session, null)
})

await scenario('reopened before the first session arrives, the page waits for its own and closes the other', () => {
  const d = new Driver()
  d.send({ type: 'open' })
  d.send({ type: 'back' })
  assert.deepEqual(d.send({ type: 'open' }), [{ type: 'open', request: 2 }, { type: 'updateStatus' }])
  assert.deepEqual(
    d.send({ type: 'opened', request: 1, view: view(4, 1) }),
    [{ type: 'close', session: 4 }],
    'the host ignores it, its newer session being the latest',
  )
  assert.equal(d.state.session, null)
  assert.deepEqual(d.send({ type: 'edit', edit: { field: 'fuzzy', value: false } }), [], 'still waiting')
  assert.deepEqual(d.send({ type: 'opened', request: 2, view: view(5, 1) }), [])
  assert.equal(d.state.session, 5)
  assert.equal(d.state.page, 'main')
})

await scenario('a session that arrives after a hide is closed', () => {
  const d = new Driver()
  d.send({ type: 'open' })
  d.send({ type: 'hidden' })
  assert.deepEqual(d.send({ type: 'opened', request: 1, view: view(7, 1) }), [{ type: 'close', session: 7 }])
})

await scenario('only the open the page waits for shows its failure', () => {
  const d = new Driver()
  d.send({ type: 'open' })
  d.send({ type: 'back' })
  d.send({ type: 'open' })
  d.send({ type: 'openFailed', request: 1, message: 'old' })
  assert.equal(d.state.failure, null)
  d.send({ type: 'openFailed', request: 2, message: 'the settings are unavailable' })
  assert.equal(d.state.failure, 'the settings are unavailable')
})

await scenario('a hide closes the settings and leaves the commit to the host', () => {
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

await scenario('views of another session or an older revision are dropped', () => {
  const d = new Driver()
  d.opened(3)
  d.send({ type: 'view', view: view(3, 5, { limit: 30 }) })
  d.send({ type: 'view', view: view(3, 4, { limit: 20 }) })
  assert.equal(d.state.view?.settings.limit, 30)
  d.send({ type: 'view', view: view(2, 9, { limit: 10 }) })
  assert.equal(d.state.view?.settings.limit, 30)
})

await scenario('the main page moves between categories and opens the selected one', () => {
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

await scenario('recording waits for the host, and a chord sets the hotkey', () => {
  const d = new Driver()
  d.opened(6)
  d.send({ type: 'navigate', page: 'general' })
  assert.deepEqual(d.send({ type: 'record', on: true }), [{ type: 'record', session: 6, on: true, attempt: 1 }])
  assert.equal(d.state.recording, 'starting')
  assert.deepEqual(d.send({ type: 'chord', hotkey: 'Ctrl+K' }), [], 'not before the host agrees')
  d.send({ type: 'recordAnswer', attempt: 1, allowed: true })
  assert.equal(d.state.recording, 'on')
  assert.deepEqual(d.send({ type: 'chord', hotkey: 'Ctrl+K' }), [{ type: 'setHotkey', session: 6, hotkey: 'Ctrl+K' }])
  assert.equal(d.state.recording, 'off')
})

await scenario('a refused recording and Esc end it', () => {
  const d = new Driver()
  d.opened(6)
  d.send({ type: 'navigate', page: 'general' })
  d.send({ type: 'record', on: true })
  d.send({ type: 'recordAnswer', attempt: 1, allowed: false })
  assert.equal(d.state.recording, 'off')
  d.send({ type: 'record', on: true })
  d.send({ type: 'recordAnswer', attempt: 2, allowed: true })
  assert.deepEqual(d.send({ type: 'back' }), [{ type: 'record', session: 6, on: false, attempt: 2 }])
  assert.equal(d.state.page, 'general', 'Esc while recording stays on the page')
})

await scenario('an answer to an earlier attempt does not start a later one', () => {
  const d = new Driver()
  d.opened(6)
  d.send({ type: 'navigate', page: 'general' })
  d.send({ type: 'record', on: true })
  d.send({ type: 'record', on: false })
  d.send({ type: 'record', on: true })
  d.send({ type: 'recordAnswer', attempt: 1, allowed: true })
  assert.equal(d.state.recording, 'starting', 'the first attempt was cancelled')
  assert.deepEqual(d.send({ type: 'chord', hotkey: 'Ctrl+K' }), [])
  d.send({ type: 'recordAnswer', attempt: 2, allowed: true })
  assert.equal(d.state.recording, 'on')
})

await scenario('the hotkey in effect pressed while recording is saved, so a fallback repairs the file', () => {
  const d = new Driver()
  d.opened(6)
  d.send({ type: 'view', view: { ...view(6, 2, { hotkey: 'Ctrl+K' }), active_hotkey: 'Alt+Space' } })
  d.send({ type: 'navigate', page: 'general' })
  d.send({ type: 'record', on: true })
  d.send({ type: 'recordAnswer', attempt: 1, allowed: true })
  assert.deepEqual(d.send({ type: 'delivered', recorded: { session: 6, attempt: 1, hotkey: 'Alt+Space' } }), [
    { type: 'setHotkey', session: 6, hotkey: 'Alt+Space' },
  ])
  assert.equal(d.state.recording, 'off')
})

await scenario('a chord Windows delivers while recording becomes the hotkey, even before the answer', () => {
  const d = new Driver()
  d.opened(6)
  d.send({ type: 'navigate', page: 'general' })
  d.send({ type: 'record', on: true })
  assert.deepEqual(d.send({ type: 'delivered', recorded: { session: 6, attempt: 1, hotkey: 'Alt+Shift+Space' } }), [
    { type: 'setHotkey', session: 6, hotkey: 'Alt+Shift+Space' },
  ])
  assert.equal(d.state.recording, 'off')
  assert.deepEqual(
    d.send({ type: 'delivered', recorded: { session: 6, attempt: 1, hotkey: 'Alt+Space' } }),
    [],
    'not once recording is over',
  )
})

await scenario('a chord delivered for a cancelled attempt or another session is ignored', () => {
  const d = new Driver()
  d.opened(6)
  d.send({ type: 'navigate', page: 'general' })
  d.send({ type: 'record', on: true })
  d.send({ type: 'recordAnswer', attempt: 1, allowed: true })
  d.send({ type: 'record', on: false })
  d.send({ type: 'record', on: true })
  d.send({ type: 'recordAnswer', attempt: 2, allowed: true })
  assert.deepEqual(d.send({ type: 'delivered', recorded: { session: 6, attempt: 1, hotkey: 'Alt+Space' } }), [])
  assert.equal(d.state.recording, 'on', 'the second attempt keeps listening')
  assert.deepEqual(d.send({ type: 'delivered', recorded: { session: 5, attempt: 2, hotkey: 'Alt+Space' } }), [])
  assert.equal(d.state.recording, 'on')
})

await scenario('settings commands run one at a time, in the order sent', async () => {
  const inOrder = createSerial()
  const done: string[] = []
  const later = (name: string, ms: number) => () => new Promise<string>((resolve) => setTimeout(() => (done.push(name), resolve(name)), ms))
  const failing = () => Promise.reject(new Error('refused'))
  const edit = inOrder(later('edit', 30))
  const refused = inOrder(failing).catch(() => 'caught')
  const commit = inOrder(later('commit', 0))
  assert.deepEqual(await Promise.all([edit, refused, commit]), ['edit', 'caught', 'commit'])
  assert.deepEqual(done, ['edit', 'commit'], 'a slow edit is answered before the commit sent after it starts')
})

await scenario('a failure is shown until the next page or settings arrive', () => {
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

await scenario('actions are sent only while the settings are open', () => {
  const d = new Driver()
  assert.deepEqual(d.send({ type: 'clearHistory' }), [])
  d.opened()
  assert.deepEqual(d.send({ type: 'clearHistory' }), [{ type: 'clearHistory' }])
  assert.deepEqual(d.send({ type: 'checkUpdates' }), [{ type: 'checkUpdates' }])
  assert.deepEqual(d.send({ type: 'openFile' }), [{ type: 'openFile' }])
  assert.deepEqual(d.send({ type: 'openLogs' }), [{ type: 'openLogs' }])
})

await scenario('a chord is read as Windows registers it, with its modifiers', () => {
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

await scenario('a hotkey is shown as keycaps', () => {
  assert.deepEqual(hotkeyParts('super+alt+space'), ['Win', 'Alt', 'Space'])
  assert.deepEqual(hotkeyParts('Ctrl + Shift + k'), ['Ctrl', 'Shift', 'K'])
  assert.deepEqual(hotkeyParts(DEFAULT_HOTKEY), ['Alt', 'Space'])
})

await scenario('the update state reads as a sentence', () => {
  assert.equal(updateText({ state: 'idle' }), null)
  assert.match(updateText({ state: 'ready', version: '1.2.0' }) ?? '', /1\.2\.0 is ready/)
})

console.log('all settings checks passed')
