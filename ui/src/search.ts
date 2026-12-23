import type { Answer, Entry, ParseView, ReplyStatus, SearchReply, ServiceProbe, WindowView } from './types'

export interface Shown {
  readonly revision: number
  readonly text: string
  readonly entries: readonly Entry[]
  readonly complete: boolean
  readonly warnings: readonly string[]
  readonly indexing: boolean
}

export interface Failure {
  readonly revision: number
  readonly status: Exclude<ReplyStatus, 'ok' | 'empty'>
  readonly code: string | null
  readonly message: string
  readonly fatal: boolean
}

export type ServiceState = 'unknown' | 'ok' | 'down'

export type HostFailure = { seq: number; status: 'failed'; message: string; severity?: undefined; code?: undefined }

export type Reply = SearchReply | HostFailure

export interface Notice {
  readonly kind: 'error' | 'info'
  readonly message: string
}

export interface SearchState {
  readonly chips: readonly string[]
  readonly text: string
  readonly caret: number | null
  readonly full: string
  readonly key: string
  readonly settled: boolean
  readonly parsing: {
    readonly seq: number
    readonly full: string
    readonly settled: boolean
    readonly reparse: boolean
  } | null
  readonly lastParse: number
  readonly view: ParseView | null
  readonly finish: boolean
  readonly revision: number
  readonly session: number
  readonly visible: boolean
  readonly lastSeq: number
  readonly awaiting: { readonly seq: number; readonly revision: number } | null
  readonly shown: Shown | null
  readonly failure: Failure | null
  readonly service: ServiceState
  readonly fatal: { readonly code: string | null; readonly message: string } | null
  readonly gate: boolean
  readonly lastProbe: number
  readonly probing: number | null
  readonly selected: number
  readonly deferredEnter: { readonly revision: number; readonly session: number } | null
  readonly retryDelay: number
  readonly actionEpoch: number
  readonly actionError: string | null
  readonly dragging: number | null
  readonly swallowingEscape: boolean
  readonly generation: number
  readonly signals: {
    readonly focus: number
    readonly scrollTop: number
    readonly reveal: number
    readonly caret: number
  }
}

export type SearchEvent =
  | { type: 'input'; text: string; caret?: number | null }
  | { type: 'parsed'; seq: number; view: ParseView }
  | { type: 'settle' }
  | { type: 'reply'; reply: Reply }
  | { type: 'retry' }
  | { type: 'shown' }
  | { type: 'hidden' }
  | { type: 'move'; delta: number }
  | { type: 'hover'; index: number }
  | { type: 'click'; index: number }
  | { type: 'drag'; press: number; path: string }
  | { type: 'dragEnded'; press: number }
  | { type: 'enter' }
  | { type: 'openSelected' }
  | { type: 'reveal' }
  | { type: 'copyPath' }
  | { type: 'escape'; repeat?: boolean }
  | { type: 'tab' }
  | { type: 'unchip' }
  | { type: 'removeChip'; index: number }
  | { type: 'actionFailed'; epoch: number; message: string }
  | { type: 'copied'; epoch: number }
  | { type: 'service'; probe: ServiceProbe }
  | { type: 'gate'; session: number }
  | { type: 'retryNow' }
  | { type: 'optionsChanged'; generation: number }
  | { type: 'reparse' }

export type ActionKind = 'open' | 'reveal' | 'copyPath'

export type Effect =
  | { type: 'parse'; text: string; seq: number; settled: boolean }
  | { type: 'search'; text: string; seq: number; settled: boolean }
  | { type: 'probe'; seq: number }
  | { type: 'startGate'; session: number; ms: number }
  | { type: 'setView'; view: WindowView }
  | { type: ActionKind; path: string; epoch: number; query: string | null }
  | { type: 'copyAnswer'; value: string; epoch: number }
  | { type: 'drag'; press: number; path: string; epoch: number; query: string | null }
  | { type: 'dragCancel'; press: number }
  | { type: 'hide' }

export interface Step {
  state: SearchState
  effects: Effect[]
}

export const NO_MATCHES = 'No matches'

export const ALERT_DELAY_MS = 200

export const RETRY_MIN_MS = 1000
export const RETRY_MAX_MS = 30_000
export const SETTLE_MS = 800

