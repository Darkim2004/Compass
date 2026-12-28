import assert from 'node:assert/strict'
import {
  CATEGORIES,
  categoryError,
  clearFeedback,
  ariaShortcut,
  CONFIRM_MS,
  createSerial,
  DEFAULT_HOTKEY,
  DEFAULT_KEYS,
  desktopHotkeyRow,
  hotkeyParts,
  initialSettings,
  isOpen,
  KEY_FIELDS,
  keycaps,
  keyName,
  lifted,
  logsFeedback,
  matchKey,
  pressed,
  readChord,
  rowFeedback,
  startRelease,
  stepSettings,
  updateAvailable,
  updateControl,
  virtualKeyOf,
  type Chord,
  type KeyField,
  type KeyPress,
  type Release,
  type SettingsEffect,
  type SettingsEvent,
  type SettingsState,
} from '../src/settings.ts'
import type { Settings, SettingsView, UpdateStatus, WindowKeys } from '../src/types.ts'

const SETTINGS: Settings = {
  hotkey: 'Alt+Space',
  theme: 'system',
  seasonal: true,
  limit: 50,
  autostart: true,
  fuzzy: true,
  multi_word: true,
  currency: true,
  windows_settings: true,
  history: true,
  updates: true,
  open_key: 'Enter',
  open_folder_key: 'Ctrl+Enter',
  copy_path_key: 'Ctrl+Shift+C',
}

function view(session: number, revision: number, change: Partial<Settings> = {}): SettingsView {
  return {
    session,
    revision,
    settings: { ...SETTINGS, ...change },
    active_hotkey: 'Alt+Space',
    desktop_hotkey: null,
    hotkey_error: null,
    refused: null,
    unsaved: [],
    errors: [],
    warnings: [],
    problem: null,
    installed: true,
    tray: false,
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

  updates(seq: number, status: UpdateStatus): void {
    this.send({ type: 'updates', snapshot: { seq, status } })
  }
}

function keys(...events: Array<['down' | 'up', Chord]>): Array<{ hotkey: string; virtualKey: number }> {
  let release: Release = startRelease()
  const found: Array<{ hotkey: string; virtualKey: number }> = []
  for (const [direction, event] of events) {
    if (direction === 'down') {
      release = pressed(release, event)
      continue
    }
    const step = lifted(release, event)
    release = step.release
    if (step.orphan !== null) found.push(step.orphan)
  }
  return found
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
  d.send({ type: 'recordAnswer', attempt: 1, allowed: true, view: null })
  assert.equal(d.state.recording, 'on')
  assert.deepEqual(d.send({ type: 'chord', hotkey: 'Ctrl+K' }), [{ type: 'setHotkey', session: 6, hotkey: 'Ctrl+K' }])
  assert.equal(d.state.recording, 'off')
})

await scenario('a refused recording and Esc end it', () => {
  const d = new Driver()
  d.opened(6)
  d.send({ type: 'navigate', page: 'general' })
  d.send({ type: 'record', on: true })
  d.send({ type: 'recordAnswer', attempt: 1, allowed: false, view: null })
  assert.equal(d.state.recording, 'off')
  d.send({ type: 'record', on: true })
  d.send({ type: 'recordAnswer', attempt: 2, allowed: true, view: null })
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
  d.send({ type: 'recordAnswer', attempt: 1, allowed: true, view: null })
  assert.equal(d.state.recording, 'starting', 'the first attempt was cancelled')
  assert.deepEqual(d.send({ type: 'chord', hotkey: 'Ctrl+K' }), [])
  d.send({ type: 'recordAnswer', attempt: 2, allowed: true, view: null })
  assert.equal(d.state.recording, 'on')
})

await scenario('the hotkey in effect pressed while recording is saved, so a fallback repairs the file', () => {
  const d = new Driver()
  d.opened(6)
  d.send({ type: 'view', view: { ...view(6, 2, { hotkey: 'Ctrl+K' }), active_hotkey: 'Alt+Space' } })
  d.send({ type: 'navigate', page: 'general' })
  d.send({ type: 'record', on: true })
  d.send({ type: 'recordAnswer', attempt: 1, allowed: true, view: null })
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
  d.send({ type: 'recordAnswer', attempt: 1, allowed: true, view: null })
  d.send({ type: 'record', on: false })
  d.send({ type: 'record', on: true })
  d.send({ type: 'recordAnswer', attempt: 2, allowed: true, view: null })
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
  assert.deepEqual(d.send({ type: 'clearHistory', now: 0 }), [])
  assert.deepEqual(d.send({ type: 'checkUpdates' }), [])
  assert.deepEqual(d.send({ type: 'openLogs' }), [])
  d.opened()
  assert.deepEqual(d.send({ type: 'checkUpdates' }), [{ type: 'checkUpdates', id: 1 }])
  assert.deepEqual(d.send({ type: 'openFile' }), [{ type: 'openFile' }])
  assert.deepEqual(d.send({ type: 'openLogs' }), [{ type: 'openLogs', visit: d.state.entered }])
})

