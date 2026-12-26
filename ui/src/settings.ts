import { initialIndexPage, stepIndex } from './indexPage.ts'
import type { IndexEffect, IndexEvent, IndexPage } from './indexPage.ts'
import { LINUX } from './platform.ts'
import type {
  CheckOutcome,
  DesktopHotkey,
  Edit,
  Field,
  RecordedHotkey,
  SettingsView,
  UpdateSnapshot,
  UpdateStatus,
  WindowKey,
  WindowKeys,
} from './types'

export type Page = 'main' | 'general' | 'search' | 'index' | 'updates'
export type SubPage = Exclude<Page, 'main'>

export const CATEGORIES: readonly SubPage[] = ['general', 'search', 'index', 'updates']

export const TITLES: Readonly<Record<Page, string>> = {
  main: 'Settings',
  general: 'General',
  search: 'Search & history',
  index: 'Index status',
  updates: 'Updates & about',
}

export const DEFAULT_HOTKEY = LINUX ? 'Super+Alt+Space' : 'Alt+Space'
export const CONFIRM_MS = 3000

export type KeyField = 'open_key' | 'open_folder_key' | 'copy_path_key'

export const KEY_FIELDS: readonly KeyField[] = ['open_key', 'open_folder_key', 'copy_path_key']

export const DEFAULT_KEYS: Readonly<Record<KeyField, string>> = {
  open_key: 'Enter',
  open_folder_key: 'Ctrl+Enter',
  copy_path_key: 'Ctrl+Shift+C',
}

export type Recording = 'off' | 'starting' | 'on'

export type Tone = 'success' | 'info' | 'warning' | 'error'

export interface Feedback {
  readonly tone: Tone
  readonly message: string
}

interface Pending {
  readonly id: number
  readonly visit: number
  readonly pending: boolean
}

export interface CheckState extends Pending {
  readonly outcome: CheckOutcome | null
}

export interface ActionState extends Pending {
  readonly error: string | null
}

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
  readonly recordingKey: KeyField | null
  readonly attempt: number
  readonly keys: WindowKeys | null
  readonly updates: UpdateStatus
  readonly updatesSeq: number
  readonly actions: number
  readonly check: CheckState | null
  readonly install: ActionState | null
  readonly cleared: ActionState | null
  readonly confirm: { readonly until: number } | null
  readonly logs: { readonly visit: number; readonly message: string } | null
  readonly index: IndexPage
  readonly failure: string | null
  readonly signals: { readonly closed: number; readonly entered: number }
}

export type SettingsEvent =
  | { type: 'open'; page?: SubPage }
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
  | { type: 'recordAnswer'; attempt: number; allowed: boolean; view: SettingsView | null }
  | { type: 'chord'; hotkey: string }
  | { type: 'orphan'; hotkey: string; virtualKey: number }
  | { type: 'delivered'; recorded: RecordedHotkey }
  | { type: 'recordKey'; field: KeyField | null }
  | { type: 'key'; text: string }
  | { type: 'resetKey' }
  | { type: 'hidden' }
  | { type: 'keys'; snapshot: WindowKeys }
  | { type: 'updates'; snapshot: UpdateSnapshot }
  | { type: 'clearHistory'; now: number }
  | { type: 'confirmExpired'; until: number }
  | { type: 'cleared'; id: number; error: string | null }
  | { type: 'checkUpdates' }
  | { type: 'checked'; id: number; outcome: CheckOutcome }
  | { type: 'install' }
  | { type: 'installed'; id: number; error: string | null }
  | { type: 'openFile' }
  | { type: 'openLogs' }
  | { type: 'logsFailed'; visit: number; message: string }
  | { type: 'index'; event: IndexEvent }