export function initialState(): SearchState {
  return {
    chips: [],
    text: '',
    caret: null,
    full: '',
    key: '',
    settled: false,
    parsing: null,
    lastParse: 0,
    view: null,
    finish: false,
    revision: 0,
    session: 0,
    // The page cannot ask whether the window is showing; assuming it is costs nothing.
    visible: true,
    lastSeq: 0,
    awaiting: null,
    shown: null,
    failure: null,
    service: 'unknown',
    fatal: null,
    gate: false,
    lastProbe: 0,
    probing: null,
    selected: -1,
    deferredEnter: null,
    retryDelay: RETRY_MIN_MS,
    actionEpoch: 0,
    actionError: null,
    dragging: null,
    swallowingEscape: false,
    generation: 0,
    signals: { focus: 0, scrollTop: 0, reveal: 0, caret: 0 },
  }
}

export function fullText(chips: readonly string[], text: string): string {
  return chips.length === 0 ? text : `${chips.join(' ')} ${text}`
}

function keyOf(view: ParseView): string {
  switch (view.status) {
    case 'search':
      return `search:${view.key}`
    case 'nothing':
      return ''
    case 'no_match':
      return `no_match:${view.notes.map((note) => note.message).join('\n')}`
    case 'invalid':
      return `invalid:${view.message}`
  }
}

function searches(key: string): boolean {
  return key.startsWith('search:')
}

export function viewOf(
  state: Pick<SearchState, 'service' | 'gate' | 'key' | 'actionError'>,
): Exclude<WindowView, 'settings'> {
  if (state.service === 'down' && state.gate) return 'alert'
  return state.key === '' && state.actionError === null ? 'bar' : 'results'
}

export function rowsAreCurrent(state: SearchState): boolean {
  return (
    state.parsing === null &&
    state.failure === null &&
    state.shown !== null &&
    state.shown.revision === state.revision
  )
}

function errorFailure(state: Pick<SearchState, 'failure' | 'revision'>): Failure | null {
  const failure = state.failure
  return failure !== null && !failure.fatal && failure.revision === state.revision ? failure : null
}

export function isStale(state: Pick<SearchState, 'failure' | 'revision' | 'shown'>): boolean {
  return errorFailure(state) !== null && (state.shown?.entries.length ?? 0) > 0
}

export function listedEntries(state: Pick<SearchState, 'failure' | 'revision' | 'shown'>): readonly Entry[] {
  if (state.shown === null) return []
  if (errorFailure(state) !== null) return isStale(state) ? state.shown.entries : []
  return state.shown.entries
}

export function emptyMessage(state: Pick<SearchState, 'failure' | 'revision' | 'shown'>): string | null {
  const shown = state.shown
  if (shown === null || state.failure !== null || shown.entries.length > 0) return null
  return NO_MATCHES
}

export function notices(state: Pick<SearchState, 'actionError' | 'failure' | 'revision' | 'view'>): Notice[] {
  const rows: Notice[] = []
  if (state.actionError !== null) rows.push({ kind: 'error', message: state.actionError })
  const failure = errorFailure(state)
  if (failure !== null) rows.push({ kind: 'error', message: failure.message })
  for (const note of state.view?.notes ?? []) rows.push({ kind: 'info', message: note.message })
  return rows
}

export function selectedEntry(state: SearchState): Entry | null {
  return state.shown?.entries[state.selected] ?? null
}

function ghostView(state: SearchState): ParseView | null {
  return state.parsing === null ? state.view : null
}

function caretAtEnd(state: SearchState): boolean {
  return state.caret === null || state.caret === state.text.length
}

export function ghost(state: SearchState): string | null {
  const view = ghostView(state)
  if (view === null) return null
  if (view.completion !== null) return caretAtEnd(state) ? view.completion : null
  return view.answer?.ghost ?? null
}

export function shownAnswer(state: SearchState): Answer | null {
  const view = ghostView(state)
  return view === null || view.completion !== null ? null : view.answer
}

function calculation(view: ParseView | null): Answer | null {
  return view !== null && view.status === 'nothing' ? view.answer : null
}