await scenario('Ctrl+, or the update icon opens Settings, the icon on the Updates page', () => {
  const d = new Driver()
  assert.deepEqual(d.send({ type: 'open', page: 'updates' }), [{ type: 'open', request: 1 }, { type: 'updateStatus' }])
  assert.equal(d.state.page, 'updates')
  assert.equal(d.state.selected, CATEGORIES.indexOf('updates'))
  d.send({ type: 'opened', request: 1, view: view(1, 1) })
  assert.deepEqual(d.send({ type: 'back' }), [{ type: 'commit', session: 1 }])
  assert.equal(d.state.page, 'main')
  assert.equal(d.state.selected, CATEGORIES.indexOf('updates'), 'back lands on the category it came from')
})

await scenario('clearing the history takes a second click within three seconds', () => {
  const d = new Driver()
  d.opened()
  d.send({ type: 'navigate', page: 'search' })
  assert.deepEqual(d.send({ type: 'clearHistory', now: 1000 }), [
    { type: 'startConfirm', ms: CONFIRM_MS, until: 1000 + CONFIRM_MS },
  ])
  assert.deepEqual(d.state.confirm, { until: 1000 + CONFIRM_MS })
  d.send({ type: 'confirmExpired', until: 1000 + CONFIRM_MS })
  assert.equal(d.state.confirm, null, 'a confirmation that runs out asks for two clicks again')
  d.send({ type: 'clearHistory', now: 5000 })
  assert.deepEqual(d.send({ type: 'clearHistory', now: 5000 + CONFIRM_MS }), [
    { type: 'startConfirm', ms: CONFIRM_MS, until: 5000 + 2 * CONFIRM_MS },
  ], 'a second click at the deadline arms again, as if the timer had already fired')
  d.send({ type: 'confirmExpired', until: 5000 + CONFIRM_MS })
  assert.notEqual(d.state.confirm, null, 'an older timer leaves the newer confirmation')
  const id = d.state.actions + 1
  assert.deepEqual(d.send({ type: 'clearHistory', now: 6000 }), [{ type: 'clearHistory', id }])
  assert.equal(d.state.confirm, null)
  assert.deepEqual(d.send({ type: 'clearHistory', now: 6100 }), [], 'not again while it runs')
  assert.deepEqual(clearFeedback(d.state), [])
  d.send({ type: 'cleared', id: id + 5, error: null })
  assert.deepEqual(clearFeedback(d.state), [], 'another action’s answer says nothing')
  d.send({ type: 'cleared', id, error: null })
  assert.deepEqual(clearFeedback(d.state), [{ tone: 'success', message: 'History cleared.' }])
  d.send({ type: 'back' })
  d.send({ type: 'navigate', page: 'search' })
  assert.deepEqual(clearFeedback(d.state), [], 'the result lasts until the page is left')
})

await scenario('a clear that fails says why, and the history switched off disarms the confirmation', () => {
  const d = new Driver()
  d.opened(3)
  d.send({ type: 'navigate', page: 'search' })
  d.send({ type: 'clearHistory', now: 0 })
  d.send({ type: 'clearHistory', now: 1 })
  const id = d.state.actions
  d.send({ type: 'cleared', id, error: "The history couldn't be deleted: access denied" })
  assert.deepEqual(clearFeedback(d.state), [{ tone: 'error', message: "The history couldn't be deleted: access denied" }])
  d.send({ type: 'clearHistory', now: 10 })
  assert.notEqual(d.state.confirm, null)
  assert.deepEqual(clearFeedback(d.state), [], 'a new first click hides the last result')
  d.send({ type: 'view', view: view(3, 2, { history: false }) })
  assert.equal(d.state.confirm, null)
  assert.deepEqual(d.send({ type: 'clearHistory', now: 20 }), [], 'nothing to clear with the history off')
})

await scenario('a check shows its result on this visit only, and a late answer for a left page says nothing', () => {
  const d = new Driver()
  d.opened()
  d.send({ type: 'navigate', page: 'updates' })
  assert.equal(updateControl(d.state).label, 'Check now')
  assert.equal(updateControl(d.state).action, 'check')
  d.send({ type: 'checkUpdates' })
  assert.equal(updateControl(d.state).busy, 'Checking for updates')
  assert.equal(updateControl(d.state).action, null, 'a busy button acts on nothing')
  assert.deepEqual(d.send({ type: 'checkUpdates' }), [], 'one check at a time')
  d.send({ type: 'checked', id: 1, outcome: { outcome: 'latest', version: '1.0.0' } })
  assert.deepEqual(updateControl(d.state).feedback, [{ tone: 'success', message: 'Compass 1.0.0 is the latest version.' }])
  assert.equal(updateControl(d.state).busy, null)
  d.send({ type: 'back' })
  d.send({ type: 'navigate', page: 'updates' })
  assert.deepEqual(updateControl(d.state).feedback, [], 'gone once the page was left')
  d.send({ type: 'checkUpdates' })
  d.send({ type: 'back' })
  d.send({ type: 'checked', id: 2, outcome: { outcome: 'failed', message: 'offline' } })
  d.send({ type: 'navigate', page: 'updates' })
  assert.deepEqual(updateControl(d.state).feedback, [], 'an answer that arrives after the page was left is not shown later')
})

