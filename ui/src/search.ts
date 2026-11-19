// The search window's state machine: a pure function from (state, event) to
// (state, effects). It imports nothing at run time, so `scripts/check-search.ts`
// drives it under plain Node; `store.ts` runs the effects.
//
// Terms:
// - chips: finished flags, drawn apart from the input (issue #61);
// - full text: the chips and the input's text, joined by spaces; it is what
//   Rust parses (`parse`, issue #60) and searches;
// - key: what the parse of the full text plans, as a string: the request for
//   a search, or the invalid value, or nothing. Texts that plan the same (a
//   draft flag added, white space changed) have the same key;
// - revision: a counter raised every time the key changes;
// - seq: the number of one `search` call; only the latest one is awaited;
// - session: a counter raised every time the window is shown.

import type { Entry, ParseView, ReplyStatus, SearchReply } from './types'

/** What the results area displays, with the revision it answers. */
export interface Shown {
  readonly revision: number
  /** The full text it answers, for the history of used values (issue #63). */
  readonly text: string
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
  /** The finished flags, in the order they were typed. */
  readonly chips: readonly string[]
  /** The input's text as typed. */
  readonly text: string
  /** The caret in the input at the last change; null means its end. */
  readonly caret: number | null
  /** The chips and the input, as parsed: see `fullText`. */
  readonly full: string
  /** What `full` plans (see the terms above); '' is nothing. */
  readonly key: string
  /** `full` was parsed as settled: the user paused on a draft. */
  readonly settled: boolean
  /** The outstanding parse, or null when `view` answers `full`. */
  readonly parsing: { readonly seq: number; readonly full: string; readonly settled: boolean } | null
  readonly lastParse: number
  /** The latest parse of `full`. */
  readonly view: ParseView | null
  /** Tab asked to make the flag at the end a chip once the parse answers. */
  readonly finish: boolean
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
    /** Put the input's caret at `caret` (its text was changed under it). */
    readonly caret: number
  }
}

export type SearchEvent =
  /** The input changed; `caret` is where its caret is, if known. */
  | { type: 'input'; text: string; caret?: number | null }
  | { type: 'parsed'; seq: number; view: ParseView }
  /** The pause after a draft passed: show what is wrong with it. */
  | { type: 'settle' }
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
  /** Tab: accept the completion, or make the flag being typed a chip. */
  | { type: 'tab' }
  /** Backspace at the start of the input: the last chip becomes text again. */
  | { type: 'unchip' }
  /** A chip's ×. */
  | { type: 'removeChip'; index: number }
  | { type: 'actionFailed'; epoch: number; message: string }

export type ActionKind = 'open' | 'reveal' | 'copyPath'

export type Effect =
  | { type: 'parse'; text: string; seq: number; settled: boolean }
  | { type: 'search'; text: string; seq: number; settled: boolean }
  | { type: 'setExpanded'; expanded: boolean }
  /** `query`: the full text of the search the path came from. */
  | { type: ActionKind; path: string; epoch: number; query: string | null }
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
/** How long a draft flag may stay unfinished before its problem shows (issue #61). */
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
    signals: { focus: 0, scrollTop: 0, reveal: 0, caret: 0 },
  }
}

/** The chips and the input's text, as one text to parse. */
export function fullText(chips: readonly string[], text: string): string {
  return chips.length === 0 ? text : `${chips.join(' ')} ${text}`
}

/** The key of a parse (see the terms above). */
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

export function isExpanded(state: SearchState): boolean {
  return state.key !== ''
}

/** Whether the rows shown answer the text as it is now. */
export function rowsAreCurrent(state: SearchState): boolean {
  return state.parsing === null && state.shown !== null && state.shown.revision === state.revision
}

export function selectedEntry(state: SearchState): Entry | null {
  return state.shown?.entries[state.selected] ?? null
}

/** The ghost text after the input's caret, when it is at the end. */
export function ghost(state: SearchState): string | null {
  if (state.parsing !== null || state.view === null) return null
  if (state.caret !== null && state.caret !== state.text.length) return null
  return state.view.completion
}

/**
 * Whether the same search should be sent again (after `retryDelay`): the
 * window is visible, nothing is outstanding, and the current revision's reply
 * was incomplete or the service could not be reached.
 */
export function wantsRetry(state: SearchState): boolean {
  const shown = state.shown
  if (!state.visible || !searches(state.key) || state.awaiting !== null || state.parsing !== null) return false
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

/**
 * The wait before the text counts as settled, or null: a draft flag with a
 * problem is left as it is, so after `SETTLE_MS` its problem shows (issue #61).
 */
export function settleDelay(state: SearchState): number | null {
  if (!state.visible || state.settled || state.parsing !== null || state.view === null) return null
  return state.view.flags.some((flag) => flag.draft && flag.problem !== null) ? SETTLE_MS : null
}

/** The footer's warning for the reply shown, when that reply is incomplete. */
export function footerWarning({ shown }: Pick<SearchState, 'shown'>): { first: string; all: readonly string[] } | null {
  if (shown === null || shown.status !== 'ok' || shown.complete) return null
  return { first: shown.warnings[0] ?? INCOMPLETE, all: shown.warnings }
}

/**
 * The footer's note about the text (a repeated flag, types a category left
 * out), while rows are shown; with no rows the note is the muted row.
 */
export function footerNote(
  state: Pick<SearchState, 'shown' | 'view' | 'parsing'>,
): { first: string; all: readonly string[] } | null {
  const notes = state.view?.notes ?? []
  if (notes.length === 0 || state.parsing !== null || !state.shown?.entries.length) return null
  const all = notes.map((note) => note.message)
  return { first: all[0], all }
}

export function step(state: SearchState, event: SearchEvent): Step {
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
  }
}

