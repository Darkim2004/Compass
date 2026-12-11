import type { Edit, Field, RecordedHotkey, SettingsView, UpdateStatus } from './types'

export type Page = 'main' | 'general' | 'search' | 'updates'
export type SubPage = Exclude<Page, 'main'>

export const CATEGORIES: readonly SubPage[] = ['general', 'search', 'updates']

export const TITLES: Readonly<Record<Page, string>> = {
  main: 'Settings',
  general: 'General',
  search: 'Search & history',
  updates: 'Updates & about',
}

export const DEFAULT_HOTKEY = 'Alt+Space'

export type Recording = 'off' | 'starting' | 'on'

export interface SettingsState {
  readonly page: Page | null
  readonly direction: 'forward' | 'back'
  readonly entered: number
  readonly request: number
  readonly session: number | null
  readonly view: SettingsView | null
  readonly revision: number
  readonly selected: number
  readonly recording: Recording
  readonly attempt: number
  readonly updates: UpdateStatus
  readonly failure: string | null
  readonly signals: { readonly closed: number; readonly entered: number }
}

export type SettingsEvent =
  | { type: 'open' }
  | { type: 'opened'; request: number; view: SettingsView }
  | { type: 'openFailed'; request: number; message: string }
  | { type: 'view'; view: SettingsView }
  | { type: 'failed'; message: string }
  | { type: 'stale' }
  | { type: 'navigate'; page: SubPage }
  | { type: 'back' }
  | { type: 'move'; delta: number }
  | { type: 'hover'; index: number }
  | { type: 'activate' }
  | { type: 'edit'; edit: Edit }
  | { type: 'record'; on: boolean }
  | { type: 'recordAnswer'; attempt: number; allowed: boolean }
  | { type: 'chord'; hotkey: string }
  | { type: 'delivered'; recorded: RecordedHotkey }
  | { type: 'hidden' }
  | { type: 'updates'; status: UpdateStatus }
  | { type: 'clearHistory' }
  | { type: 'checkUpdates' }
  | { type: 'openFile' }
  | { type: 'openLogs' }

export type SettingsEffect =
  | { type: 'open'; request: number }
  | { type: 'edit'; session: number; edit: Edit }
  | { type: 'commit'; session: number }
  | { type: 'close'; session: number }
  | { type: 'record'; session: number; on: boolean; attempt: number }
  | { type: 'setHotkey'; session: number; hotkey: string }
  | { type: 'clearHistory' }
  | { type: 'checkUpdates' }
  | { type: 'updateStatus' }
  | { type: 'openFile' }
  | { type: 'openLogs' }

export interface SettingsStep {
  state: SettingsState
  effects: SettingsEffect[]
}

export function initialSettings(): SettingsState {
  return {
    page: null,
    direction: 'forward',
    entered: 0,
    request: 0,
    session: null,
    view: null,
    revision: 0,
    selected: 0,
    recording: 'off',
    attempt: 0,
    updates: { state: 'idle' },
    failure: null,
    signals: { closed: 0, entered: 0 },
  }
}

export function isOpen(state: Pick<SettingsState, 'page'>): boolean {
  return state.page !== null
}

export function unsaved(state: SettingsState, field: Field): boolean {
  return state.view?.unsaved.includes(field) ?? false
}

export function fieldError(state: SettingsState, field: Field): string | null {
  return state.view?.errors.find((error) => error.field === field)?.message ?? null
}