await scenario('a hide forgets a check’s result and the confirmation', () => {
  const d = new Driver()
  d.opened()
  d.send({ type: 'navigate', page: 'updates' })
  d.send({ type: 'checkUpdates' })
  d.send({ type: 'checked', id: 1, outcome: { outcome: 'latest', version: '1.0.0' } })
  d.send({ type: 'hidden' })
  d.opened(2)
  d.send({ type: 'navigate', page: 'updates' })
  assert.deepEqual(updateControl(d.state).feedback, [])
  d.send({ type: 'back' })
  d.send({ type: 'navigate', page: 'search' })
  d.send({ type: 'clearHistory', now: 0 })
  d.send({ type: 'hidden' })
  assert.equal(d.state.confirm, null)
})

await scenario('a failed check is an error on the row', () => {
  const d = new Driver()
  d.opened()
  d.send({ type: 'navigate', page: 'updates' })
  d.send({ type: 'checkUpdates' })
  d.send({ type: 'checked', id: 1, outcome: { outcome: 'failed', message: 'Could not check for updates: offline' } })
  assert.deepEqual(updateControl(d.state).feedback, [{ tone: 'error', message: 'Could not check for updates: offline' }])
  assert.equal(updateControl(d.state).action, 'check', 'it can be tried again')
})

await scenario('the update button follows the update: download, install, or the release page', () => {
  const d = new Driver()
  d.opened()
  d.send({ type: 'navigate', page: 'updates' })
  d.updates(1, { state: 'checking' })
  assert.equal(updateControl(d.state).busy, 'Checking for updates')
  d.updates(2, { state: 'downloading', version: '1.2.0', progress: null })
  assert.equal(updateControl(d.state).progress, null)
  assert.deepEqual(updateControl(d.state).feedback, [{ tone: 'info', message: 'Downloading Compass 1.2.0…' }])
  d.updates(3, { state: 'downloading', version: '1.2.0', progress: 42 })
  assert.equal(updateControl(d.state).progress, 42)
  assert.deepEqual(updateControl(d.state).feedback, [{ tone: 'info', message: 'Downloading Compass 1.2.0 · 42%' }])
  d.updates(2, { state: 'idle' })
  assert.equal(d.state.updates.state, 'downloading', 'an older snapshot is dropped')
  d.updates(4, { state: 'ready', version: '1.2.0' })
  assert.equal(updateControl(d.state).label, 'Install and restart')
  assert.equal(updateControl(d.state).action, 'install')
  assert.deepEqual(updateControl(d.state).feedback, [{ tone: 'info', message: 'Compass 1.2.0 is ready to install.' }])
  d.updates(5, { state: 'available', version: '1.3.0' })
  assert.equal(updateControl(d.state).label, 'Download update')
  assert.equal(updateControl(d.state).action, 'install')
  assert.deepEqual(updateControl(d.state).feedback, [{ tone: 'info', message: 'Compass 1.3.0 is available.' }])
  d.updates(6, { state: 'installing', version: '1.3.0' })
  assert.equal(updateControl(d.state).action, null)
  assert.equal(updateControl(d.state).busy, 'Installing Compass 1.3.0')
})

await scenario('an install keeps the page still until it ends, and its failure is shown', () => {
  const d = new Driver()
  d.opened(2)
  d.send({ type: 'navigate', page: 'updates' })
  d.updates(1, { state: 'ready', version: '1.2.0' })
  const id = d.state.actions + 1
  assert.deepEqual(d.send({ type: 'install' }), [{ type: 'install', id, version: '1.2.0' }])
  assert.equal(updateControl(d.state).busy, 'Installing Compass 1.2.0')
  assert.deepEqual(d.send({ type: 'install' }), [], 'one install at a time')
  assert.deepEqual(d.send({ type: 'edit', edit: { field: 'fuzzy', value: false } }), [], 'no edit while it saves and installs')
  assert.deepEqual(d.send({ type: 'checkUpdates' }), [])
  assert.deepEqual(d.send({ type: 'record', on: true }), [])
  assert.deepEqual(d.send({ type: 'clearHistory', now: 0 }), [])
  d.send({ type: 'back' })
  d.send({ type: 'navigate', page: 'updates' })
  assert.equal(updateControl(d.state).busy, 'Installing Compass 1.2.0', 'still installing on the next visit')
  assert.deepEqual(
    d.send({ type: 'installed', id, error: "Your settings couldn't be saved, so the update wasn't installed: disk full" }),
    [{ type: 'refreshView', session: 2 }],
    'the view is asked again, so a field the save left unsaved is marked',
  )
  d.send({ type: 'view', view: { ...view(2, 2, { updates: false }), unsaved: ['updates'] } })
  assert.deepEqual(rowFeedback(d.state, 'updates'), [{ tone: 'error', message: 'Not saved yet' }])
  assert.deepEqual(updateControl(d.state).feedback, [
    { tone: 'error', message: "Your settings couldn't be saved, so the update wasn't installed: disk full" },
    { tone: 'info', message: 'Compass 1.2.0 is ready to install.' },
  ])
  assert.equal(updateControl(d.state).action, 'install', 'it can be tried again')
  assert.deepEqual(d.send({ type: 'edit', edit: { field: 'fuzzy', value: false } }), [
    { type: 'edit', session: 2, edit: { field: 'fuzzy', value: false } },
  ])
})