export function wantsRetry(state: SearchState): boolean {
  if (!state.visible || !searches(state.key) || state.awaiting !== null || state.parsing !== null) return false
  const failure = state.failure
  if (failure !== null && failure.revision === state.revision) return failure.status !== 'invalid'
  const shown = state.shown
  return shown !== null && shown.revision === state.revision && !shown.complete
}

const plural = new Intl.PluralRules('en')

export function announcement(state: SearchState): string {
  const answer = shownAnswer(state)
  const said = answer === null ? [] : [`= ${answer.value}`]
  const view = viewOf(state)
  if (view === 'bar') return said.join(' ')
  if (view !== 'results') return ''
  const parts = [...said, ...notices(state).map((notice) => notice.message)]
  const empty = emptyMessage(state)
  const shown = state.shown
  if (empty !== null) parts.push(empty)
  else if (shown !== null && rowsAreCurrent(state)) {
    const count = shown.entries.length
    parts.push(`${count} ${plural.select(count) === 'one' ? 'result' : 'results'}`)
  }
  return parts.join(' ')
}

export function wantsProbe(state: SearchState): boolean {
  return state.visible && state.service === 'down' && !searches(state.key) && state.probing === null
}

export function retryDelay(state: SearchState): number | null {
  if (wantsRetry(state)) return state.retryDelay
  return wantsProbe(state) ? RETRY_MIN_MS : null
}

export function settleDelay(state: SearchState): number | null {
  if (!state.visible || state.settled || state.parsing !== null || state.view === null) return null
  return state.view.flags.some((flag) => flag.draft && flag.problem !== null) ? SETTLE_MS : null
}

export function step(state: SearchState, event: SearchEvent): Step {
  const next = stepIn(state, event)
  const view = viewOf(next.state)
  if (view === viewOf(state)) return next
  return { state: next.state, effects: [...next.effects, { type: 'setView', view }] }
}

function stepIn(state: SearchState, event: SearchEvent): Step {
  switch (event.type) {
    case 'input':
      return input(state, state.chips, event.text, event.caret ?? null)
    case 'parsed':
      return parsed(state, event.seq, event.view)
    case 'settle':
      return settleDelay(state) === null ? just(state) : parse({ ...state, settled: true })
    case 'reply':
      return reply(state, event.reply)
    case 'retry':
      if (wantsRetry(state)) return send(state)
      return wantsProbe(state) ? probe(state) : just(state)
    case 'shown':
      return shown({ ...state, dragging: null })
    case 'hidden':
      return just({ ...state, visible: false, deferredEnter: null, gate: false, dragging: null, actionEpoch: state.actionEpoch + 1 })
    case 'service':
      return serviceAnswer(state, event.probe)
    case 'gate':
      return event.session === state.session && state.visible ? just({ ...state, gate: true }) : just(state)
    case 'retryNow':
      return retryNow(state)
    case 'optionsChanged':
      return optionsChanged(state, event.generation)
    case 'reparse':
      return state.full.trim() === '' ? just(state) : parse(state, true)
    case 'move':
      return move(state, event.delta)
    case 'hover':
      return hover(state, event.index)
    case 'click':
      return click(state, event.index)
    case 'drag':
      return drag(state, event.press, event.path)
    case 'dragEnded':
      return just(state.dragging === event.press ? { ...state, dragging: null } : state)
    case 'enter':
      return enter(state)
    case 'openSelected':
      return actOnSelection(state, 'open')
    case 'reveal':
    case 'copyPath':
      return actOnSelection(state, event.type)
    case 'escape':
      return escape(state, event.repeat === true)
    case 'tab':
      return tab(state)
    case 'unchip':
      return unchip(state)
    case 'removeChip':
      return removeChip(state, event.index)
    case 'actionFailed':
      return event.epoch === state.actionEpoch
        ? just({ ...state, actionError: event.message })
        : just(state)
    case 'copied':
      return event.epoch === state.actionEpoch && state.visible ? { state, effects: [{ type: 'hide' }] } : just(state)
  }
}

function just(state: SearchState): Step {
  return { state, effects: [] }
}

