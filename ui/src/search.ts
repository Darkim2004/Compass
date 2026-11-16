// The search window's state machine: a pure function from (state, event) to
// (state, effects). It imports nothing at run time, so `scripts/check-search.ts`
// drives it under plain Node; `store.ts` runs the effects.
//
// Terms:
// - query: the trimmed input text;
// - revision: a counter raised every time the query changes;
// - seq: the number of one `search` call; only the latest one is awaited;
// - session: a counter raised every time the window is shown.

import type { Entry, ReplyStatus, SearchReply } from './types'

/** What the results area displays, with the query revision it answers. */
export interface Shown {
  readonly revision: number
  readonly status: ReplyStatus
  readonly entries: readonly Entry[]
  /** The single muted row shown when there are no entries. */
  readonly message: string | null
  readonly complete: boolean
  readonly warnings: readonly string[]
  /** The answer may soon change on its own (see `SearchReply`). */
  readonly indexing: boolean
}

export interface SearchState {
  /** The input's text as typed. */
  readonly text: string
  readonly query: string
  readonly revision: number
  readonly session: number
  /** Between `compass://shown` and `compass://hidden`. */
  readonly visible: boolean
  readonly lastSeq: number
  /** The latest request while its reply is outstanding. */
  readonly awaiting: { readonly seq: number; readonly revision: number } | null
  /** Stays as it is while a newer query is pending, so the rows do not flicker. */
  readonly shown: Shown | null
  /** Index into `shown.entries`, or -1. */
  readonly selected: number
  readonly deferredEnter: { readonly revision: number; readonly session: number } | null
  /** How long to wait before the next retry, in ms (see `retryDelay`). */
  readonly retryDelay: number
  /** Raised by everything that makes a running action's failure stale. */
  readonly actionEpoch: number
  readonly actionError: string | null
  /** Counters the view watches: each increase asks for the thing once. */
  readonly signals: {
    /** Focus the input and select its text. */
    readonly focus: number
    /** Scroll the list to the top. */
    readonly scrollTop: number
    /** Scroll the selected row into view. */
    readonly reveal: number
  }
}

export type SearchEvent =
  | { type: 'input'; text: string }
  | { type: 'reply'; reply: SearchReply }
  /** The retry timer fired. */
  | { type: 'retry' }
  | { type: 'shown' }
  | { type: 'hidden' }
  /** Arrows and PgUp/PgDn: move the selection by `delta` rows. */
  | { type: 'move'; delta: number }
  /** The mouse moved over a row. */
  | { type: 'hover'; index: number }
  | { type: 'click'; index: number }
  | { type: 'enter' }
  | { type: 'reveal' }
  | { type: 'copyPath' }
  | { type: 'escape' }
  | { type: 'actionFailed'; epoch: number; message: string }

export type ActionKind = 'open' | 'reveal' | 'copyPath'

export type Effect =
  | { type: 'search'; text: string; seq: number }
  | { type: 'setExpanded'; expanded: boolean }
  | { type: ActionKind; path: string; epoch: number }
  | { type: 'hide' }

export interface Step {
  state: SearchState
  effects: Effect[]
}

export const NO_MATCHES = 'No matches'
export const NOT_RUNNING = 'The Compass service is not running'
export const NOT_RESPONDING = 'The Compass service is not responding'
/** Shown in the footer for an incomplete reply that carries no warning. */
export const INCOMPLETE = 'Results may be incomplete'

/** The retry's pace while the answer is expected to change. */
export const RETRY_MIN_MS = 1000
/** The slowest retry, reached while a lasting warning changes nothing. */
export const RETRY_MAX_MS = 30_000

export function initialState(): SearchState {
  return {
    text: '',
    query: '',
    revision: 0,
    session: 0,
    // The page cannot ask whether the window is showing. Assuming it is costs
    // nothing: retries need a query, and a query needs a visible window.
    visible: true,
    lastSeq: 0,
    awaiting: null,
    shown: null,
    selected: -1,
    deferredEnter: null,
    retryDelay: RETRY_MIN_MS,
    actionEpoch: 0,
    actionError: null,
    signals: { focus: 0, scrollTop: 0, reveal: 0 },
  }
}

export function isExpanded(state: SearchState): boolean {
  return state.query !== ''
}

/** Whether the rows shown answer the query as it is now. */
export function rowsAreCurrent(state: SearchState): boolean {
  return state.shown !== null && state.shown.revision === state.revision
}

export function selectedEntry(state: SearchState): Entry | null {
  return state.shown?.entries[state.selected] ?? null
}

/**
 * Whether the same query should be sent again (after `retryDelay`): the
 * window is visible, nothing is outstanding, and the current revision's reply
 * was incomplete or the service could not be reached.
 */