await scenario('an install that fails while another page is shown says so on the next Updates visit', () => {
  const d = new Driver()
  d.opened()
  d.send({ type: 'navigate', page: 'updates' })
  d.updates(1, { state: 'ready', version: '1.2.0' })
  d.send({ type: 'install' })
  const id = d.state.actions
  d.send({ type: 'back' })
  d.send({ type: 'navigate', page: 'general' })
  d.send({ type: 'installed', id, error: 'Cannot install Compass 1.2.0: the download is damaged' })
  d.send({ type: 'back' })
  d.send({ type: 'navigate', page: 'updates' })
  assert.deepEqual(updateControl(d.state).feedback[0], {
    tone: 'error',
    message: 'Cannot install Compass 1.2.0: the download is damaged',
  })
  d.send({ type: 'back' })
  d.send({ type: 'navigate', page: 'updates' })
  assert.deepEqual(updateControl(d.state).feedback, [{ tone: 'info', message: 'Compass 1.2.0 is ready to install.' }])
})

await scenario('an install that hid the window leaves no trace in the page', () => {
  const d = new Driver()
  d.opened()
  d.send({ type: 'navigate', page: 'updates' })
  d.updates(1, { state: 'ready', version: '1.2.0' })
  d.send({ type: 'install' })
  const id = d.state.actions
  d.updates(2, { state: 'installing', version: '1.2.0' })
  d.send({ type: 'hidden' })
  assert.equal(d.state.install, null)
  d.opened(2)
  assert.deepEqual(d.send({ type: 'edit', edit: { field: 'fuzzy', value: false } }), [
    { type: 'edit', session: 2, edit: { field: 'fuzzy', value: false } },
  ], 'the question for a password may still be open')
  assert.equal(updateControl(d.state).busy, 'Installing Compass 1.2.0')
  d.send({ type: 'installed', id, error: null })
  assert.equal(d.state.install, null)
})

await scenario('the update button shows only for an update ready or available, and marks no category', () => {
  assert.equal(updateAvailable({ state: 'idle' }), null)
  assert.equal(updateAvailable({ state: 'checking' }), null)
  assert.equal(updateAvailable({ state: 'downloading', version: '1.2.0', progress: 3 }), null)
  assert.equal(updateAvailable({ state: 'installing', version: '1.2.0' }), null)
  assert.equal(updateAvailable({ state: 'ready', version: '1.2.0' }), 'Compass 1.2.0 is ready to install')
  assert.equal(updateAvailable({ state: 'available', version: '1.2.0' }), 'Compass 1.2.0 is available')
  const d = new Driver()
  d.updates(1, { state: 'ready', version: '1.2.0' })
  assert.equal(d.state.updates.state, 'ready', 'the status is kept while Settings is closed, for the footer')
  for (const page of CATEGORIES) assert.equal(categoryError(d.state, page), false, page)
})

await scenario('a row says what failed, what is not saved and what was applied with a warning', () => {
  const d = new Driver()
  d.opened(4)
  d.send({
    type: 'view',
    view: {
      ...view(4, 2),
      hotkey_error: 'Alt+Space is in use, so Compass uses Ctrl+Alt+Space',
      refused: { field: 'hotkey', message: 'Ctrl+K is already used by another program or by Windows.' },
      unsaved: ['theme'],
      errors: [{ field: 'autostart', message: 'The startup entry could not be written' }],
      warnings: [{ field: 'history', message: "The history couldn't be read, so it starts empty" }],
    },
  })
  assert.deepEqual(rowFeedback(d.state, 'hotkey'), [
    { tone: 'error', message: 'Ctrl+K is already used by another program or by Windows.' },
    { tone: 'error', message: 'Alt+Space is in use, so Compass uses Ctrl+Alt+Space' },
  ])
  assert.deepEqual(rowFeedback(d.state, 'theme'), [{ tone: 'error', message: 'Not saved yet' }])
  assert.deepEqual(rowFeedback(d.state, 'autostart'), [{ tone: 'error', message: 'The startup entry could not be written' }])
  assert.deepEqual(rowFeedback(d.state, 'history'), [
    { tone: 'warning', message: "The history couldn't be read, so it starts empty" },
  ])
  assert.deepEqual(rowFeedback(d.state, 'limit'), [])
  assert.equal(categoryError(d.state, 'general'), true)
  assert.equal(categoryError(d.state, 'search'), false, 'a warning does not flag its category')
  assert.equal(categoryError(d.state, 'updates'), false)
})

await scenario('a currency conversion that is not saved flags the Search page', () => {
  const d = new Driver()
  d.opened(4)
  d.send({ type: 'view', view: { ...view(4, 2, { currency: false }), unsaved: ['currency'] } })
  assert.deepEqual(rowFeedback(d.state, 'currency'), [{ tone: 'error', message: 'Not saved yet' }])
  assert.equal(categoryError(d.state, 'search'), true)
  assert.equal(categoryError(d.state, 'general'), false)
})

await scenario('seasonal decorations not saved flag the General page', () => {
  const d = new Driver()
  d.opened(4)
  d.send({ type: 'view', view: { ...view(4, 2, { seasonal: false }), unsaved: ['seasonal'] } })
  assert.deepEqual(rowFeedback(d.state, 'seasonal'), [{ tone: 'error', message: 'Not saved yet' }])
  assert.equal(categoryError(d.state, 'general'), true)
  assert.equal(categoryError(d.state, 'search'), false)
})