export function stepSettings(state: SettingsState, event: SettingsEvent): SettingsStep {
  switch (event.type) {
    case 'open': {
      if (state.page !== null) return just(state)
      const request = state.request + 1
      return {
        state: enter({ ...state, request, session: null, view: null, revision: 0, selected: 0, failure: null }, 'main', 'forward'),
        effects: [{ type: 'open', request }, { type: 'updateStatus' }],
      }
    }
    case 'opened':
      if (state.page === null || event.request !== state.request) {
        return { state, effects: [{ type: 'close', session: event.view.session }] }
      }
      return just({ ...state, session: event.view.session, view: event.view, revision: event.view.revision })
    case 'openFailed':
      if (state.page === null || event.request !== state.request) return just(state)
      return just({ ...state, failure: event.message, recording: 'off' })
    case 'view':
      return received(state, event.view)
    case 'failed':
      return state.page === null ? just(state) : just({ ...state, failure: event.message, recording: 'off' })
    case 'stale':
      return just(state)
    case 'navigate':
      if (state.page !== 'main') return just(state)
      return just(enter({ ...state, selected: CATEGORIES.indexOf(event.page) }, event.page, 'forward'))
    case 'back':
      return back(state)
    case 'move':
      if (state.page !== 'main') return just(state)
      return just({ ...state, selected: clamp(state.selected + event.delta, 0, CATEGORIES.length - 1) })
    case 'hover':
      if (state.page !== 'main' || event.index < 0 || event.index >= CATEGORIES.length) return just(state)
      return just({ ...state, selected: event.index })
    case 'activate':
      if (state.page !== 'main') return just(state)
      return stepSettings(state, { type: 'navigate', page: CATEGORIES[state.selected] })
    case 'edit':
      return withSession(state, (session) => [{ type: 'edit', session, edit: event.edit }])
    case 'record': {
      if (event.on === (state.recording !== 'off')) return just(state)
      const attempt = event.on ? state.attempt + 1 : state.attempt
      return withSession({ ...state, recording: event.on ? 'starting' : 'off', attempt }, (session) => [
        { type: 'record', session, on: event.on, attempt },
      ])
    }
    case 'recordAnswer':
      if (event.attempt !== state.attempt || state.recording !== 'starting') return just(state)
      return just({ ...state, recording: event.allowed ? 'on' : 'off' })
    case 'chord':
      if (state.recording !== 'on') return just(state)
      return withSession({ ...state, recording: 'off' }, (session) => [
        { type: 'setHotkey', session, hotkey: event.hotkey },
      ])
    case 'delivered': {
      const { session, attempt, hotkey } = event.recorded
      if (state.recording === 'off' || session !== state.session || attempt !== state.attempt) return just(state)
      return withSession({ ...state, recording: 'off' }, (current) => [{ type: 'setHotkey', session: current, hotkey }])
    }
    case 'hidden':
      if (state.page === null) return just(state)
      return just({ ...state, page: null, session: null, recording: 'off' })
    case 'updates':
      return just({ ...state, updates: event.status })
    case 'clearHistory':
    case 'checkUpdates':
    case 'openFile':
    case 'openLogs':
      return state.page === null ? just(state) : { state, effects: [{ type: event.type }] }
  }
}

export type Serial = <T>(task: () => Promise<T>) => Promise<T>

export function createSerial(): Serial {
  let last: Promise<unknown> = Promise.resolve()
  return (task) => {
    const next = last.then(task, task)
    last = next.catch(() => undefined)
    return next
  }
}

function just(state: SettingsState): SettingsStep {
  return { state, effects: [] }
}

function clamp(value: number, low: number, high: number): number {
  return Math.min(high, Math.max(low, value))
}

function enter(state: SettingsState, page: Page, direction: 'forward' | 'back'): SettingsState {
  return {
    ...state,
    page,
    direction,
    entered: state.entered + 1,
    failure: null,
    signals: { ...state.signals, entered: state.signals.entered + 1 },
  }
}

function withSession(state: SettingsState, effects: (session: number) => SettingsEffect[]): SettingsStep {
  if (state.page === null || state.session === null) return just({ ...state, recording: 'off' })
  return { state, effects: effects(state.session) }
}

function received(state: SettingsState, view: SettingsView): SettingsStep {
  if (state.page === null || view.session !== state.session || view.revision <= state.revision) return just(state)
  return just({ ...state, view, revision: view.revision, failure: null })
}

function back(state: SettingsState): SettingsStep {
  if (state.page === null) return just(state)
  if (state.recording !== 'off') return stepSettings(state, { type: 'record', on: false })
  if (state.page === 'main') {
    const closed: SettingsState = {
      ...state,
      page: null,
      session: null,
      signals: { ...state.signals, closed: state.signals.closed + 1 },
    }
    return state.session === null ? just(closed) : { state: closed, effects: [{ type: 'close', session: state.session }] }
  }
  const left = enter(state, 'main', 'back')
  return state.session === null ? just(left) : { state: left, effects: [{ type: 'commit', session: state.session }] }
}