function send(state: SearchState): Step {
  const seq = state.lastSeq + 1
  return {
    state: { ...state, lastSeq: seq, awaiting: { seq, revision: state.revision } },
    effects: [{ type: 'search', text: state.full, seq, settled: state.settled }],
  }
}

function probe(state: SearchState): Step {
  const seq = state.lastProbe + 1
  return { state: { ...state, lastProbe: seq, probing: seq }, effects: [{ type: 'probe', seq }] }
}

function serviceAnswer(state: SearchState, answer: ServiceProbe): Step {
  if (answer.seq !== state.probing) return just(state)
  const next = { ...state, probing: null }
  return just(
    answer.state === 'down'
      ? { ...next, service: 'down', fatal: { code: answer.code, message: answer.message } }
      : { ...next, service: 'ok', fatal: null },
  )
}

function retryNow(state: SearchState): Step {
  if (viewOf(state) !== 'alert' || state.awaiting !== null || state.probing !== null || state.parsing !== null) {
    return just(state)
  }
  const next = { ...state, retryDelay: RETRY_MIN_MS }
  return searches(state.key) ? send(next) : probe(next)
}

function parse(state: SearchState, reparse = false): Step {
  const seq = state.lastParse + 1
  const pending = state.parsing
  const inherited = pending !== null && pending.reparse && pending.full === state.full
  return {
    state: {
      ...state,
      lastParse: seq,
      parsing: { seq, full: state.full, settled: state.settled, reparse: reparse || inherited },
    },
    effects: [{ type: 'parse', text: state.full, seq, settled: state.settled }],
  }
}

function input(state: SearchState, chips: readonly string[], text: string, caret: number | null): Step {
  const full = fullText(chips, text)
  const base: SearchState = { ...state, chips, text, caret }
  if (full === state.full) {
    const same = text === state.text && chips === state.chips && caret === state.caret
    return just(same ? state : base)
  }
  const next: SearchState = {
    ...base,
    full,
    settled: false,
    finish: false,
    actionError: null,
    actionEpoch: state.actionEpoch + 1,
    deferredEnter: null,
  }
  if (full.trim() === '') {
    return replan({ ...next, parsing: null, view: null }, '', null)
  }
  return parse(next)
}

function parsed(state: SearchState, seq: number, view: ParseView): Step {
  const parsing = state.parsing
  if (parsing === null || parsing.seq !== seq) return just(state)
  const redirected = parsing.reparse && (calculation(state.view) === null) !== (calculation(view) === null)
  const deferred = redirected ? null : state.deferredEnter
  let next: SearchState = { ...state, parsing: null, view, deferredEnter: deferred }

  const chipped = chipFlags(next, view, state.finish)
  next = { ...next, finish: false }
  let reparse = false
  if (chipped !== null) {
    next = {
      ...next,
      chips: chipped.chips,
      text: chipped.text,
      caret: chipped.caret,
      full: fullText(chipped.chips, chipped.text),
      signals: { ...next.signals, caret: next.signals.caret + 1 },
    }
    reparse = true
  }

  const planned = replan(next, keyOf(view), view)
  const answer = calculation(view)
  if (answer !== null && deferred !== null) {
    const resolved: SearchState = { ...planned.state, deferredEnter: null }
    const wanted =
      deferred.revision === state.revision && deferred.session === state.session && viewOf(resolved) !== 'alert'
    if (!wanted) return { state: resolved, effects: planned.effects }
    const copy = copyAnswer(resolved, answer.value)
    return { state: copy.state, effects: [...planned.effects, ...copy.effects] }
  }
  if (!reparse) return planned
  const again = parse(planned.state)
  return { state: again.state, effects: [...planned.effects, ...again.effects] }
}