await scenario('a refused combination alone flags nothing: it is said on the page that tried it', () => {
  const d = new Driver()
  d.opened(4)
  d.send({ type: 'view', view: { ...view(4, 2), refused: { field: 'hotkey', message: 'Ctrl+K is already used by another program or by Windows.' } } })
  assert.equal(categoryError(d.state, 'general'), false)
})

await scenario('a log folder that cannot open says so under the links, until the page is left', () => {
  const d = new Driver()
  d.opened()
  d.send({ type: 'navigate', page: 'updates' })
  const [effect] = d.send({ type: 'openLogs' })
  assert.equal(effect.type, 'openLogs')
  const visit = effect.type === 'openLogs' ? effect.visit : -1
  d.send({ type: 'logsFailed', visit, message: 'The log folder could not be opened' })
  assert.deepEqual(logsFeedback(d.state), [{ tone: 'error', message: 'The log folder could not be opened' }])
  d.send({ type: 'back' })
  d.send({ type: 'logsFailed', visit, message: 'late' })
  d.send({ type: 'navigate', page: 'updates' })
  assert.deepEqual(logsFeedback(d.state), [])
})

await scenario('a combination taken elsewhere is asked about and recording goes on', () => {
  const d = new Driver()
  d.opened(6)
  d.send({ type: 'navigate', page: 'general' })
  d.send({ type: 'record', on: true })
  assert.deepEqual(d.send({ type: 'orphan', hotkey: 'Ctrl+Alt+F9', virtualKey: 120 }), [
    { type: 'taken', session: 6, field: 'hotkey', hotkey: 'Ctrl+Alt+F9', virtualKey: 120 },
  ], 'also while the host has yet to agree')
  d.send({ type: 'recordAnswer', attempt: 1, allowed: true, view: null })
  d.send({ type: 'view', view: { ...view(6, 2), refused: { field: 'hotkey', message: 'Ctrl+Alt+F9 is already used by another program or by Windows.' } } })
  assert.equal(d.state.recording, 'on', 'the answer does not end recording')
  assert.deepEqual(rowFeedback(d.state, 'hotkey'), [
    { tone: 'error', message: 'Ctrl+Alt+F9 is already used by another program or by Windows.' },
  ])
  assert.deepEqual(d.send({ type: 'chord', hotkey: 'Ctrl+K' }), [{ type: 'setHotkey', session: 6, hotkey: 'Ctrl+K' }])
  d.send({ type: 'record', on: false })
  assert.deepEqual(d.send({ type: 'orphan', hotkey: 'Ctrl+Alt+F9', virtualKey: 120 }), [], 'not once recording is over')
})

await scenario('our own hotkey delivered after an orphan still becomes the hotkey', () => {
  const d = new Driver()
  d.opened(6)
  d.send({ type: 'navigate', page: 'general' })
  d.send({ type: 'record', on: true })
  d.send({ type: 'recordAnswer', attempt: 1, allowed: true, view: null })
  d.send({ type: 'orphan', hotkey: 'Alt+Space', virtualKey: 32 })
  assert.deepEqual(d.send({ type: 'delivered', recorded: { session: 6, attempt: 1, hotkey: 'Alt+Space' } }), [
    { type: 'setHotkey', session: 6, hotkey: 'Alt+Space' },
  ])
})

await scenario('the answer to a recording carries the view that clears a refusal', () => {
  const d = new Driver()
  d.opened(6)
  d.send({ type: 'view', view: { ...view(6, 2), refused: { field: 'hotkey', message: 'Ctrl+K is already used by another program or by Windows.' } } })
  d.send({ type: 'navigate', page: 'general' })
  d.send({ type: 'record', on: true })
  d.send({ type: 'recordAnswer', attempt: 1, allowed: true, view: view(6, 3) })
  assert.equal(d.state.recording, 'on')
  assert.deepEqual(rowFeedback(d.state, 'hotkey'), [])
})

const ctrl = { ctrlKey: true }
const ctrlAlt = { ctrlKey: true, altKey: true }
const F9 = (modifiers: Partial<Chord>) => chord('F9', { keyCode: 120, ...modifiers }, 'F9')

await scenario('a key-up whose key-down never came, with every modifier pressed while listening, is a candidate', () => {
  assert.deepEqual(
    keys(
      ['down', chord('ControlLeft', ctrl, 'Control')],
      ['down', chord('AltLeft', ctrlAlt, 'Alt')],
      ['up', F9(ctrlAlt)],
      ['up', chord('AltLeft', ctrl, 'Alt')],
      ['up', chord('ControlLeft', {}, 'Control')],
    ),
    [{ hotkey: 'Ctrl+Alt+F9', virtualKey: 120 }],
  )
  assert.deepEqual(
    keys(['down', chord('ControlLeft', ctrl, 'Control')], ['up', chord('KeyK', { ctrlKey: true, keyCode: 75 }, 'k')]),
    [{ hotkey: 'Ctrl+K', virtualKey: 75 }],
  )
})