export function wantsRetry(state: SearchState): boolean {
  const shown = state.shown
  if (!state.visible || state.query === '' || state.awaiting !== null) return false
  if (shown === null || shown.revision !== state.revision) return false
  switch (shown.status) {
    case 'ok':
      return !shown.complete
    case 'not_running':
    case 'not_responding':
    case 'failed':
      return true
    case 'invalid':
    case 'empty':
      return false
  }
}

/**
 * The wait before the next retry in ms, or null when none is wanted (issue
 * #5). One second while the answer is expected to change: the service is
 * indexing or cannot be reached. An incomplete reply with nothing under way
 * has a lasting gap (a folder the service may not read): each refresh that
 * answers exactly as before doubles the wait, up to `RETRY_MAX_MS`, and any
 * change, a query change or showing the window starts over from one second.
 */
export function retryDelay(state: SearchState): number | null {
  return wantsRetry(state) ? state.retryDelay : null
}

/** The footer's warning for the reply shown, when that reply is incomplete. */
export function footerWarning({ shown }: Pick<SearchState, 'shown'>): { first: string; all: readonly string[] } | null {
  if (shown === null || shown.status !== 'ok' || shown.complete) return null
  return { first: shown.warnings[0] ?? INCOMPLETE, all: shown.warnings }
}

export function step(state: SearchState, event: SearchEvent): Step {
  switch (event.type) {
    case 'input':
      return input(state, event.text)
    case 'reply':
      return reply(state, event.reply)
    case 'retry':
      return wantsRetry(state) ? send(state) : just(state)
    case 'shown':
      return shown(state)
    case 'hidden':
      return just({ ...state, visible: false, deferredEnter: null })
    case 'move':
      return move(state, event.delta)
    case 'hover':
      return hover(state, event.index)
    case 'click':
      return click(state, event.index)
    case 'enter':
      return enter(state)
    case 'reveal':
    case 'copyPath':
      return actOnSelection(state, event.type)
    case 'escape':
      return escape(state)
    case 'actionFailed':
      return event.epoch === state.actionEpoch
        ? just({ ...state, actionError: event.message })
        : just(state)
  }
}

function just(state: SearchState): Step {
  return { state, effects: [] }
}

/** Sends the current query again under a new seq; the revision stays. */
function send(state: SearchState): Step {
  const seq = state.lastSeq + 1
  return {
    state: { ...state, lastSeq: seq, awaiting: { seq, revision: state.revision } },
    effects: [{ type: 'search', text: state.query, seq }],
  }
}

function input(state: SearchState, text: string): Step {
  const query = text.trim()
  if (query === state.query) {
    // Only white space around the query changed: the same search.
    return text === state.text ? just(state) : just({ ...state, text })
  }
  const next: SearchState = {
    ...state,
    text,
    query,
    revision: state.revision + 1,
    deferredEnter: null,
    retryDelay: RETRY_MIN_MS,
    actionError: null,
    actionEpoch: state.actionEpoch + 1,
  }
  const resize: Effect[] =
    (query === '') === (state.query === '') ? [] : [{ type: 'setExpanded', expanded: query !== '' }]
  if (query === '') {
    // Nothing is sent, and the request still out is no longer awaited, so its
    // reply cannot bring rows back.
    return { state: { ...next, awaiting: null, shown: null, selected: -1 }, effects: resize }
  }
  const sent = send(next)
  return { state: sent.state, effects: [...sent.effects, ...resize] }
}

function shown(state: SearchState): Step {
  const next: SearchState = {
    ...state,
    session: state.session + 1,
    visible: true,
    deferredEnter: null,
    // The rerun below is the first fast refresh; an unchanged answer to it
    // backs off again from there.
    retryDelay: RETRY_MIN_MS,
    actionError: null,
    actionEpoch: state.actionEpoch + 1,
    signals: { ...state.signals, focus: state.signals.focus + 1 },
  }
  return next.query === '' ? just(next) : send(next)
}