function just(state: SearchState): Step {
  return { state, effects: [] }
}

/** Sends the current text again under a new seq; the revision stays. */
function send(state: SearchState): Step {
  const seq = state.lastSeq + 1
  return {
    state: { ...state, lastSeq: seq, awaiting: { seq, revision: state.revision } },
    effects: [{ type: 'search', text: state.full, seq, settled: state.settled }],
  }
}

/** Asks Rust to parse the full text as it is now. */
function parse(state: SearchState): Step {
  const seq = state.lastParse + 1
  return {
    state: { ...state, lastParse: seq, parsing: { seq, full: state.full, settled: state.settled } },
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
  // An Enter deferred for the text before is dropped; one pressed while this
  // parse is out waits for it (`replan`).
  const next: SearchState = { ...base, full, settled: false, finish: false, actionError: null, deferredEnter: null }
  if (full.trim() === '') {
    // Nothing to parse or send; the request still out is no longer awaited,
    // so its reply cannot bring rows back.
    return replan({ ...next, parsing: null, view: null }, '', null)
  }
  return parse(next)
}

function parsed(state: SearchState, seq: number, view: ParseView): Step {
  const parsing = state.parsing
  if (parsing === null || parsing.seq !== seq) return just(state)
  let next: SearchState = { ...state, parsing: null, view }

  // Finished flags in the input become chips (issue #61).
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
    // The spans no longer fit the text; the plan is the same.
    reparse = true
  }

  const planned = replan(next, keyOf(view), view)
  if (!reparse) return planned
  const again = parse(planned.state)
  return { state: again.state, effects: [...planned.effects, ...again.effects] }
}

/**
 * Takes the plan `key` into effect. The same key keeps everything as it is:
 * the rows still answer the text. A new one is a new revision.
 */
function replan(state: SearchState, key: string, view: ParseView | null): Step {
  if (key === state.key) {
    // A deferred Enter waited only for the parse.
    const deferred = state.deferredEnter
    const top = state.shown?.entries[0]
    if (deferred !== null && rowsAreCurrent(state) && deferred.revision === state.revision && deferred.session === state.session && top) {
      return act(state, 'open', top.path)
    }
    return just(state)
  }
  const revision = state.revision + 1
  const deferred = state.deferredEnter
  const next: SearchState = {
    ...state,
    key,
    revision,
    // An Enter pressed before the parse answered waits for the new rows.
    deferredEnter: deferred !== null && deferred.revision === state.revision ? { ...deferred, revision } : null,
    retryDelay: RETRY_MIN_MS,
    actionError: null,
    actionEpoch: state.actionEpoch + 1,
  }
  const resize: Effect[] =
    (key === '') === (state.key === '') ? [] : [{ type: 'setExpanded', expanded: key !== '' }]
  if (searches(key)) {
    const sent = send(next)
    return { state: sent.state, effects: [...sent.effects, ...resize] }
  }
  // Nothing is sent: the request still out is no longer awaited.
  const settledState: SearchState = { ...next, awaiting: null, deferredEnter: null, selected: -1 }
  if (key === '') return { state: { ...settledState, shown: null }, effects: resize }
  const invalid = view?.status === 'invalid'
  const shownNow: Shown = {
    revision,
    text: state.full,
    status: invalid ? 'invalid' : 'ok',
    entries: [],
    message: view?.status === 'invalid' ? view.message : (view?.notes[0]?.message ?? NO_MATCHES),
    complete: true,
    warnings: [],
    indexing: false,
  }
  return { state: { ...settledState, shown: shownNow }, effects: resize }
}

/**
 * The input with its finished flags made chips, or null when none is. A flag
 * is finished once white space typed after it lies before the caret, so the
 * one being typed or edited stays text; with `last` (Tab) the flag ending the
 * text is taken too. Drafts and invalid values stay text.
 */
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
  // A draft at the end: show what is wrong with it now.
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
    // The rerun below is the first fast refresh; an unchanged answer to it
    // backs off again from there.
    retryDelay: RETRY_MIN_MS,
    actionError: null,
    actionEpoch: state.actionEpoch + 1,
    signals: { ...state.signals, focus: state.signals.focus + 1 },
  }
  return searches(next.key) && next.parsing === null ? send(next) : just(next)
}

function reply(state: SearchState, message: SearchReply): Step {
  const awaiting = state.awaiting
  if (awaiting === null || message.seq !== awaiting.seq) return just(state)
  // `awaiting` is replaced on every key change, so this is the current revision.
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
        text: state.full,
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
      text: state.full,
      status: 'ok',
      entries,
      message: entries.length > 0 ? null : (state.view?.notes[0]?.message ?? NO_MATCHES),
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
  // The parse or the search of the text as typed is still out: open its top
  // row when it arrives.
  const pending =
    state.parsing !== null || (state.awaiting !== null && state.awaiting.revision === state.revision)
  if (pending) {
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
    effects: [{ type: kind, path, epoch, query: state.shown?.text ?? null }],
  }
}

function escape(state: SearchState): Step {
  const base = state.deferredEnter === null ? state : { ...state, deferredEnter: null }
  if (base.text !== '' || base.chips.length > 0) return input(base, [], '', null)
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