await scenario('a key whose key-down was seen, a modifier held from before or released first is not a candidate', () => {
  assert.deepEqual(
    keys(['down', chord('ControlLeft', ctrl, 'Control')], ['down', F9(ctrl)], ['up', F9(ctrl)]),
    [],
    'its key-down reached the page',
  )
  assert.deepEqual(keys(['up', F9(ctrl)]), [], 'Ctrl was held before recording started')
  assert.deepEqual(
    keys(['down', chord('ControlLeft', ctrl, 'Control')], ['up', F9(ctrlAlt)]),
    [],
    'Alt was held before recording started',
  )
  assert.deepEqual(
    keys(
      ['down', chord('ControlLeft', ctrl, 'Control')],
      ['down', chord('AltLeft', ctrlAlt, 'Alt')],
      ['up', chord('AltLeft', ctrl, 'Alt')],
      ['up', F9(ctrl)],
    ),
    [],
    'Alt released before the key: the combination held is not the one pressed',
  )
  assert.deepEqual(
    keys(['down', chord('ControlLeft', ctrl, 'Control')], ['up', chord('ControlLeft', {}, 'Control')], ['up', F9({})]),
    [],
    'a key alone is not a hotkey',
  )
})

await scenario('after the modifiers are all released, a new combination is tracked afresh', () => {
  assert.deepEqual(
    keys(
      ['down', chord('ControlLeft', ctrl, 'Control')],
      ['down', chord('AltLeft', ctrlAlt, 'Alt')],
      ['up', chord('AltLeft', ctrl, 'Alt')],
      ['up', chord('ControlLeft', {}, 'Control')],
      ['down', chord('ControlLeft', ctrl, 'Control')],
      ['up', F9(ctrl)],
    ),
    [{ hotkey: 'Ctrl+F9', virtualKey: 120 }],
  )
})

await scenario('the name and the virtual key must agree', () => {
  assert.deepEqual(
    keys(['down', chord('ControlLeft', ctrl, 'Control')], ['up', chord('Numpad1', { ctrlKey: true, keyCode: 35 }, 'End')]),
    [],
    'Numpad1 with Num Lock off arrives as End',
  )
  assert.deepEqual(
    keys(['down', chord('ControlLeft', ctrl, 'Control')], ['up', chord('Numpad1', { ctrlKey: true, keyCode: 97 }, '1')]),
    [{ hotkey: 'Ctrl+Numpad1', virtualKey: 97 }],
  )
  assert.equal(virtualKeyOf('F24'), 135)
  assert.equal(virtualKeyOf('Up'), 38)
  assert.equal(virtualKeyOf('Semicolon'), 186)
  assert.equal(virtualKeyOf('K'), 75)
  assert.equal(virtualKeyOf('NumpadEnter'), 13)
  assert.equal(virtualKeyOf('IntlRo'), null)
})

await scenario('on Linux a key is named by what it types on this keyboard', () => {
  const read = (code: string, keyCode: number, types: string | null) => {
    const result = readChord(chord(code, { metaKey: true, altKey: true, keyCode, types }, types ?? code), false, true)
    return result.kind === 'hotkey' ? result.hotkey.slice('Super+Alt+'.length) : result.kind
  }
  // An Italian keyboard, with the virtual keys WebKitGTK gives.
  assert.equal(read('Minus', 222, "'"), 'Quote')
  assert.equal(read('Slash', 189, '-'), 'Minus')
  assert.equal(read('Backquote', 220, '\\'), 'Backslash')
  assert.equal(read('Comma', 188, ','), 'Comma')
  assert.equal(read('Semicolon', 0, 'ò'), 'ò')
  assert.equal(read('IntlBackslash', 188, '<'), '<')
  assert.equal(read('Equal', 0, 'ì'), 'ì')
  assert.equal(read('BracketLeft', 0, ''), 'accent')
  // A French one, whose digits need Shift.
  assert.equal(read('Digit1', 49, '&'), '&')
  assert.equal(read('Digit1', 49, '1'), '1')
  // What does not move keeps its name.
  assert.equal(read('KeyQ', 65, 'a'), 'A')
  assert.equal(read('F7', 118, ''), 'F7')
  assert.equal(read('Numpad5', 101, '5'), 'Numpad5')
  assert.equal(read('Semicolon', 186, null), 'Semicolon')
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
  assert.deepEqual(readChord(chord('Delete', {}, 'Delete')), { kind: 'reset' })
  assert.deepEqual(readChord(chord('Delete', {}, 'Delete'), false, true), { kind: 'remove' }, 'on Linux the hotkey can be none')
  assert.deepEqual(readChord(chord('Delete', {}, 'Delete'), true, true), { kind: 'reset' }, 'a key of the window cannot')
  assert.deepEqual(readChord(chord('KeyK', {}, 'k')), { kind: 'ignore' }, 'a key alone is not a hotkey')
  assert.deepEqual(readChord(chord('IntlRo', { ctrlKey: true }, 'ro')), { kind: 'ignore' })
  assert.equal(keyName('ArrowUp'), 'Up')
  assert.equal(keyName('F24'), 'F24')
  assert.equal(keyName('F25'), null)
  assert.equal(keyName('Numpad7'), 'Numpad7')
})

await scenario('a hotkey is shown as keycaps', () => {
  assert.deepEqual(hotkeyParts('super+alt+space'), ['Win', 'Alt', 'Space'])
  assert.deepEqual(hotkeyParts('Win+Alt+Space', true), ['Super', 'Alt', 'Space'])
  assert.deepEqual(hotkeyParts('Ctrl + Shift + k'), ['Ctrl', 'Shift', 'K'])
  assert.deepEqual(hotkeyParts(DEFAULT_HOTKEY), ['Alt', 'Space'])
})