export type SettingsEffect =
  | { type: 'open'; request: number }
  | { type: 'edit'; session: number; edit: Edit }
  | { type: 'commit'; session: number }
  | { type: 'close'; session: number }
  | { type: 'record'; session: number; on: boolean; attempt: number }
  | { type: 'setHotkey'; session: number; hotkey: string }
  | { type: 'taken'; session: number; field: Field; hotkey: string; virtualKey: number }
  | { type: 'refreshView'; session: number }
  | { type: 'startConfirm'; ms: number; until: number }
  | { type: 'clearHistory'; id: number }
  | { type: 'checkUpdates'; id: number }
  | { type: 'install'; id: number; version: string }
  | { type: 'updateStatus' }
  | { type: 'openFile' }
  | { type: 'openLogs'; visit: number }
  | { type: 'index'; effect: IndexEffect }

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
    recordingKey: null,
    attempt: 0,
    keys: null,
    updates: { state: 'idle' },
    updatesSeq: -1,
    actions: 0,
    check: null,
    install: null,
    cleared: null,
    confirm: null,
    logs: null,
    index: initialIndexPage(),
    failure: null,
    signals: { closed: 0, entered: 0 },
  }
}

export function isOpen(state: Pick<SettingsState, 'page'>): boolean {
  return state.page !== null
}

export function installing(state: Pick<SettingsState, 'install'>): boolean {
  return state.install?.pending === true
}

const INERT_WHILE_INSTALLING: ReadonlySet<SettingsEvent['type']> = new Set<SettingsEvent['type']>([
  'edit',
  'record',
  'chord',
  'orphan',
  'delivered',
  'recordKey',
  'key',
  'resetKey',
  'clearHistory',
  'checkUpdates',
  'install',
])

export function stepSettings(state: SettingsState, event: SettingsEvent): SettingsStep {
  const next = stepIn(state, event)
  const onIndex = next.state.page === 'index'
  if (onIndex === (state.page === 'index')) return next
  const turned = indexStep(next.state, { type: onIndex ? 'enter' : 'leave' })
  return { state: turned.state, effects: [...next.effects, ...turned.effects] }
}

function indexStep(state: SettingsState, event: IndexEvent): SettingsStep {
  const next = stepIndex(state.index, event)
  return {
    state: next.state === state.index ? state : { ...state, index: next.state },
    effects: next.effects.map((effect) => ({ type: 'index', effect })),
  }
}