function reply(state: SearchState, message: SearchReply): Step {
  const awaiting = state.awaiting
  if (awaiting === null || message.seq !== awaiting.seq) return just(state)
  // `awaiting` is replaced on every query change, so this is the current revision.
  const revision = awaiting.revision

  if (message.status !== 'ok') {
    // A failed request opens nothing: the deferred Enter goes with it.
    return just({
      ...state,
      awaiting: null,
      deferredEnter: null,
      selected: -1,
      // An unreachable service keeps the short retry: its recovery is what
      // the user is waiting for.
      retryDelay: RETRY_MIN_MS,
      shown: {
        revision,
        status: message.status,
        entries: [],
        message: statusMessage(message),
        complete: true,
        warnings: [],
        indexing: false,
      },
    })
  }

  const previous = state.shown
  const entries = previous === null ? message.entries : reuseEntries(previous.entries, message.entries)
  const first = entries.length > 0 ? 0 : -1
  // A refresh answers the revision whose rows are already shown (the rerun on
  // show, or a retry): the selection follows its entry and the scroll stays.
  const refresh = previous !== null && previous.revision === revision && previous.entries.length > 0

  let selected = first
  let signals = state.signals
  if (refresh) {
    const path = previous.entries[state.selected]?.path
    const moved = path === undefined ? -1 : entries.findIndex((entry) => entry.path === path)
    if (moved >= 0) selected = moved
  } else {
    signals = { ...signals, scrollTop: signals.scrollTop + 1 }
  }

  const warnings =
    previous !== null && sameStrings(previous.warnings, message.warnings) ? previous.warnings : message.warnings
  const indexing = message.indexing === true
  // A refresh that answers exactly as the reply before it, with nothing under
  // way: a lasting gap, so the next retry waits twice as long (issue #5).
  const unchanged =
    previous !== null &&
    previous.revision === revision &&
    previous.status === 'ok' &&
    !previous.indexing &&
    previous.complete === message.complete &&
    (entries === previous.entries || (entries.length === 0 && previous.entries.length === 0)) &&
    warnings === previous.warnings
  const retryDelay =
    !message.complete && !indexing && unchanged ? Math.min(RETRY_MAX_MS, state.retryDelay * 2) : RETRY_MIN_MS
  const next: SearchState = {
    ...state,
    awaiting: null,
    deferredEnter: null,
    selected,
    signals,
    retryDelay,
    shown: {
      revision,
      status: 'ok',
      entries,
      message: entries.length > 0 ? null : NO_MATCHES,
      complete: message.complete,
      warnings,
      indexing,
    },
  }

  const deferred = state.deferredEnter
  const top = entries[0]
  if (deferred !== null && deferred.revision === revision && deferred.session === state.session && top) {
    return act(next, 'open', top.path)
  }
  return just(next)
}

function statusMessage(message: Exclude<SearchReply, { status: 'ok' }>): string | null {
  switch (message.status) {
    case 'empty':
      return null
    case 'not_running':
      return NOT_RUNNING
    case 'not_responding':
      return NOT_RESPONDING
    case 'invalid':
    case 'failed':
      return message.message
  }
}

function move(state: SearchState, delta: number): Step {
  // Pressing a selection key means the user is choosing a row themselves,
  // even when the selection has nowhere to go.
  const base = state.deferredEnter === null ? state : { ...state, deferredEnter: null }
  const count = state.shown?.entries.length ?? 0
  if (count === 0) return just(base)
  const selected = Math.min(count - 1, Math.max(0, state.selected + delta))
  return just({
    ...base,
    selected,
    signals: { ...base.signals, reveal: base.signals.reveal + 1 },
  })
}

function hover(state: SearchState, index: number): Step {
  const count = state.shown?.entries.length ?? 0
  if (index < 0 || index >= count || index === state.selected) return just(state)
  return just({ ...state, selected: index, deferredEnter: null })
}

function click(state: SearchState, index: number): Step {
  // Old rows included: you clicked what you saw.
  const entry = state.shown?.entries[index]
  if (!entry) return just(state)
  return act({ ...state, selected: index }, 'open', entry.path)
}

function enter(state: SearchState): Step {
  if (rowsAreCurrent(state)) {
    const entry = selectedEntry(state)
    return entry ? act(state, 'open', entry.path) : just(state)
  }
  if (state.awaiting !== null && state.awaiting.revision === state.revision) {
    return just({ ...state, deferredEnter: { revision: state.revision, session: state.session } })
  }
  return just(state)
}

function actOnSelection(state: SearchState, kind: ActionKind): Step {
  const entry = rowsAreCurrent(state) ? selectedEntry(state) : null
  return entry ? act(state, kind, entry.path) : just(state)
}

function act(state: SearchState, kind: ActionKind, path: string): Step {
  const epoch = state.actionEpoch + 1
  return {
    state: { ...state, actionEpoch: epoch, actionError: null, deferredEnter: null },
    effects: [{ type: kind, path, epoch }],
  }
}

function escape(state: SearchState): Step {
  const base = state.deferredEnter === null ? state : { ...state, deferredEnter: null }
  if (base.text !== '') return input(base, '')
  return { state: base, effects: [{ type: 'hide' }] }
}

/**
 * Keeps the objects of entries that did not change, so that a reply equal to
 * the rows shown (the usual retry) re-renders nothing.
 */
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