function windowKeys(seq: number, taken: Partial<Record<KeyField, string>> = {}, texts: Partial<Record<KeyField, string>> = {}): WindowKeys {
  const known: Record<string, number> = { Enter: 13, C: 67, O: 79 }
  return {
    seq,
    keys: KEY_FIELDS.map((field) => {
      const text = texts[field] ?? DEFAULT_KEYS[field]
      const parts = text.split('+')
      return {
        field,
        text,
        virtual_key: known[parts.at(-1) ?? ''] ?? 0,
        ctrl: parts.includes('Ctrl'),
        alt: parts.includes('Alt'),
        shift: parts.includes('Shift'),
        taken: taken[field] ?? null,
      }
    }),
  }
}

const press = (keyCode: number, modifiers: Partial<KeyPress> = {}): KeyPress => ({
  keyCode,
  ctrlKey: false,
  altKey: false,
  shiftKey: false,
  metaKey: false,
  composing: false,
  altGraph: false,
  ...modifiers,
})

await scenario('a key row records one key, sends it as an edit and stops; Backspace restores its default', () => {
  const d = new Driver()
  d.opened(6)
  d.send({ type: 'navigate', page: 'general' })
  d.send({ type: 'recordKey', field: 'open_key' })
  assert.equal(d.state.recordingKey, 'open_key')
  assert.deepEqual(d.send({ type: 'key', text: 'Ctrl+O' }), [
    { type: 'edit', session: 6, edit: { field: 'open_key', value: 'Ctrl+O' } },
  ])
  assert.equal(d.state.recordingKey, null)
  assert.deepEqual(d.send({ type: 'key', text: 'Ctrl+P' }), [], 'nothing once recording is over')

  d.send({ type: 'recordKey', field: 'copy_path_key' })
  assert.deepEqual(d.send({ type: 'resetKey' }), [
    { type: 'edit', session: 6, edit: { field: 'copy_path_key', value: 'Ctrl+Shift+C' } },
  ])

  d.send({ type: 'recordKey', field: 'open_folder_key' })
  assert.deepEqual(d.send({ type: 'back' }), [], 'Esc ends the recording first')
  assert.equal(d.state.page, 'general')
  assert.equal(d.state.recordingKey, null)

  d.send({ type: 'record', on: true })
  d.send({ type: 'recordKey', field: 'open_key' })
  assert.equal(d.state.recordingKey, null, 'not while the hotkey records')
  d.send({ type: 'record', on: false })
  d.send({ type: 'recordKey', field: 'open_key' })
  d.send({ type: 'hidden' })
  assert.equal(d.state.recordingKey, null)
})

await scenario('a key taken elsewhere while a key row records is asked about for that row', () => {
  const d = new Driver()
  d.opened(6)
  d.send({ type: 'navigate', page: 'general' })
  assert.deepEqual(d.send({ type: 'orphan', hotkey: 'Ctrl+Shift+C', virtualKey: 67 }), [], 'not while nothing records')
  d.send({ type: 'recordKey', field: 'copy_path_key' })
  assert.deepEqual(d.send({ type: 'orphan', hotkey: 'Ctrl+Shift+C', virtualKey: 67 }), [
    { type: 'taken', session: 6, field: 'copy_path_key', hotkey: 'Ctrl+Shift+C', virtualKey: 67 },
  ])
  d.send({
    type: 'view',
    view: { ...view(6, 2), refused: { field: 'copy_path_key', message: 'Ctrl+Shift+C is already used by another program or by Windows.' } },
  })
  assert.deepEqual(rowFeedback(d.state, 'copy_path_key'), [
    { tone: 'error', message: 'Ctrl+Shift+C is already used by another program or by Windows.' },
  ])
  assert.deepEqual(rowFeedback(d.state, 'hotkey'), [], 'only on the row that recorded')

  d.send({ type: 'keys', snapshot: windowKeys(1, { copy_path_key: 'Ctrl+Shift+C is already used by another program or by Windows.' }) })
  assert.equal(rowFeedback(d.state, 'copy_path_key').length, 1, 'the same message is said once')

  d.send({ type: 'back' })
  d.send({ type: 'recordKey', field: 'open_key' })
  assert.equal(d.state.view?.refused, null, 'a new recording clears the last refusal, as on the hotkey row')
})

await scenario('the keys in effect arrive in order, and a taken one is said on its row and flags General', () => {
  const d = new Driver()
  assert.equal(d.state.keys, null)
  const message = 'Ctrl+Shift+C is already used by another program or by Windows.'
  d.send({ type: 'keys', snapshot: windowKeys(1, { copy_path_key: message }) })
  d.send({ type: 'keys', snapshot: windowKeys(0) })
  assert.equal(d.state.keys?.seq, 1, 'an older snapshot is ignored')
  d.opened(6)
  assert.deepEqual(rowFeedback(d.state, 'copy_path_key'), [{ tone: 'error', message }])
  assert.equal(categoryError(d.state, 'general'), true)

  d.send({ type: 'view', view: view(6, 2, { copy_path_key: 'Ctrl+Alt+C' }) })
  assert.deepEqual(rowFeedback(d.state, 'copy_path_key'), [], 'not once another key is shown on the row')
  assert.equal(categoryError(d.state, 'general'), false)

  d.send({ type: 'keys', snapshot: windowKeys(2, {}, { copy_path_key: 'Ctrl+Alt+C' }) })
  assert.deepEqual(rowFeedback(d.state, 'copy_path_key'), [])
})