function replan(state: SearchState, key: string, view: ParseView | null): Step {
  if (key === state.key) {
    const deferred = state.deferredEnter
    const selected = selectedEntry(state)
    if (deferred !== null && rowsAreCurrent(state) && deferred.revision === state.revision && deferred.session === state.session && selected) {
      return act(state, 'open', selected.path)
    }
    return just(state)
  }
  const revision = state.revision + 1
  const deferred = state.deferredEnter
  const next: SearchState = {
    ...state,
    key,
    revision,
    deferredEnter: deferred !== null && deferred.revision === state.revision ? { ...deferred, revision } : null,
    retryDelay: RETRY_MIN_MS,
    actionError: null,
    actionEpoch: state.actionEpoch + 1,
    failure: null,
  }
  if (searches(key)) return send(next)
  const settledState: SearchState = { ...next, awaiting: null, deferredEnter: null, selected: -1 }
  if (key === '') return just({ ...settledState, shown: null })
  if (view?.status === 'invalid') {
    const failure: Failure = {
      revision,
      status: 'invalid',
      code: 'query.invalid',
      message: view.message,
      fatal: false,
    }
    return just({ ...settledState, failure })
  }
  const shownNow: Shown = { revision, text: state.full, entries: [], complete: true, warnings: [], indexing: false }
  return just({ ...settledState, shown: shownNow })
}

function chipFlags(
  state: SearchState,
  view: ParseView,
  last: boolean,
): { chips: string[]; text: string; caret: number } | null {
  const offset = state.full.length - state.text.length
  const caret = state.caret ?? state.text.length
  const taken = view.flags.filter(
    (flag) =>
      flag.start >= offset &&
      !flag.draft &&
      flag.problem === null &&
      ((flag.finished && flag.end - offset < caret) || (last && flag.end === state.full.length)),
  )
  if (taken.length === 0) return null
  let text = state.text
  let moved = caret
  // From the end, so earlier offsets stay valid.
  for (const flag of [...taken].reverse()) {
    const start = flag.start - offset
    let end = flag.end - offset
    if (end < text.length && /\s/.test(text[end])) end += 1
    text = text.slice(0, start) + text.slice(end)
    if (moved >= end) moved -= end - start
    else if (moved > start) moved = start
  }
  return { chips: [...state.chips, ...taken.map((flag) => flag.chip)], text, caret: moved }
}

function tab(state: SearchState): Step {
  if (state.parsing !== null) return just({ ...state, finish: true })
  const answer = shownAnswer(state)
  if (answer !== null) {
    const next = input(state, state.chips, answer.value, null)
    return { ...next, state: { ...next.state, signals: { ...next.state.signals, caret: next.state.signals.caret + 1 } } }
  }
  const completion = ghost(state)
  if (completion !== null) {
    const text = state.text + completion
    const next = input(state, state.chips, text, null)
    return {
      state: { ...next.state, finish: true, signals: { ...next.state.signals, caret: next.state.signals.caret + 1 } },
      effects: next.effects,
    }
  }
  const view = state.view
  if (view === null) return just(state)
  const chipped = chipFlags(state, view, true)
  if (chipped !== null) {
    const next = input(state, chipped.chips, chipped.text, chipped.caret)
    return { ...next, state: { ...next.state, signals: { ...next.state.signals, caret: next.state.signals.caret + 1 } } }
  }
  const draft = view.flags.find((flag) => flag.draft && flag.problem !== null && flag.end === state.full.length)
  return draft !== undefined && !state.settled ? parse({ ...state, settled: true }) : just(state)
}

function unchip(state: SearchState): Step {
  if (state.chips.length === 0) return just(state)
  const chip = state.chips[state.chips.length - 1]
  const text = state.text === '' ? chip : `${chip} ${state.text}`
  const next = input(state, state.chips.slice(0, -1), text, chip.length)
  return { ...next, state: { ...next.state, signals: { ...next.state.signals, caret: next.state.signals.caret + 1 } } }
}

function removeChip(state: SearchState, index: number): Step {
  if (index < 0 || index >= state.chips.length) return just(state)
  return input(state, state.chips.filter((_, at) => at !== index), state.text, state.caret)
}

function shown(state: SearchState): Step {
  const next: SearchState = {
    ...state,
    session: state.session + 1,
    visible: true,
    deferredEnter: null,
    retryDelay: RETRY_MIN_MS,
    actionError: null,
    actionEpoch: state.actionEpoch + 1,
    signals: { ...state.signals, focus: state.signals.focus + 1 },
    gate: false,
  }
  const gate: Effect = { type: 'startGate', session: next.session, ms: ALERT_DELAY_MS }
  const ask = searches(next.key) ? (next.parsing === null ? send(next) : just(next)) : probe(next)
  return { state: ask.state, effects: [gate, ...ask.effects] }
}