function stepIn(state: SettingsState, event: SettingsEvent): SettingsStep {
  if (installing(state) && INERT_WHILE_INSTALLING.has(event.type)) return just(state)
  switch (event.type) {
    case 'open': {
      if (state.page !== null) return just(state)
      const request = state.request + 1
      const page = event.page ?? 'main'
      const selected = event.page === undefined ? 0 : CATEGORIES.indexOf(event.page)
      return {
        state: enter({ ...state, request, session: null, view: null, revision: 0, selected, failure: null }, page, 'forward'),
        effects: [{ type: 'open', request }, { type: 'updateStatus' }],
      }
    }
    case 'opened':
      if (state.page === null || event.request !== state.request) {
        return { state, effects: [{ type: 'close', session: event.view.session }] }
      }
      return just(disarmed({ ...state, session: event.view.session, view: event.view, revision: event.view.revision }))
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
      return stepIn(state, { type: 'navigate', page: CATEGORIES[state.selected] })
    case 'edit':
      return withSession(state, (session) => [{ type: 'edit', session, edit: event.edit }])
    case 'record': {
      if (event.on === (state.recording !== 'off')) return just(state)
      const attempt = event.on ? state.attempt + 1 : state.attempt
      return withSession({ ...state, recording: event.on ? 'starting' : 'off', recordingKey: null, attempt }, (session) => [
        { type: 'record', session, on: event.on, attempt },
      ])
    }
    case 'recordKey':
      if (event.field !== null && (state.page === null || state.session === null || state.recording !== 'off')) {
        return just(state)
      }
      if (event.field === null || state.view?.refused == null) return just({ ...state, recordingKey: event.field })
      return just({ ...state, recordingKey: event.field, view: { ...state.view, refused: null } })
    case 'key':
    case 'resetKey': {
      const field = state.recordingKey
      if (field === null) return just(state)
      const value = event.type === 'key' ? event.text : DEFAULT_KEYS[field]
      return withSession({ ...state, recordingKey: null }, (session) => [
        { type: 'edit', session, edit: { field, value } },
      ])
    }
    case 'recordAnswer': {
      const shown = event.view === null ? just(state) : received(state, event.view)
      if (event.attempt !== state.attempt || state.recording !== 'starting') return shown
      return just({ ...shown.state, recording: event.allowed ? 'on' : 'off' })
    }
    case 'chord':
      if (state.recording !== 'on') return just(state)
      return withSession({ ...state, recording: 'off' }, (session) => [
        { type: 'setHotkey', session, hotkey: event.hotkey },
      ])
    case 'orphan': {
      const field: Field | null = state.recordingKey ?? (state.recording === 'off' ? null : 'hotkey')
      if (field === null || state.page === null || state.session === null) return just(state)
      return {
        state,
        effects: [{ type: 'taken', session: state.session, field, hotkey: event.hotkey, virtualKey: event.virtualKey }],
      }
    }
    case 'delivered': {
      const { session, attempt, hotkey } = event.recorded
      if (state.recording === 'off' || session !== state.session || attempt !== state.attempt) return just(state)
      return withSession({ ...state, recording: 'off' }, (current) => [{ type: 'setHotkey', session: current, hotkey }])
    }
    case 'hidden':
      if (state.page === null) return just({ ...state, install: null })
      return just({ ...forget(state), page: null, session: null, recording: 'off', install: null })
    case 'keys':
      if (state.keys !== null && event.snapshot.seq <= state.keys.seq) return just(state)
      return just({ ...state, keys: event.snapshot })
    case 'updates':
      if (event.snapshot.seq <= state.updatesSeq) return just(state)
      return just({ ...state, updates: event.snapshot.status, updatesSeq: event.snapshot.seq })
    case 'clearHistory': {
      if (state.page === null || state.view?.settings.history !== true || state.cleared?.pending) return just(state)
      if (state.confirm !== null && event.now < state.confirm.until) {
        const id = state.actions + 1
        return {
          state: { ...state, actions: id, confirm: null, cleared: { id, visit: state.entered, pending: true, error: null } },
          effects: [{ type: 'clearHistory', id }],
        }
      }
      const until = event.now + CONFIRM_MS
      return {
        state: { ...state, confirm: { until }, cleared: null },
        effects: [{ type: 'startConfirm', ms: CONFIRM_MS, until }],
      }
    }
    case 'confirmExpired':
      if (state.confirm?.until !== event.until) return just(state)
      return just({ ...state, confirm: null })
    case 'cleared':
      if (state.cleared?.id !== event.id) return just(state)
      return just({ ...state, cleared: { ...state.cleared, pending: false, error: event.error } })
    case 'checkUpdates': {
      if (state.page === null || state.check?.pending || updateControl(state).action !== 'check') return just(state)
      const id = state.actions + 1
      return {
        state: { ...state, actions: id, check: { id, visit: state.entered, pending: true, outcome: null } },
        effects: [{ type: 'checkUpdates', id }],
      }
    }
    case 'checked':
      if (state.check?.id !== event.id) return just(state)
      return just({ ...state, check: { ...state.check, pending: false, outcome: event.outcome } })
    case 'install': {
      const status = state.updates
      if (state.page === null || (status.state !== 'ready' && status.state !== 'available')) return just(state)
      const id = state.actions + 1
      return {
        state: { ...state, actions: id, install: { id, visit: state.entered, pending: true, error: null } },
        effects: [{ type: 'install', id, version: status.version }],
      }
    }
    case 'installed': {
      if (state.install?.id !== event.id) return just(state)
      if (event.error === null) return just({ ...state, install: null })
      const visit = state.page === 'updates' ? state.entered : UNSEEN
      const next = { ...state, install: { ...state.install, visit, pending: false, error: event.error } }
      return next.session === null ? just(next) : { state: next, effects: [{ type: 'refreshView', session: next.session }] }
    }
    case 'openFile':
      return state.page === null ? just(state) : { state, effects: [{ type: 'openFile' }] }
    case 'openLogs':
      if (state.page === null) return just(state)
      return { state: { ...state, logs: null }, effects: [{ type: 'openLogs', visit: state.entered }] }
    case 'logsFailed':
      if (state.page === null || event.visit !== state.entered) return just(state)
      return just({ ...state, logs: { visit: event.visit, message: event.message } })
    case 'index':
      return indexStep(state, event.event)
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

const UNSEEN = -1

function forget(state: SettingsState): SettingsState {
  return {
    ...state,
    recordingKey: null,
    check: null,
    cleared: null,
    confirm: null,
    logs: null,
    install: installing(state) ? state.install : null,
  }
}

function enter(state: SettingsState, page: Page, direction: 'forward' | 'back'): SettingsState {
  const entered = state.entered + 1
  const install = state.install
  const unseen = install !== null && !install.pending && install.visit === UNSEEN
  return {
    ...forget(state),
    install: unseen ? { ...install, visit: page === 'updates' ? entered : UNSEEN } : forget(state).install,
    page,
    direction,
    entered,
    failure: null,
    signals: { ...state.signals, entered: state.signals.entered + 1 },
  }
}

function disarmed(state: SettingsState): SettingsState {
  return state.confirm !== null && state.view?.settings.history !== true ? { ...state, confirm: null } : state
}

function withSession(state: SettingsState, effects: (session: number) => SettingsEffect[]): SettingsStep {
  if (state.page === null || state.session === null) return just({ ...state, recording: 'off', recordingKey: null })
  return { state, effects: effects(state.session) }
}

function received(state: SettingsState, view: SettingsView): SettingsStep {
  if (state.page === null || view.session !== state.session || view.revision <= state.revision) return just(state)
  return just(disarmed({ ...state, view, revision: view.revision, failure: null }))
}

function back(state: SettingsState): SettingsStep {
  if (state.page === null) return just(state)
  if (state.recording !== 'off') return stepIn(state, { type: 'record', on: false })
  if (state.recordingKey !== null) return just({ ...state, recordingKey: null })
  if (state.page === 'main') {
    const closed: SettingsState = {
      ...forget(state),
      page: null,
      session: null,
      signals: { ...state.signals, closed: state.signals.closed + 1 },
    }
    return state.session === null ? just(closed) : { state: closed, effects: [{ type: 'close', session: state.session }] }
  }
  const left = enter(state, 'main', 'back')
  return state.session === null ? just(left) : { state: left, effects: [{ type: 'commit', session: state.session }] }
}

function shownThisVisit<T extends { readonly visit: number }>(state: SettingsState, value: T | null): T | null {
  return value !== null && value.visit === state.entered ? value : null
}

// The Hotkey row where the desktop assigns the keys: Compass shows them and cannot change them.
export function desktopHotkeyRow(desktop: DesktopHotkey): { keys: string; description: string } {
  switch (desktop.kind) {
    case 'keys':
      return { keys: desktop.keys, description: "Shows and hides Compass. Change it among the shortcuts in the system's settings." }
    case 'no_keys':
      return { keys: 'None', description: "Shows and hides Compass. Give it keys among the shortcuts in the system's settings." }
    case 'unsupported':
      return { keys: 'None', description: "This desktop doesn't let Compass set one. Add a shortcut that runs compass-ui --toggle." }
  }
}

export function rowFeedback(state: SettingsState, field: Field): Feedback[] {
  const view = state.view
  if (view === null) return []
  const notes: Feedback[] = []
  const add = (tone: Feedback['tone'], message: string | null | undefined) => {
    if (message != null && !notes.some((note) => note.message === message)) notes.push({ tone, message })
  }
  const error = view.errors.find((note) => note.field === field)?.message
  if (error !== undefined) add('error', error)
  else if (view.unsaved.includes(field)) add('error', 'Not saved yet')
  if (view.refused?.field === field) add('error', view.refused.message)
  if (field === 'hotkey') add('error', view.hotkey_error)
  add('error', takenKey(state, field)?.taken)
  add('warning', view.warnings.find((note) => note.field === field)?.message)
  return notes
}

export function clearFeedback(state: SettingsState): Feedback[] {
  const cleared = shownThisVisit(state, state.cleared)
  if (cleared === null || cleared.pending) return []
  return [cleared.error === null ? { tone: 'success', message: 'History cleared.' } : { tone: 'error', message: cleared.error }]
}

export function logsFeedback(state: SettingsState): Feedback[] {
  const logs = shownThisVisit(state, state.logs)
  return logs === null ? [] : [{ tone: 'error', message: logs.message }]
}

function takenKey(state: SettingsState, field: Field): WindowKey | null {
  const key = state.keys?.keys.find((key) => key.field === field)
  if (key === undefined || key.taken === null || state.view === null) return null
  return key.text === state.view.settings[key.field as KeyField] ? key : null
}

const PAGE_FIELDS: Readonly<Record<SubPage, readonly Field[]>> = {
  general: ['hotkey', 'theme', 'seasonal', 'autostart', ...KEY_FIELDS],
  search: ['limit', 'fuzzy', 'multi_word', 'currency', 'windows_settings', 'history'],
  index: [],
  updates: ['updates'],
}

export function categoryError(state: SettingsState, page: SubPage): boolean {
  const view = state.view
  if (view === null) return false
  const fields = PAGE_FIELDS[page]
  const failed = view.errors.some((note) => fields.includes(note.field))
  const unsavedHere = view.unsaved.some((field) => fields.includes(field))
  const taken = fields.some((field) => takenKey(state, field) !== null)
  return failed || unsavedHere || taken || (page === 'general' && view.hotkey_error !== null)
}

export interface KeyPress {
  readonly keyCode: number
  readonly ctrlKey: boolean
  readonly altKey: boolean
  readonly shiftKey: boolean
  readonly metaKey: boolean
  readonly composing: boolean
  readonly altGraph: boolean
}

export function matchKey(keys: WindowKeys | null, press: KeyPress): KeyField | null {
  if (keys === null || press.composing || press.altGraph || press.metaKey) return null
  const key = keys.keys.find(
    (key) =>
      key.virtual_key === press.keyCode &&
      key.ctrl === press.ctrlKey &&
      key.alt === press.altKey &&
      key.shift === press.shiftKey,
  )
  return key === undefined ? null : (key.field as KeyField)
}

export function windowKey(keys: WindowKeys | null, field: KeyField): WindowKey | null {
  return keys?.keys.find((key) => key.field === field) ?? null
}

const PUNCTUATION: Readonly<Record<string, string>> = {
  Semicolon: ';',
  Equal: '=',
  Comma: ',',
  Minus: '-',
  Period: '.',
  Slash: '/',
  Backquote: '`',
  BracketLeft: '[',
  Backslash: '\\',
  BracketRight: ']',
  Quote: "'",
}

const TYPED_KEYS: Readonly<Record<string, string>> = Object.fromEntries(Object.entries(PUNCTUATION).map(([name, character]) => [character, name]))

const KEYCAPS: Readonly<Record<string, string>> = {
  ...PUNCTUATION,
  Enter: '↵',
  Shift: '⇧',
  Up: '↑',
  Down: '↓',
  Left: '←',
  Right: '→',
  PageUp: 'PgUp',
  PageDown: 'PgDn',
  Delete: 'Del',
  Insert: 'Ins',
  Backspace: 'Bksp',
  PrintScreen: 'PrtSc',
  NumpadAdd: 'Num +',
  NumpadSubtract: 'Num -',
  NumpadMultiply: 'Num *',
  NumpadDivide: 'Num /',
  NumpadDecimal: 'Num .',
}

export function keycaps(text: string): string[] {
  return text.split('+').map((part) => KEYCAPS[part] ?? part.replace(/^Numpad(\d)$/, 'Num $1'))
}

const ARIA_NAMES: Readonly<Record<string, string>> = {
  ...PUNCTUATION,
  Ctrl: 'Control',
  Up: 'ArrowUp',
  Down: 'ArrowDown',
  Left: 'ArrowLeft',
  Right: 'ArrowRight',
}

export function ariaShortcut(text: string): string {
  return text
    .split('+')
    .map((part) => ARIA_NAMES[part] ?? part)
    .join('+')
}

export function updateAvailable(status: UpdateStatus): string | null {
  switch (status.state) {
    case 'ready':
      return `Compass ${status.version} is ready to install`
    case 'available':
      return `Compass ${status.version} is available`
    default:
      return null
  }
}

export interface UpdateControl {
  readonly label: string
  readonly action: 'check' | 'install' | null
  readonly busy: string | null
  readonly progress: number | null
  readonly feedback: readonly Feedback[]
}

export function updateControl(state: SettingsState): UpdateControl {
  const status = state.updates
  const check = shownThisVisit(state, state.check)
  const install = state.install
  const notes: Feedback[] = []
  const installError = shownThisVisit(state, install)?.error ?? null
  if (installError !== null) notes.push({ tone: 'error', message: installError })
  const outcome = check?.outcome ?? null
  if (outcome?.outcome === 'failed') notes.push({ tone: 'error', message: outcome.message })
  const checking = state.check?.pending === true
  const control = (label: string, action: UpdateControl['action'], busy: string | null = null): UpdateControl => ({
    label,
    action: busy === null ? action : null,
    busy,
    progress: null,
    feedback: notes,
  })
  switch (status.state) {
    case 'idle':
      if (outcome?.outcome === 'latest') notes.push({ tone: 'success', message: `Compass ${outcome.version} is the latest version.` })
      return control('Check now', 'check', checking ? 'Checking for updates' : null)
    case 'checking':
      return control('Check now', 'check', 'Checking for updates')
    case 'downloading': {
      const percent = status.progress === null ? '…' : ` · ${status.progress}%`
      notes.push({ tone: 'info', message: `Downloading Compass ${status.version}${percent}` })
      return { ...control('Check now', 'check', `Downloading Compass ${status.version}`), progress: status.progress }
    }
    case 'ready':
      if (!installing(state)) notes.push({ tone: 'info', message: `Compass ${status.version} is ready to install.` })
      else notes.push({ tone: 'info', message: `Installing Compass ${status.version}…` })
      return control('Install and restart', 'install', installing(state) ? `Installing Compass ${status.version}` : null)
    case 'available':
      notes.push({ tone: 'info', message: `Compass ${status.version} is available.` })
      return control('Download update', 'install', installing(state) ? 'Opening the release page' : null)
    case 'installing':
      notes.push({ tone: 'info', message: `Installing Compass ${status.version}…` })
      return control('Install and restart', 'install', `Installing Compass ${status.version}`)
  }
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

const NAMED_VIRTUAL_KEYS: Readonly<Record<string, number>> = {
  Up: 38,
  Down: 40,
  Left: 37,
  Right: 39,
  Space: 32,
  Enter: 13,
  Tab: 9,
  Delete: 46,
  Insert: 45,
  Home: 36,
  End: 35,
  PageUp: 33,
  PageDown: 34,
  Backspace: 8,
  Pause: 19,
  PrintScreen: 44,
  NumpadAdd: 107,
  NumpadSubtract: 109,
  NumpadMultiply: 106,
  NumpadDivide: 111,
  NumpadDecimal: 110,
  NumpadEnter: 13,
}

export function virtualKeyOf(name: string): number | null {
  if (/^[A-Z0-9]$/.test(name)) return name.charCodeAt(0)
  const numpad = /^Numpad([0-9])$/.exec(name)
  if (numpad !== null) return 96 + Number(numpad[1])
  const function_key = /^F([0-9]{1,2})$/.exec(name)
  if (function_key !== null) return 111 + Number(function_key[1])
  const punctuation = Object.entries(VIRTUAL_PUNCTUATION).find(([, named]) => named === name)
  if (punctuation !== undefined) return Number(punctuation[0])
  return NAMED_VIRTUAL_KEYS[name] ?? null
}

const WINDOW_KEY_NAMES: ReadonlyMap<number, string> = new Map(
  Object.entries(NAMED_VIRTUAL_KEYS)
    .filter(([name]) => name !== 'NumpadEnter')
    .map(([name, keyCode]) => [keyCode, name]),
)

export function windowKeyName(keyCode: number): string | null {
  if (keyCode >= 112 && keyCode <= 135) return `F${keyCode - 111}`
  if (keyCode >= 96 && keyCode <= 105) return `Numpad${keyCode - 96}`
  return virtualKeyName(keyCode) ?? WINDOW_KEY_NAMES.get(keyCode) ?? null
}

export interface Chord {
  readonly code: string
  readonly keyCode: number
  readonly key: string
  readonly ctrlKey: boolean
  readonly altKey: boolean
  readonly shiftKey: boolean
  readonly metaKey: boolean
  readonly composing?: boolean
  readonly altGraph?: boolean
  readonly types?: string | null
}

export type ChordResult = { kind: 'ignore' } | { kind: 'cancel' } | { kind: 'reset' } | { kind: 'remove' } | { kind: 'hotkey'; hotkey: string }

// Digits and punctuation move between keyboards: the desktop finds them by what they type, so what
// has no name here is passed on as it is, to be refused with its reason.
function typedKeyName(types: string): string {
  if (/^[0-9]$/.test(types)) return types
  return TYPED_KEYS[types] ?? (types === '' ? 'accent' : types)
}

function hotkeyName(chord: Chord): string | null {
  if (chord.code.startsWith('Numpad')) return keyName(chord.code)
  const name = virtualKeyName(chord.keyCode) ?? keyName(chord.code)
  const moves = name === null ? chord.code === 'IntlBackslash' : name in PUNCTUATION || /^[0-9]$/.test(name)
  return moves && typeof chord.types === 'string' ? typedKeyName(chord.types) : name
}

export function readChord(chord: Chord, bare = false, linux = LINUX): ChordResult {
  if (MODIFIERS.includes(chord.key)) return { kind: 'ignore' }
  if (bare && (chord.composing === true || chord.altGraph === true)) return { kind: 'ignore' }
  const modifiers = [
    chord.metaKey && (linux ? 'Super' : 'Win'),
    chord.ctrlKey && 'Ctrl',
    chord.altKey && 'Alt',
    chord.shiftKey && 'Shift',
  ].filter((name): name is string => name !== false)
  if (modifiers.length === 0) {
    if (chord.code === 'Escape') return { kind: 'cancel' }
    if (chord.code === 'Delete' && linux && !bare) return { kind: 'remove' }
    if (chord.code === 'Backspace' || chord.code === 'Delete') return { kind: 'reset' }
    if (!bare) return { kind: 'ignore' }
  }
  const name = bare ? windowKeyName(chord.keyCode) : hotkeyName(chord)
  return name === null ? { kind: 'ignore' } : { kind: 'hotkey', hotkey: [...modifiers, name].join('+') }
}

export interface Release {
  readonly seen: ReadonlySet<string>
  readonly held: ReadonlyMap<string, string>
  readonly modifierReleased: boolean
}

export function startRelease(): Release {
  return { seen: new Set(), held: new Map(), modifierReleased: false }
}

const MODIFIER_FLAGS: ReadonlyArray<{ key: string; held: (chord: Chord) => boolean }> = [
  { key: 'Control', held: (chord) => chord.ctrlKey },
  { key: 'Alt', held: (chord) => chord.altKey },
  { key: 'Shift', held: (chord) => chord.shiftKey },
  { key: 'Meta', held: (chord) => chord.metaKey },
]

function modifierKey(key: string): string | null {
  if (key === 'OS') return 'Meta'
  return MODIFIERS.includes(key) ? key : null
}

export function pressed(release: Release, chord: Chord): Release {
  const modifier = modifierKey(chord.key)
  if (modifier === null) return { ...release, seen: new Set(release.seen).add(chord.code) }
  const held = new Map(release.held).set(chord.code, modifier)
  return { ...release, held, modifierReleased: release.held.size === 0 ? false : release.modifierReleased }
}

export interface Lifted {
  readonly release: Release
  readonly orphan: { readonly hotkey: string; readonly virtualKey: number } | null
}

export function lifted(release: Release, chord: Chord, bare = false): Lifted {
  if (modifierKey(chord.key) !== null) {
    const held = new Map(release.held)
    held.delete(chord.code)
    return { release: { ...release, held, modifierReleased: true }, orphan: null }
  }
  const seen = new Set(release.seen)
  const wasSeen = seen.delete(chord.code)
  const next = { ...release, seen }
  if (wasSeen || release.modifierReleased) return { release: next, orphan: null }
  const heldKeys = new Set(release.held.values())
  if (MODIFIER_FLAGS.some(({ key, held }) => held(chord) && !heldKeys.has(key))) return { release: next, orphan: null }
  const read = readChord(chord, bare)
  if (read.kind !== 'hotkey') return { release: next, orphan: null }
  const name = read.hotkey.split('+').pop() ?? ''
  if (virtualKeyOf(name) !== chord.keyCode) return { release: next, orphan: null }
  return { release: next, orphan: { hotkey: read.hotkey, virtualKey: chord.keyCode } }
}

export function hotkeyParts(hotkey: string, linux = LINUX): string[] {
  return hotkey
    .split('+')
    .map((part) => part.trim())
    .filter((part) => part !== '')
    .map((part) => {
      const lower = part.toLowerCase()
      if (['super', 'win', 'windows', 'meta'].includes(lower)) return linux ? 'Super' : 'Win'
      if (lower === 'control') return 'Ctrl'
      return part[0].toUpperCase() + part.slice(1)
    })
}