await scenario('a configured key matches by virtual key and modifiers, never while composing or with AltGr', () => {
  const keys = windowKeys(1)
  assert.equal(matchKey(keys, press(13)), 'open_key')
  assert.equal(matchKey(keys, press(13, { ctrlKey: true })), 'open_folder_key')
  assert.equal(matchKey(keys, press(67, { ctrlKey: true, shiftKey: true })), 'copy_path_key')
  assert.equal(matchKey(keys, press(13, { shiftKey: true })), null, 'modifiers must be the same')
  assert.equal(matchKey(keys, press(13, { composing: true })), null)
  assert.equal(matchKey(keys, press(67, { ctrlKey: true, shiftKey: true, altGraph: true })), null)
  assert.equal(matchKey(keys, press(13, { metaKey: true })), null)
  assert.equal(matchKey(null, press(13)), null, 'nothing before the first snapshot')
  const remapped = windowKeys(2, {}, { open_key: 'Alt+O' })
  assert.equal(matchKey(remapped, press(13)), null, 'Enter no longer opens')
  assert.equal(matchKey(remapped, press(79, { altKey: true })), 'open_key')
})

await scenario('a key row names keys by virtual key and accepts a key alone', () => {
  const bare = (code: string, keyCode: number, modifiers: Partial<Chord> = {}, key = code) =>
    readChord(chord(code, { keyCode, ...modifiers }, key), true)
  assert.deepEqual(bare('Enter', 13), { kind: 'hotkey', hotkey: 'Enter' })
  assert.deepEqual(bare('NumpadEnter', 13, { shiftKey: true }, 'Enter'), { kind: 'hotkey', hotkey: 'Shift+Enter' })
  assert.deepEqual(bare('Numpad1', 35, {}, 'End'), { kind: 'hotkey', hotkey: 'End' }, 'NumLock off: the key is End')
  assert.deepEqual(bare('Numpad1', 97, { ctrlKey: true }, '1'), { kind: 'hotkey', hotkey: 'Ctrl+Numpad1' })
  assert.deepEqual(bare('F5', 116), { kind: 'hotkey', hotkey: 'F5' })
  assert.deepEqual(bare('NumpadAdd', 107, { ctrlKey: true, altKey: true }, '+'), { kind: 'hotkey', hotkey: 'Ctrl+Alt+NumpadAdd' })
  assert.deepEqual(bare('KeyA', 65, {}, 'a'), { kind: 'hotkey', hotkey: 'A' }, 'the host says why a letter alone is refused')
  assert.deepEqual(bare('Escape', 27, {}, 'Escape'), { kind: 'cancel' })
  assert.deepEqual(bare('Backspace', 8, {}, 'Backspace'), { kind: 'reset' })
  assert.deepEqual(bare('KeyQ', 81, { ctrlKey: true, altKey: true, altGraph: true }, '@'), { kind: 'ignore' })
  assert.deepEqual(bare('Escape', 27, { ctrlKey: true }, 'Escape'), { kind: 'ignore' })
  assert.deepEqual(readChord(chord('Enter', { keyCode: 13 }, 'Enter')), { kind: 'ignore' }, 'the hotkey still needs a modifier')

  const step = lifted(startRelease(), chord('F5', { keyCode: 116 }, 'F5'), true)
  assert.deepEqual(step.orphan, { hotkey: 'F5', virtualKey: 116 }, 'a key alone can be taken too')
})

await scenario('the footer shows a key the way the bar shows it and names it for assistive technology', () => {
  assert.deepEqual(keycaps('Ctrl+Shift+C'), ['Ctrl', '⇧', 'C'])
  assert.deepEqual(keycaps('Enter'), ['↵'])
  assert.deepEqual(keycaps('Ctrl+Alt+Shift+NumpadMultiply'), ['Ctrl', 'Alt', '⇧', 'Num *'], 'long names get short legends')
  assert.deepEqual(keycaps('Alt+PageDown'), ['Alt', 'PgDn'])
  assert.deepEqual(keycaps('Ctrl+Numpad4'), ['Ctrl', 'Num 4'])
  assert.deepEqual(keycaps('Ctrl+BracketLeft'), ['Ctrl', '['])
  assert.deepEqual(keycaps('Alt+Down'), ['Alt', '↓'])
  assert.equal(ariaShortcut('Ctrl+Enter'), 'Control+Enter')
  assert.equal(ariaShortcut('Ctrl+Shift+C'), 'Control+Shift+C')
  assert.equal(ariaShortcut('Alt+Up'), 'Alt+ArrowUp')
  assert.equal(ariaShortcut('Ctrl+Period'), 'Control+.')
})

await scenario('a hotkey that the desktop assigns is shown as the desktop writes it', () => {
  assert.equal(desktopHotkeyRow({ kind: 'keys', keys: 'Meta+Alt+Spazio' }).keys, 'Meta+Alt+Spazio')
  assert.equal(desktopHotkeyRow({ kind: 'no_keys' }).keys, 'None')
  const unsupported = desktopHotkeyRow({ kind: 'unsupported' })
  assert.equal(unsupported.keys, 'None')
  assert.match(unsupported.description, /compass-ui --toggle/)
})

console.log('all settings checks passed')