const OUTDATED_KEY = '\u0000options'

function optionsChanged(state: SearchState, generation: number): Step {
  if (generation <= state.generation) return just(state)
  const next: SearchState = { ...state, generation, awaiting: null }
  if (next.full.trim() === '') return just(next)
  return parse({ ...next, key: next.key === '' ? '' : `${next.key}${OUTDATED_KEY}` })
}

function reply(state: SearchState, message: Reply): Step {
  const awaiting = state.awaiting
  if (awaiting === null || message.seq !== awaiting.seq) return just(state)
  if ('generation' in message && message.generation !== undefined && message.generation < state.generation) {
    return state.parsing === null ? send(state) : just({ ...state, awaiting: null })
  }
  const revision = awaiting.revision
  const deferredEnter = state.parsing === null ? null : state.deferredEnter

  if (message.status === 'empty') {
    return just({ ...state, awaiting: null, deferredEnter, selected: -1, failure: null, shown: null })
  }
  if (message.status !== 'ok') {
    const fatal = isFatal(message)
    const failed: SearchState = {
      ...state,
      awaiting: null,
      deferredEnter,
      selected: -1,
      retryDelay: RETRY_MIN_MS,
      failure: { revision, status: message.status, code: message.code ?? null, message: message.message, fatal },
    }
    if (fatal) return just({ ...failed, service: 'down', fatal: { code: message.code ?? null, message: message.message } })
    return just(message.status === 'failed' ? { ...failed, service: 'ok', fatal: null } : failed)
  }

  const previous = state.shown
  const entries = previous === null ? message.entries : reuseEntries(previous.entries, message.entries)
  const first = entries.length > 0 ? 0 : -1
  const refresh = previous !== null && previous.revision === revision && previous.entries.length > 0

  let selected = first
  let signals = state.signals
  let carried = deferredEnter
  if (refresh) {
    const path = previous.entries[state.selected]?.path
    const moved = path === undefined ? -1 : entries.findIndex((entry) => entry.path === path)
    if (moved >= 0) selected = moved
    else if (path !== undefined && state.parsing?.reparse === true) carried = null
  } else {
    signals = { ...signals, scrollTop: signals.scrollTop + 1 }
  }

  const warnings =
    previous !== null && sameStrings(previous.warnings, message.warnings) ? previous.warnings : message.warnings
  const indexing = message.indexing === true
  const unchanged =
    previous !== null &&
    previous.revision === revision &&
    state.failure === null &&
    !previous.indexing &&
    previous.complete === message.complete &&
    (entries === previous.entries || (entries.length === 0 && previous.entries.length === 0)) &&
    warnings === previous.warnings
  const retryDelay =
    !message.complete && !indexing && unchanged ? Math.min(RETRY_MAX_MS, state.retryDelay * 2) : RETRY_MIN_MS
  const next: SearchState = {
    ...state,
    awaiting: null,
    deferredEnter: carried,
    selected,
    signals,
    retryDelay,
    failure: null,
    service: 'ok',
    fatal: null,
    shown: { revision, text: state.full, entries, complete: message.complete, warnings, indexing },
  }

  const deferred = state.parsing === null ? state.deferredEnter : null
  const top = entries[0]
  if (deferred !== null && deferred.revision === revision && deferred.session === state.session && top) {
    return act(next, 'open', top.path)
  }
  return just(next)
}

function isFatal(message: Exclude<Reply, { status: 'ok' | 'empty' }>): boolean {
  return message.severity === 'fatal'
}

function move(state: SearchState, delta: number): Step {
  if (viewOf(state) === 'alert') return just(state)
  const base = state.deferredEnter === null ? state : { ...state, deferredEnter: null }
  const count = listedEntries(state).length
  if (count === 0) return just(base)
  const selected = Math.min(count - 1, Math.max(0, state.selected + delta))
  return just({
    ...base,
    selected,
    signals: { ...base.signals, reveal: base.signals.reveal + 1 },
  })
}

function hover(state: SearchState, index: number): Step {
  const count = listedEntries(state).length
  if (viewOf(state) === 'alert' || index < 0 || index >= count || index === state.selected) return just(state)
  return just({ ...state, selected: index, deferredEnter: null })
}