const MODIFIERS = ['Control', 'Alt', 'Shift', 'Meta', 'OS']

const NAMED: Readonly<Record<string, string>> = {
  ArrowUp: 'Up',
  ArrowDown: 'Down',
  ArrowLeft: 'Left',
  ArrowRight: 'Right',
}

const ACCEPTED = new Set([
  'Space',
  'Backquote',
  'Minus',
  'Equal',
  'BracketLeft',
  'BracketRight',
  'Backslash',
  'Semicolon',
  'Quote',
  'Comma',
  'Period',
  'Slash',
  'Enter',
  'Tab',
  'Delete',
  'Insert',
  'Home',
  'End',
  'PageUp',
  'PageDown',
  'Backspace',
  'Pause',
  'PrintScreen',
  'NumpadAdd',
  'NumpadSubtract',
  'NumpadMultiply',
  'NumpadDivide',
  'NumpadDecimal',
  'NumpadEnter',
])

export function keyName(code: string): string | null {
  if (/^Key[A-Z]$/.test(code)) return code.slice(3)
  if (/^Digit[0-9]$/.test(code)) return code.slice(5)
  if (/^Numpad[0-9]$/.test(code)) return code
  if (/^F([1-9]|1[0-9]|2[0-4])$/.test(code)) return code
  if (code in NAMED) return NAMED[code]
  return ACCEPTED.has(code) ? code : null
}

const VIRTUAL_PUNCTUATION: Readonly<Record<number, string>> = {
  186: 'Semicolon',
  187: 'Equal',
  188: 'Comma',
  189: 'Minus',
  190: 'Period',
  191: 'Slash',
  192: 'Backquote',
  219: 'BracketLeft',
  220: 'Backslash',
  221: 'BracketRight',
  222: 'Quote',
}

export function virtualKeyName(keyCode: number): string | null {
  if ((keyCode >= 65 && keyCode <= 90) || (keyCode >= 48 && keyCode <= 57)) return String.fromCharCode(keyCode)
  return VIRTUAL_PUNCTUATION[keyCode] ?? null
}

export interface Chord {
  readonly code: string
  readonly keyCode: number
  readonly key: string
  readonly ctrlKey: boolean
  readonly altKey: boolean
  readonly shiftKey: boolean
  readonly metaKey: boolean
}

export type ChordResult = { kind: 'ignore' } | { kind: 'cancel' } | { kind: 'reset' } | { kind: 'hotkey'; hotkey: string }

export function readChord(chord: Chord): ChordResult {
  if (MODIFIERS.includes(chord.key)) return { kind: 'ignore' }
  const modifiers = [
    chord.metaKey && 'Win',
    chord.ctrlKey && 'Ctrl',
    chord.altKey && 'Alt',
    chord.shiftKey && 'Shift',
  ].filter((name): name is string => name !== false)
  if (modifiers.length === 0) {
    if (chord.code === 'Escape') return { kind: 'cancel' }
    if (chord.code === 'Backspace' || chord.code === 'Delete') return { kind: 'reset' }
    return { kind: 'ignore' }
  }
  const name = (chord.code.startsWith('Numpad') ? null : virtualKeyName(chord.keyCode)) ?? keyName(chord.code)
  return name === null ? { kind: 'ignore' } : { kind: 'hotkey', hotkey: [...modifiers, name].join('+') }
}

export function hotkeyParts(hotkey: string): string[] {
  return hotkey
    .split('+')
    .map((part) => part.trim())
    .filter((part) => part !== '')
    .map((part) => {
      const lower = part.toLowerCase()
      if (lower === 'super' || lower === 'windows' || lower === 'meta') return 'Win'
      if (lower === 'control') return 'Ctrl'
      return part[0].toUpperCase() + part.slice(1)
    })
}

export function updateText(status: UpdateStatus): string | null {
  switch (status.state) {
    case 'idle':
      return null
    case 'checking':
      return 'Checking for updates…'
    case 'downloading':
      return `Downloading Compass ${status.version}…`
    case 'ready':
      return `Compass ${status.version} is ready: install it from the tray icon or the notification`
    case 'available':
      return `Compass ${status.version} is available: download it from the tray icon`
    case 'installing':
      return `Installing Compass ${status.version}…`
  }
}