function click(state: SearchState, index: number): Step {
  const entry = listedEntries(state)[index]
  if (viewOf(state) === 'alert' || !entry) return just(state)
  return act({ ...state, selected: index }, 'open', entry.path)
}

export function canDrag(entry: Entry): boolean {
  return entry.app !== true && entry.setting === undefined
}

// By path: the rows may have changed since the press.
function drag(state: SearchState, press: number, path: string): Step {
  const index = listedEntries(state).findIndex((entry) => entry.path === path)
  const entry = listedEntries(state)[index]
  if (viewOf(state) === 'alert' || entry === undefined || !canDrag(entry)) return just(state)
  const epoch = state.actionEpoch + 1
  return {
    state: { ...state, selected: index, actionEpoch: epoch, actionError: null, deferredEnter: null, dragging: press },
    effects: [{ type: 'drag', press, path, epoch, query: state.shown?.text ?? null }],
  }
}

function enter(state: SearchState): Step {
  if (viewOf(state) === 'alert') return retryNow(state)
  const answer = state.parsing === null ? calculation(state.view) : null
  if (answer !== null) return copyAnswer(state, answer.value)
  if (rowsAreCurrent(state) || (state.parsing === null && isStale(state))) {
    const entry = selectedEntry(state)
    return entry ? act(state, 'open', entry.path) : just(state)
  }
  const pending =
    state.parsing !== null || (state.awaiting !== null && state.awaiting.revision === state.revision)
  if (pending) {
    return just({ ...state, deferredEnter: { revision: state.revision, session: state.session } })
  }
  return just(state)
}

export function actionTarget(state: SearchState): Entry | null {
  const ready = viewOf(state) !== 'alert' && (rowsAreCurrent(state) || (state.parsing === null && isStale(state)))
  return ready ? selectedEntry(state) : null
}

function actOnSelection(state: SearchState, kind: ActionKind): Step {
  const entry = actionTarget(state)
  return entry ? act(state, kind, entry.path) : just(state)
}

function act(state: SearchState, kind: ActionKind, path: string): Step {
  const epoch = state.actionEpoch + 1
  return {
    state: { ...state, actionEpoch: epoch, actionError: null, deferredEnter: null },
    effects: [{ type: kind, path, epoch, query: state.shown?.text ?? null }],
  }
}

function copyAnswer(state: SearchState, value: string): Step {
  const epoch = state.actionEpoch + 1
  return {
    state: { ...state, actionEpoch: epoch, actionError: null, deferredEnter: null },
    effects: [{ type: 'copyAnswer', value, epoch }],
  }
}

// The key that cancels a drag reaches the page too: it must do nothing else,
// nor may its repeats.
function escape(state: SearchState, repeat: boolean): Step {
  if (repeat && state.swallowingEscape) return just(state)
  if (state.dragging !== null) {
    return {
      state: { ...state, dragging: null, swallowingEscape: true },
      effects: [{ type: 'dragCancel', press: state.dragging }],
    }
  }
  const base = { ...state, deferredEnter: null, swallowingEscape: false }
  if (base.text !== '' || base.chips.length > 0) return input(base, [], '', null)
  return { state: base, effects: [{ type: 'hide' }] }
}

function reuseEntries(old: readonly Entry[], fresh: readonly Entry[]): readonly Entry[] {
  if (old.length === 0) return fresh
  const known = new Map<string, Entry>()
  for (const entry of old) known.set(entry.path, entry)
  let same = old.length === fresh.length
  const merged = fresh.map((entry, index) => {
    const before = known.get(entry.path)
    const kept = before !== undefined && sameEntry(before, entry) ? before : entry
    if (kept !== old[index]) same = false
    return kept
  })
  return same ? old : merged
}

function sameEntry(a: Entry, b: Entry): boolean {
  return (
    a.path === b.path &&
    a.name === b.name &&
    a.is_dir === b.is_dir &&
    a.attributes === b.attributes &&
    a.modified === b.modified
  )
}

function sameStrings(a: readonly string[], b: readonly string[]): boolean {
  return a.length === b.length && a.every((value, index) => value === b[index])
}
