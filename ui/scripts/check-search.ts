// Checks for the search window's state machine (src/search.ts) and the row
// path helpers. Run from ui/:  node scripts/check-search.ts
import assert from 'node:assert/strict'
import {
  ALERT_DELAY_MS,
  announcement,
  emptyMessage,
  ghost,
  initialState,
  isStale,
  listedEntries,
  NO_MATCHES,
  notices,
  RETRY_MAX_MS,
  RETRY_MIN_MS,
  retryDelay,
  rowsAreCurrent,
  selectedEntry,
  SETTLE_MS,
  settleDelay,
  step,
  viewOf,
  wantsProbe,
  wantsRetry,
  type Effect,
  type SearchEvent,
  type SearchState,
} from '../src/search.ts'
import type { Entry, FlagView, ParseView, SearchReply } from '../src/types.ts'
import { parentPath, splitForEllipsis } from '../src/paths.ts'

const entry = (path: string, attributes = 0): Entry => ({
  path,
  name: path.slice(path.lastIndexOf('\\') + 1),
  is_dir: false,
  attributes,
  modified: null,
})

type Body = SearchReply extends infer R ? (R extends unknown ? Omit<R, 'seq'> : never) : never

/** How Rust parses text without flags: one search per trimmed text. */
function plainParse(full: string): ParseView {
  const key = full.trim()
  return key === ''
    ? { status: 'nothing', flags: [], notes: [], completion: null }
    : { status: 'search', key, flags: [], notes: [], completion: null }
}

/** A flag of a parse, by its text inside `full`. */
function flagIn(full: string, flag: string, options: Partial<FlagView> = {}): FlagView {
  const start = full.indexOf(flag)
  assert.ok(start >= 0, `${flag} is in ${full}`)
  const end = start + flag.length
  return {
    start,
    end,
    chip: flag,
    finished: end < full.length && /\s/.test(full[end]),
    draft: false,
    problem: null,
    ...options,
  }
}

/** Drives the pure module the way the store does, recording the effects. */
class Driver {
  state: SearchState = initialState()
  effects: Effect[] = []

  send(event: SearchEvent): Effect[] {
    const next = step(this.state, event)
    this.state = next.state
    this.effects.push(...next.effects)
    return next.effects
  }

  /**
   * Types `text` and answers the parse it asks for, with `answer` or else as
   * Rust parses plain text (no flags): the effects of both, parses left out.
   */
  type(text: string, answer?: (full: string) => ParseView, caret: number | null = null): Effect[] {
    return this.parsed(this.send({ type: 'input', text, caret }), answer)
  }

  /** Answers the parses among `effects` (and those that follow) with `answer`. */
  parsed(effects: Effect[], answer: (full: string) => ParseView = plainParse): Effect[] {
    const out: Effect[] = []
    let pending = effects
    while (pending.length > 0) {
      const next: Effect[] = []
      for (const effect of pending) {
        if (effect.type === 'parse') next.push(...this.send({ type: 'parsed', seq: effect.seq, view: answer(effect.text) }))
        else out.push(effect)
      }
      pending = next
    }
    return out
  }

  /** The seq of the latest search sent. */
  get seq(): number {
    const searches = this.effects.filter((e) => e.type === 'search')
    const last = searches[searches.length - 1]
    assert.ok(last !== undefined && last.type === 'search', 'a search was sent')
    return last.seq
  }

  reply(seq: number, body: Body): Effect[] {
    return this.send({ type: 'reply', reply: { seq, ...body } as SearchReply })
  }

  ok(seq: number, paths: string[], complete = true, warnings: string[] = [], indexing?: boolean): Effect[] {
    return this.reply(seq, { status: 'ok', entries: paths.map((p) => entry(p)), complete, warnings, indexing })
  }

  /** Lets the retry timer fire and returns the delay it was armed with. */
  retry(): number {
    const delay = retryDelay(this.state)
    assert.ok(delay !== null, 'a retry is wanted')
    assert.equal(searches(this.send({ type: 'retry' })).length, 1, 'the retry searches')
    return delay
  }

  /** The rows listed: the current ones, or the stale ones under an error. */
  get paths(): string[] {
    return listedEntries(this.state).map((e) => e.path)
  }

  get selectedPath(): string | undefined {
    return selectedEntry(this.state)?.path
  }
}

/** Whether the window shows more than the bar. */
const isExpanded = (state: SearchState) => viewOf(state) !== 'bar'

const opens = (effects: Effect[]) => effects.filter((e) => e.type === 'open').map((e) => ('path' in e ? e.path : ''))
const searches = (effects: Effect[]) => effects.filter((e) => e.type === 'search')

/** The single action effect of a step, of the kind expected. */
function actionOf(effects: Effect[], kind: 'open' | 'reveal' | 'copyPath'): Extract<Effect, { epoch: number }> {
  assert.equal(effects.length, 1)
  const [effect] = effects
  if (effect === undefined || !('epoch' in effect) || effect.type !== kind) throw new Error(`expected one ${kind}`)
  return effect
}

const A = ['C:\\a1.txt', 'C:\\a2.txt', 'C:\\a3.txt']
const AB = ['C:\\ab1.txt', 'C:\\ab2.txt']

function scenario(name: string, run: () => void) {
  try {
    run()
  } catch (error) {
    console.error(`FAIL ${name}`)
    throw error
  }
  console.log(`ok   ${name}`)
}

// --- Query changes, expansion, collapse -------------------------------------

scenario('a query change searches at once and expands; whitespace alone changes nothing', () => {
  const d = new Driver()
  assert.deepEqual(d.type('  '), [], 'white space only: nothing sent, still collapsed')
  assert.equal(isExpanded(d.state), false)
  const effects = d.type(' a ')
  assert.deepEqual(effects, [
    { type: 'search', text: ' a ', seq: 1, settled: false },
    { type: 'setView', view: 'results' },
  ])
  assert.equal(d.state.revision, 1)
  assert.equal(isExpanded(d.state), true)
  assert.deepEqual(d.type('a'), [], 'same trimmed query: same revision, nothing sent')
  assert.equal(d.state.revision, 1)
  const next = d.type('ab')
  assert.deepEqual(next, [{ type: 'search', text: 'ab', seq: 2, settled: false }], 'still expanded: no resize')
  assert.equal(d.state.revision, 2)
})

scenario('an empty query sends nothing, clears the rows and collapses', () => {
  const d = new Driver()
  d.type('a')
  d.ok(d.seq, A)
  assert.deepEqual(d.paths, A)
  const effects = d.type('')
  assert.deepEqual(effects, [{ type: 'setView', view: 'bar' }])
  assert.equal(d.state.shown, null)
  assert.equal(d.state.selected, -1)
  assert.equal(isExpanded(d.state), false)
  assert.equal(wantsRetry(d.state), false)
  // A reply still out when the query emptied cannot bring rows back.
  d.type('b')
  const pending = d.seq
  d.type('')
  const before = d.state
  d.ok(pending, A)
  assert.equal(d.state, before, 'reply after the collapse ignored')
  assert.equal(d.state.shown, null)
})

// --- Stale replies, old rows -----------------------------------------------

scenario('a reply whose seq is not the latest sent is ignored', () => {
  const d = new Driver()
  d.type('a')
  const first = d.seq
  d.type('ab')
  const second = d.seq
  const before = d.state
  d.ok(first, A)
  assert.equal(d.state, before, 'stale seq: state untouched')
  d.ok(second, AB)
  assert.deepEqual(d.paths, AB)
  const after = d.state
  d.ok(first, A)
  assert.equal(d.state, after, 'stale seq after the latest: untouched')
  d.ok(second, A)
  assert.equal(d.state, after, 'a second reply to an answered seq: untouched')
})

scenario('old rows stay visible while a newer query is pending', () => {
  const d = new Driver()
  d.type('a')
  d.ok(d.seq, A)
  d.type('ab')
  assert.deepEqual(d.paths, A, 'rows not cleared')
  assert.equal(d.state.shown?.revision, 1)
  assert.equal(d.state.revision, 2)
  assert.equal(rowsAreCurrent(d.state), false)
})

// --- Selection: new revision vs refresh ------------------------------------

scenario('a new revision replaces the rows, selects the first and scrolls to the top', () => {
  const d = new Driver()
  d.type('a')
  d.ok(d.seq, A)
  assert.equal(d.state.selected, 0)
  d.send({ type: 'move', delta: 2 })
  assert.equal(d.state.selected, 2)
  d.type('ab')
  const scroll = d.state.signals.scrollTop
  d.ok(d.seq, AB)
  assert.equal(d.state.selected, 0)
  assert.equal(d.state.signals.scrollTop, scroll + 1)
})

scenario('a refresh keeps the selected entry by path, without scrolling, and falls back to the first', () => {
  const d = new Driver()
  d.type('a')
  d.ok(d.seq, A, false)
  d.send({ type: 'move', delta: 1 })
  assert.equal(d.selectedPath, A[1])
  const revision = d.state.revision
  const scroll = d.state.signals.scrollTop
  const reveal = d.state.signals.reveal

  // The retry: same revision, the entry moved to the end.
  const retry = d.send({ type: 'retry' })
  assert.equal(searches(retry).length, 1)
  assert.equal(d.state.revision, revision)
  d.ok(d.seq, ['C:\\new.txt', A[0], A[2], A[1]], false)
  assert.equal(d.selectedPath, A[1], 'selection followed its entry')
  assert.equal(d.state.selected, 3)
  assert.equal(d.state.signals.scrollTop, scroll, 'no scroll to the top')
  assert.equal(d.state.signals.reveal, reveal, 'no scroll at all')

  // The rerun on show: the entry is gone.
  d.send({ type: 'hidden' })
  d.send({ type: 'shown' })
  d.ok(d.seq, ['C:\\new.txt', A[0]])
  assert.equal(d.state.selected, 0, 'gone: first row')
  assert.equal(d.state.signals.scrollTop, scroll)
})

scenario('selection moves without wrapping; PgUp/PgDn clamp', () => {
  const d = new Driver()
  d.type('a')
  d.ok(d.seq, A)
  d.send({ type: 'move', delta: -1 })
  assert.equal(d.state.selected, 0, 'no wrap at the top')
  d.send({ type: 'move', delta: 8 })
  assert.equal(d.state.selected, 2, 'page down clamps')
  d.send({ type: 'move', delta: 1 })
  assert.equal(d.state.selected, 2, 'no wrap at the bottom')
  const reveal = d.state.signals.reveal
  d.send({ type: 'move', delta: -8 })
  assert.equal(d.state.selected, 0)
  assert.equal(d.state.signals.reveal, reveal + 1, 'a selection key scrolls the row into view')
  const before = d.state.signals.reveal
  d.send({ type: 'hover', index: 1 })
  assert.equal(d.state.selected, 1)
  assert.equal(d.state.signals.reveal, before, 'hover does not scroll')
})

// --- Status rows ---------------------------------------------------------------

scenario('an empty answer shows the muted "No matches" row', () => {
  const d = new Driver()
  d.type('a')
  d.reply(d.seq, { status: 'ok', entries: [], complete: true, warnings: [] })
  assert.equal(emptyMessage(d.state), NO_MATCHES)
  assert.deepEqual(notices(d.state), [])
})

scenario('an error keeps the rows of the last valid query, stale and unselected (issue #21)', () => {
  const cases = [
    { status: 'failed', message: 'service error', severity: 'error', code: 'service.error' },
    { status: 'invalid', message: 'bad filter', severity: 'error', code: 'query.invalid' },
  ] as const satisfies readonly Body[]
  for (const body of cases) {
    const d = new Driver()
    d.type('a')
    d.ok(d.seq, A)
    d.type('ab')
    d.reply(d.seq, body)
    assert.deepEqual(d.paths, A, `${body.status}: the earlier rows stay`)
    assert.equal(isStale(d.state), true, `${body.status}: stale`)
    assert.deepEqual(notices(d.state), [{ kind: 'error', message: body.message }])
    assert.equal(emptyMessage(d.state), null)
    assert.equal(d.state.selected, -1)
    assert.equal(viewOf(d.state), 'results', 'an error is not the fatal screen')
    assert.deepEqual(opens(d.send({ type: 'enter' })), [], `${body.status}: Enter opens nothing unselected`)
  }
  const d = new Driver()
  d.type('a')
  d.reply(d.seq, { status: 'failed', message: 'service error', severity: 'error', code: 'service.error' })
  assert.deepEqual(d.paths, [], 'no earlier rows: the error row alone')
  assert.equal(isStale(d.state), false)
  assert.equal(emptyMessage(d.state), null, 'and no "No matches" under it')
})

scenario('the status region says the messages, then the count or "No matches" (issue #69)', () => {
  const d = new Driver()
  assert.equal(announcement(d.state), '', 'nothing while the bar is alone')
  d.type('a')
  d.ok(d.seq, A)
  assert.equal(announcement(d.state), '3 results')
  d.type('ab')
  d.ok(d.seq, [AB[0]])
  assert.equal(announcement(d.state), '1 result', 'English plural rules')
  d.type('abc')
  d.reply(d.seq, { status: 'failed', message: 'Service error.', severity: 'error', code: 'service.error' })
  assert.equal(announcement(d.state), 'Service error.', 'stale rows are not counted')
  d.type('zz')
  d.ok(d.seq, [])
  assert.equal(announcement(d.state), NO_MATCHES)
})

scenario('stale rows open once selected again by the arrows or the pointer', () => {
  const d = new Driver()
  d.type('a')
  d.ok(d.seq, A)
  d.type('ab')
  d.reply(d.seq, { status: 'failed', message: 'x', severity: 'error', code: 'service.error' })
  d.send({ type: 'move', delta: 1 })
  assert.equal(d.state.selected, 0, 'the first arrow selects the first stale row')
  assert.deepEqual(opens(d.send({ type: 'enter' })), [A[0]])
  const reveal = d.send({ type: 'reveal' })
  assert.equal(actionOf(reveal, 'reveal').path, A[0], 'Ctrl+Enter acts on it too')
  assert.equal(actionOf(reveal, 'reveal').query, 'a', 'with the text the rows answer')
  d.send({ type: 'hover', index: 2 })
  assert.deepEqual(opens(d.send({ type: 'enter' })), [A[2]], 'hovering selects as on current rows')
  assert.deepEqual(opens(d.send({ type: 'click', index: 1 })), [A[1]], 'a click opens what is seen')
})

scenario('a valid query again drops the error and the stale rows give way to its own', () => {
  const d = new Driver()
  d.type('a')
  d.ok(d.seq, A)
  d.type('ab')
  d.reply(d.seq, { status: 'failed', message: 'x', severity: 'error', code: 'service.error' })
  d.type('abc')
  assert.deepEqual(notices(d.state), [], 'the error goes with the query change')
  assert.equal(isStale(d.state), false)
  d.ok(d.seq, AB)
  assert.deepEqual(d.paths, AB)
  assert.equal(d.state.selected, 0)
})

// --- Retry ---------------------------------------------------------------------

scenario('retry is wanted for incomplete or unreachable replies only, while visible', () => {
  const wanted: Array<[Body, boolean]> = [
    [{ status: 'ok', entries: [entry(A[0])], complete: false, warnings: ['scan running'] }, true],
    [{ status: 'ok', entries: [entry(A[0])], complete: true, warnings: [] }, false],
    [{ status: 'not_running', message: 'x' }, true],
    [{ status: 'not_responding', message: 'x' }, true],
    [{ status: 'failed', message: 'x' }, true],
    [{ status: 'invalid', message: 'x' }, false],
  ]
  for (const [body, expected] of wanted) {
    const d = new Driver()
    d.type('a')
    assert.equal(wantsRetry(d.state), false, 'not while the reply is pending')
    d.reply(d.seq, body)
    assert.equal(wantsRetry(d.state), expected, `${body.status} complete=${'complete' in body ? body.complete : '-'}`)
    const effects = d.send({ type: 'retry' })
    if (expected) {
      assert.deepEqual(effects, [{ type: 'search', text: 'a', seq: 2, settled: false }], 'same query, new seq')
      assert.equal(d.state.revision, 1, 'same revision')
      assert.equal(wantsRetry(d.state), false, 'not while the retry is pending')
    } else {
      assert.deepEqual(effects, [], 'a retry not wanted sends nothing')
    }
  }

  const d = new Driver()
  d.type('a')
  d.ok(d.seq, A, false)
  d.send({ type: 'hidden' })
  assert.equal(wantsRetry(d.state), false, 'not while hidden')
  assert.deepEqual(d.send({ type: 'retry' }), [])
  d.send({ type: 'shown' })
  d.ok(d.seq, A, false)
  assert.equal(wantsRetry(d.state), true, 'again once shown')
  d.type('ab')
  assert.equal(wantsRetry(d.state), false, 'the query changed: the new one is pending')
  d.ok(d.seq, AB, true)
  assert.equal(wantsRetry(d.state), false, 'complete: stop')
})

const DENIED = ['cannot scan C:\\private: Access is denied']

scenario('a lasting warning backs the retry off while nothing changes, up to the maximum', () => {
  const d = new Driver()
  d.type('a')
  d.ok(d.seq, A, false, DENIED)
  const delays: number[] = []
  for (let i = 0; i < 7; i++) {
    delays.push(d.retry())
    d.ok(d.seq, A, false, [...DENIED])
  }
  assert.deepEqual(delays, [RETRY_MIN_MS, 2000, 4000, 8000, 16_000, RETRY_MAX_MS, RETRY_MAX_MS])
  assert.equal(retryDelay(d.state), RETRY_MAX_MS)

  // An empty answer that stays empty backs off too.
  const e = new Driver()
  e.type('zz')
  e.ok(e.seq, [], false, DENIED)
  e.retry()
  e.ok(e.seq, [], false, DENIED)
  assert.equal(retryDelay(e.state), 2000)
})

scenario('a changed row, warning or completeness starts the backoff over', () => {
  const backedOff = () => {
    const d = new Driver()
    d.type('a')
    d.ok(d.seq, A, false, DENIED)
    d.retry()
    d.ok(d.seq, A, false, DENIED)
    d.retry()
    d.ok(d.seq, A, false, DENIED)
    assert.equal(retryDelay(d.state), 4000)
    d.retry()
    return d
  }
  let d = backedOff()
  d.ok(d.seq, [...A, 'C:\\a4.txt'], false, DENIED)
  assert.equal(retryDelay(d.state), RETRY_MIN_MS, 'a new row')
  d = backedOff()
  d.ok(d.seq, [A[1], A[0], A[2]], false, DENIED)
  assert.equal(retryDelay(d.state), RETRY_MIN_MS, 'the same rows in another order')
  d = backedOff()
  d.ok(d.seq, A, false, ['cannot watch C:\\'])
  assert.equal(retryDelay(d.state), RETRY_MIN_MS, 'another warning')
  d = backedOff()
  d.ok(d.seq, A, true)
  assert.equal(retryDelay(d.state), null, 'complete: no retry at all')
})

scenario('indexing and an unreachable service keep the one-second retry', () => {
  const d = new Driver()
  d.type('a')
  d.ok(d.seq, A, false, ['scanning'], true)
  for (let i = 0; i < 4; i++) {
    assert.equal(d.retry(), RETRY_MIN_MS, 'indexing')
    d.ok(d.seq, A, false, ['scanning'], true)
  }
  // The scan ends with a lasting gap: the first answer after it is a change.
  d.retry()
  d.ok(d.seq, A, false, DENIED, false)
  assert.equal(retryDelay(d.state), RETRY_MIN_MS)
  d.retry()
  d.ok(d.seq, A, false, DENIED, false)
  assert.equal(retryDelay(d.state), 2000, 'then it backs off')

  for (const status of ['not_running', 'not_responding', 'failed'] as const) {
    d.retry()
    d.reply(d.seq, { status, message: 'x' })
    assert.equal(retryDelay(d.state), RETRY_MIN_MS, status)
    d.retry()
    d.reply(d.seq, { status, message: 'x' })
    assert.equal(retryDelay(d.state), RETRY_MIN_MS, `${status}, again`)
  }
  // Recovery after an outage is a change: the next retry is fast.
  d.retry()
  d.ok(d.seq, A, false, DENIED)
  assert.equal(retryDelay(d.state), RETRY_MIN_MS)
})

scenario('a query change or showing the window starts the backoff over; hiding stops it', () => {
  const d = new Driver()
  d.type('a')
  d.ok(d.seq, A, false, DENIED)
  for (let i = 0; i < 4; i++) {
    d.retry()
    d.ok(d.seq, A, false, DENIED)
  }
  assert.equal(retryDelay(d.state), 16_000)
  d.send({ type: 'hidden' })
  assert.equal(retryDelay(d.state), null, 'hidden')
  d.send({ type: 'shown' })
  assert.equal(searches(d.effects.slice(-1)).length, 1, 'shown reruns at once')
  d.ok(d.seq, A, false, DENIED)
  assert.equal(retryDelay(d.state), 2000, 'the rerun was the fast refresh; unchanged, it backs off from there')

  d.retry()
  d.ok(d.seq, A, false, DENIED)
  assert.equal(retryDelay(d.state), 4000)
  d.type('ab')
  d.ok(d.seq, AB, false, DENIED)
  assert.equal(retryDelay(d.state), RETRY_MIN_MS, 'a new query')
})

scenario('the warnings of an incomplete reply are not shown in the window (issue #21)', () => {
  const d = new Driver()
  d.type('a')
  d.ok(d.seq, A, false, ['first', 'second'])
  assert.deepEqual(notices(d.state), [], 'no row: warnings wait for Details (#70)')
  assert.equal(isStale(d.state), false, 'the rows are current')
  assert.equal(d.state.selected, 0)
})

// --- The fatal screen (issue #21) ----------------------------------------------

const NOT_RUNNING: Body = { status: 'not_running', message: 'no pipe', severity: 'fatal', code: 'service.not_running' }
const down = (seq: number) =>
  ({ type: 'service', probe: { seq, state: 'down', severity: 'fatal', code: 'service.not_running', message: 'no pipe' } }) as const

/** A shown window whose probe found the service down, before the gate opens. */
function downOnShow(): Driver {
  const d = new Driver()
  d.send({ type: 'shown' })
  d.send(down(d.state.lastProbe))
  return d
}

scenario('a down service shows the fatal screen only once the gate opens, empty query included', () => {
  const d = downOnShow()
  assert.equal(d.state.service, 'down')
  assert.equal(viewOf(d.state), 'bar', 'the bar paints first')
  assert.deepEqual(d.send({ type: 'gate', session: d.state.session }), [{ type: 'setView', view: 'alert' }])
  assert.equal(viewOf(d.state), 'alert')
  assert.equal(d.state.fatal?.code, 'service.not_running')
})

scenario('a service found again before the gate never shows the fatal screen', () => {
  const d = downOnShow()
  assert.equal(wantsProbe(d.state), true)
  assert.equal(retryDelay(d.state), RETRY_MIN_MS)
  const effects = d.send({ type: 'retry' })
  assert.deepEqual(effects, [{ type: 'probe', seq: d.state.lastProbe }])
  d.send({ type: 'service', probe: { seq: d.state.lastProbe, state: 'ok' } })
  assert.deepEqual(d.send({ type: 'gate', session: d.state.session }), [], 'no resize')
  assert.equal(viewOf(d.state), 'bar')
})

scenario('the fatal screen leaves at once when the service answers', () => {
  const d = downOnShow()
  d.send({ type: 'gate', session: d.state.session })
  d.send({ type: 'retry' })
  assert.deepEqual(d.send({ type: 'service', probe: { seq: d.state.lastProbe, state: 'ok' } }), [
    { type: 'setView', view: 'bar' },
  ])
  assert.equal(retryDelay(d.state), null, 'and stops probing')
})

scenario('a gate of an older session or after hiding is ignored', () => {
  const d = downOnShow()
  const first = d.state.session
  d.send({ type: 'hidden' })
  assert.deepEqual(d.send({ type: 'gate', session: first }), [], 'hidden')
  d.send({ type: 'shown' })
  assert.deepEqual(d.send({ type: 'gate', session: first }), [], 'an older session')
  assert.equal(viewOf(d.state), 'bar')
  d.send({ type: 'gate', session: d.state.session })
  assert.equal(viewOf(d.state), 'alert', 'still down from before: the current gate opens it')
})

scenario('hiding closes the gate: the window shows the bar first again', () => {
  const d = downOnShow()
  d.send({ type: 'gate', session: d.state.session })
  assert.deepEqual(d.send({ type: 'hidden' }), [{ type: 'setView', view: 'bar' }])
  assert.equal(retryDelay(d.state), null, 'no probing while hidden')
})

scenario('an answer to an older probe is ignored', () => {
  const d = downOnShow()
  d.send({ type: 'retry' })
  const late = d.state.lastProbe - 1
  d.send({ type: 'service', probe: { seq: late, state: 'ok' } })
  assert.equal(d.state.service, 'down')
  assert.equal(d.state.probing, d.state.lastProbe, 'the newer one is still awaited')
})

scenario('a search to a down service opens the fatal screen; typing on keeps it until a reply answers', () => {
  const d = new Driver()
  d.send({ type: 'shown' })
  d.send({ type: 'service', probe: { seq: d.state.lastProbe, state: 'ok' } })
  d.send({ type: 'gate', session: d.state.session })
  d.type('a')
  assert.deepEqual(d.reply(d.seq, NOT_RUNNING), [{ type: 'setView', view: 'alert' }])
  assert.deepEqual(notices(d.state), [], 'a fatal failure is not an error row')
  assert.equal(retryDelay(d.state), RETRY_MIN_MS)
  assert.equal(wantsProbe(d.state), false, 'the search retries, not a probe')
  assert.deepEqual(searches(d.type('ab')), [{ type: 'search', text: 'ab', seq: d.seq, settled: false }])
  assert.equal(viewOf(d.state), 'alert', 'still down until a reply says otherwise')
  assert.deepEqual(d.ok(d.seq, AB), [{ type: 'setView', view: 'results' }])
  assert.deepEqual(d.paths, AB)
})

scenario('a fatal failure is told by its severity: refused is fatal, a service error is not', () => {
  const d = new Driver()
  d.send({ type: 'shown' })
  d.send({ type: 'gate', session: d.state.session })
  d.type('a')
  d.reply(d.seq, { status: 'failed', message: 'not the service', severity: 'fatal', code: 'service.refused' })
  assert.equal(viewOf(d.state), 'alert')
  assert.equal(d.state.fatal?.code, 'service.refused')
  d.retry()
  d.reply(d.seq, { status: 'failed', message: 'oops', severity: 'error', code: 'service.error' })
  assert.equal(viewOf(d.state), 'results', 'the service answered')
  assert.deepEqual(notices(d.state), [{ kind: 'error', message: 'oops' }])
  const old = new Driver()
  old.send({ type: 'gate', session: old.state.session })
  old.type('a')
  old.reply(old.seq, { status: 'not_responding', message: 'late' })
  assert.equal(old.state.service, 'down', 'a reply without severity: by its status')
})

scenario('down with a query that sends nothing: the probe keeps checking', () => {
  const d = downOnShow()
  d.send({ type: 'gate', session: d.state.session })
  d.send({ type: 'retry' })
  d.send(down(d.state.lastProbe))
  d.type('a :size >1XB', () => ({ status: 'invalid', message: 'bad size', flags: [], notes: [], completion: null }))
  assert.equal(viewOf(d.state), 'alert')
  assert.equal(wantsProbe(d.state), true)
})

scenario('on the fatal screen Enter retries at once; arrows, hover and clicks do nothing', () => {
  const d = new Driver()
  d.send({ type: 'shown' })
  d.send({ type: 'service', probe: { seq: d.state.lastProbe, state: 'ok' } })
  d.type('a')
  d.ok(d.seq, A)
  d.send({ type: 'hidden' })
  d.send({ type: 'shown' })
  d.send({ type: 'gate', session: d.state.session })
  d.reply(d.seq, NOT_RUNNING)
  assert.equal(viewOf(d.state), 'alert')
  const selected = d.state.selected
  d.send({ type: 'move', delta: 1 })
  d.send({ type: 'hover', index: 2 })
  assert.equal(d.state.selected, selected)
  assert.deepEqual(d.send({ type: 'click', index: 0 }), [])
  assert.deepEqual(d.send({ type: 'enter' }), [{ type: 'search', text: 'a', seq: d.seq, settled: false }])
  assert.deepEqual(d.send({ type: 'enter' }), [], 'not again while that one is out')
  d.reply(d.seq, NOT_RUNNING)
  d.type('')
  assert.equal(viewOf(d.state), 'alert', 'an empty query keeps the fatal screen')
  assert.deepEqual(d.send({ type: 'retryNow' }), [{ type: 'probe', seq: d.state.lastProbe }], 'the button probes')
})

// --- Enter, deferred Enter, actions -----------------------------------------

scenario('Enter opens the selected entry of the current rows', () => {
  const d = new Driver()
  d.type('a')
  d.ok(d.seq, A)
  d.send({ type: 'move', delta: 1 })
  assert.deepEqual(opens(d.send({ type: 'enter' })), [A[1]])
})

scenario('Enter during a same-revision refresh acts at once', () => {
  const d = new Driver()
  d.type('a')
  d.ok(d.seq, A)
  d.send({ type: 'hidden' })
  d.send({ type: 'shown' })
  assert.notEqual(d.state.awaiting, null, 'the rerun is pending')
  assert.deepEqual(opens(d.send({ type: 'enter' })), [A[0]])
  assert.equal(d.state.deferredEnter, null)
})

scenario('Enter, Ctrl+Enter and Ctrl+Shift+C are ignored on stale rows', () => {
  const d = new Driver()
  d.type('a')
  d.ok(d.seq, A)
  d.type('ab')
  assert.deepEqual(d.send({ type: 'reveal' }), [], 'Ctrl+Enter on stale rows')
  assert.deepEqual(d.send({ type: 'copyPath' }), [], 'Ctrl+Shift+C on stale rows')
  assert.deepEqual(d.send({ type: 'enter' }), [], 'Enter on stale rows opens nothing now')
  d.ok(d.seq, AB)
  assert.deepEqual(opens(d.effects.slice(-1)), [AB[0]], 'the deferred Enter opened the new first row')
  d.send({ type: 'move', delta: 1 })
  assert.deepEqual(d.send({ type: 'reveal' }), [{ type: 'reveal', path: AB[1], epoch: d.state.actionEpoch, query: 'ab' }])
  assert.deepEqual(d.send({ type: 'copyPath' }), [{ type: 'copyPath', path: AB[1], epoch: d.state.actionEpoch, query: 'ab' }])
})

scenario('a deferred Enter fires once, for its revision and session', () => {
  const d = new Driver()
  d.type('a')
  d.send({ type: 'enter' })
  assert.deepEqual(d.state.deferredEnter, { revision: 1, session: d.state.session })
  const opened = d.ok(d.seq, A, false)
  assert.deepEqual(opens(opened), [A[0]], 'opens the first row')
  assert.equal(d.state.deferredEnter, null)
  d.send({ type: 'retry' })
  assert.deepEqual(opens(d.ok(d.seq, A)), [], 'the refresh does not open again')

  // Bound to the session: a deferred Enter of an earlier session never fires.
  const e = new Driver()
  e.type('a')
  e.send({ type: 'enter' })
  const deferred = e.state.deferredEnter
  assert.ok(deferred !== null)
  e.state = { ...e.state, session: e.state.session + 1 }
  assert.deepEqual(opens(e.ok(e.seq, A)), [], 'other session: nothing opens')

  // Bound to the revision: a stale reply does not fire it.
  const f = new Driver()
  f.type('a')
  const old = f.seq
  f.type('ab')
  f.send({ type: 'enter' })
  assert.deepEqual(opens(f.ok(old, A)), [], 'reply to an older revision: nothing')
  assert.notEqual(f.state.deferredEnter, null, 'still waiting for its own revision')
  assert.deepEqual(opens(f.ok(f.seq, AB)), [AB[0]])

  // No rows: nothing to open, and the Enter is spent.
  const g = new Driver()
  g.type('zz')
  g.send({ type: 'enter' })
  assert.deepEqual(opens(g.ok(g.seq, [])), [])
  assert.equal(g.state.deferredEnter, null)
  assert.equal(emptyMessage(g.state), NO_MATCHES)
})

scenario('a deferred Enter is dropped by each of its five causes', () => {
  const pending = () => {
    const d = new Driver()
    d.type('a')
    d.ok(d.seq, A)
    d.type('ab')
    d.send({ type: 'enter' })
    assert.notEqual(d.state.deferredEnter, null)
    return d
  }

  // 1. The query changes.
  let d = pending()
  d.type('abc')
  assert.equal(d.state.deferredEnter, null, 'query change')
  assert.deepEqual(opens(d.ok(d.seq, AB)), [])

  // 2. Esc.
  d = pending()
  const seq = d.seq
  d.send({ type: 'escape' })
  assert.equal(d.state.deferredEnter, null, 'Esc')
  assert.deepEqual(opens(d.ok(seq, AB)), [])

  // 3. The window hides (focus loss included); a show starts a new session.
  d = pending()
  const hiddenSeq = d.seq
  d.send({ type: 'hidden' })
  assert.equal(d.state.deferredEnter, null, 'hidden')
  assert.deepEqual(opens(d.ok(hiddenSeq, AB)), [])
  d = pending()
  d.send({ type: 'hidden' })
  d.send({ type: 'shown' })
  assert.deepEqual(opens(d.ok(d.seq, AB)), [], 'hidden then shown again')

  // 4a. The selection is moved with the keys (even with nowhere to go).
  for (const delta of [1, -1, 8, -8]) {
    d = pending()
    d.send({ type: 'move', delta })
    assert.equal(d.state.deferredEnter, null, `move ${delta}`)
    assert.deepEqual(opens(d.ok(d.seq, AB)), [])
  }
  // 4b. ... or with the mouse.
  d = pending()
  d.send({ type: 'hover', index: 1 })
  assert.equal(d.state.deferredEnter, null, 'hover')
  assert.deepEqual(opens(d.ok(d.seq, AB)), [])

  // 5. The request fails: its error or the fatal screen shows and nothing opens.
  const failures: Body[] = [
    { status: 'invalid', message: 'x' },
    { status: 'not_running', message: 'x' },
    { status: 'not_responding', message: 'x' },
    { status: 'failed', message: 'x' },
  ]
  for (const body of failures) {
    d = pending()
    assert.deepEqual(opens(d.reply(d.seq, body)), [], body.status)
    assert.equal(d.state.deferredEnter, null, body.status)
    d.send({ type: 'retry' })
    if (d.state.awaiting !== null) assert.deepEqual(opens(d.ok(d.seq, AB)), [], `${body.status}: the retry opens nothing`)
  }
})

scenario('a click opens the row clicked, even on old rows', () => {
  const d = new Driver()
  d.type('a')
  d.ok(d.seq, A)
  d.type('ab')
  assert.deepEqual(opens(d.send({ type: 'click', index: 2 })), [A[2]])
  assert.deepEqual(d.send({ type: 'click', index: 9 }), [], 'no such row')
})

scenario('Escape clears a non-empty input, else hides', () => {
  const d = new Driver()
  d.type('a')
  assert.deepEqual(d.send({ type: 'escape' }), [{ type: 'setView', view: 'bar' }])
  assert.equal(d.state.text, '')
  d.type('   ')
  assert.deepEqual(d.send({ type: 'escape' }), [], 'white space only: cleared, no hide')
  assert.equal(d.state.text, '')
  assert.deepEqual(d.send({ type: 'escape' }), [{ type: 'hide' }])
})

scenario('shown starts a session, focuses, and reruns a non-empty query', () => {
  const d = new Driver()
  const focus = d.state.signals.focus
  assert.deepEqual(
    d.send({ type: 'shown' }),
    [
      { type: 'startGate', session: 1, ms: ALERT_DELAY_MS },
      { type: 'probe', seq: 1 },
    ],
    'empty query: no search, the gate and a probe',
  )
  assert.equal(d.state.session, 1)
  assert.equal(d.state.signals.focus, focus + 1)
  d.send({ type: 'service', probe: { seq: 1, state: 'ok' } })
  d.type('a')
  d.ok(d.seq, A)
  d.send({ type: 'hidden' })
  const effects = d.send({ type: 'shown' })
  assert.deepEqual(effects, [
    { type: 'startGate', session: 2, ms: ALERT_DELAY_MS },
    { type: 'search', text: 'a', seq: 2, settled: false },
  ])
  assert.equal(d.state.session, 2)
  assert.equal(d.state.revision, 1, 'same revision')
  assert.equal(rowsAreCurrent(d.state), true, 'the rows shown are still current')
})

scenario('a failed action shows an error until the next query change, action or show', () => {
  const d = new Driver()
  d.type('a')
  d.ok(d.seq, A)
  const action = actionOf(d.send({ type: 'enter' }), 'open')
  d.send({ type: 'actionFailed', epoch: action.epoch, message: 'Access is denied' })
  assert.equal(d.state.actionError, 'Access is denied')
  d.type('ab')
  assert.equal(d.state.actionError, null, 'query change clears it')
  d.ok(d.seq, AB)

  const second = actionOf(d.send({ type: 'enter' }), 'open')
  d.send({ type: 'actionFailed', epoch: second.epoch, message: 'no' })
  assert.equal(d.state.actionError, 'no')
  const third = actionOf(d.send({ type: 'reveal' }), 'reveal')
  assert.equal(d.state.actionError, null, 'the next action clears it')
  d.send({ type: 'actionFailed', epoch: second.epoch, message: 'late' })
  assert.equal(d.state.actionError, null, 'a failure of an older action is ignored')
  d.send({ type: 'actionFailed', epoch: third.epoch, message: 'no' })
  d.send({ type: 'shown' })
  assert.equal(d.state.actionError, null, 'showing the window clears it')
})

// --- Inline flags: drafts, chips, completion (issues #60 to #62) -------------

/**
 * A parse that knows the flags given: each found in the text is a flag, a
 * draft when listed in `drafts` (with `problem`). The key is the text without
 * its drafts, so a draft leaves the search as it was.
 */
function flagParse(
  flags: string[],
  { drafts = [] as string[], problem = null as string | null, completion = null as string | null } = {},
): (full: string) => ParseView {
  return (full) => {
    const found = [...flags, ...drafts]
      .filter((flag) => full.includes(flag))
      .map((flag) => flagIn(full, flag, drafts.includes(flag) ? { draft: true, problem } : {}))
      .sort((a, b) => a.start - b.start)
    let key = full
    for (const draft of drafts) key = key.replace(draft, '')
    key = key.split(/\s+/).filter(Boolean).sort().join(' ')
    const plan: ParseView =
      key === ''
        ? { status: 'nothing', flags: [], notes: [], completion: null }
        : { status: 'search', key, flags: [], notes: [], completion: null }
    return { ...plan, flags: found, completion }
  }
}

scenario('a draft flag keeps the rows and sends nothing new', () => {
  const d = new Driver()
  d.type('report')
  d.ok(d.seq, A)
  const revision = d.state.revision
  const parse = flagParse([], { drafts: [':typ'], problem: ':typ is not a flag' })
  assert.deepEqual(d.type('report :typ', parse), [], 'the same request: no search, no resize')
  assert.equal(d.state.revision, revision)
  assert.equal(rowsAreCurrent(d.state), true, 'the rows still answer the text')
  assert.deepEqual(d.paths, A)
  assert.equal(d.state.text, 'report :typ', 'a draft stays text')
  assert.deepEqual(d.state.chips, [])
})

scenario('a finished flag becomes a chip once white space follows it', () => {
  const d = new Driver()
  const parse = flagParse([':type pdf'])
  d.type('report :type pdf', parse)
  assert.deepEqual(d.state.chips, [], 'the flag being typed stays text')
  const caret = d.state.signals.caret
  const effects = d.type('report :type pdf ', parse)
  assert.deepEqual(d.state.chips, [':type pdf'])
  assert.equal(d.state.text, 'report ')
  assert.equal(d.state.caret, 'report '.length, 'the caret stays after what was typed')
  assert.equal(d.state.signals.caret, caret + 1)
  assert.equal(d.state.full, ':type pdf report ')
  assert.deepEqual(searches(effects), [], 'the chip changes nothing in the request')
  // The parser works on the chips and the input together.
  d.type('report final', parse)
  assert.equal(d.state.full, ':type pdf report final')
  assert.equal(searches(d.effects.slice(-1))[0]?.type, 'search')
})

scenario('a flag edited before the caret stays text; pasted flags are all chipped', () => {
  const d = new Driver()
  const parse = flagParse([':type pdf', ':in C:\\x'])
  // The caret is inside `:type pdf`, which a space already follows.
  d.type(':type pdf report', parse, 4)
  assert.deepEqual(d.state.chips, [], 'being edited: no chip')
  const e = new Driver()
  e.type(':type pdf report :in C:\\x ', parse)
  assert.deepEqual(e.state.chips, [':type pdf', ':in C:\\x'], 'in the order typed')
  assert.equal(e.state.text, 'report ')
})

scenario('an invalid value is an error row over stale rows, an empty intersection an info row; nothing is sent', () => {
  const d = new Driver()
  d.type('a')
  d.ok(d.seq, A)
  const invalid = (): ParseView => ({
    status: 'invalid',
    message: ':size >1XB: unknown size unit',
    flags: [],
    notes: [],
    completion: null,
  })
  const before = d.state.lastSeq
  assert.deepEqual(searches(d.type('a :size >1XB ', invalid)), [])
  assert.equal(d.state.lastSeq, before)
  assert.deepEqual(notices(d.state), [{ kind: 'error', message: ':size >1XB: unknown size unit' }])
  assert.deepEqual(d.paths, A, 'the rows of the last valid query stay')
  assert.equal(isStale(d.state), true)
  assert.equal(d.state.selected, -1, 'with nothing selected')
  assert.equal(isExpanded(d.state), true)
  assert.equal(wantsRetry(d.state), false)
  const note = 'The type pdf is not in the image category, so nothing can match.'
  const noMatch = (): ParseView => ({
    status: 'no_match',
    flags: [],
    notes: [{ severity: 'info', code: 'query.extensions_excluded', message: note, count: 1 }],
    completion: null,
  })
  assert.deepEqual(searches(d.type('a :kind image :type pdf', noMatch)), [])
  assert.deepEqual(d.paths, [])
  assert.deepEqual(notices(d.state), [{ kind: 'info', message: note }], 'the note is an info row')
  assert.equal(emptyMessage(d.state), NO_MATCHES, 'over the muted "No matches" row')
  assert.equal(isStale(d.state), false)
})

scenario('a note is an info row over the rows, which stay current', () => {
  const d = new Driver()
  const message = ':kind is given more than once; the last one counts.'
  const noted = (full: string): ParseView => ({
    ...plainParse(full),
    notes: [{ severity: 'info', code: 'query.flag_repeated', message, count: 1 }],
  })
  d.type('a :kind file :kind dir', noted)
  d.ok(d.seq, A)
  assert.deepEqual(notices(d.state), [{ kind: 'info', message }])
  assert.equal(isStale(d.state), false)
  assert.equal(rowsAreCurrent(d.state), true)
  assert.deepEqual(opens(d.send({ type: 'enter' })), [A[0]], 'Enter passes the note by')
})

scenario('a draft with a problem settles after the pause, then shows it', () => {
  const d = new Driver()
  const parse = flagParse([], { drafts: [':modified >=2026-'], problem: ':modified >=2026-: invalid date' })
  d.type('report')
  d.ok(d.seq, A)
  d.type('report :modified >=2026-', parse)
  assert.equal(settleDelay(d.state), SETTLE_MS)
  const effects = d.send({ type: 'settle' })
  assert.deepEqual(effects, [{ type: 'parse', text: 'report :modified >=2026-', seq: d.state.lastParse, settled: true }])
  assert.equal(settleDelay(d.state), null, 'not while that parse is out')
  d.parsed(effects, () => ({
    status: 'invalid',
    message: ':modified >=2026-: invalid date',
    flags: [],
    notes: [],
    completion: null,
  }))
  assert.deepEqual(notices(d.state), [{ kind: 'error', message: ':modified >=2026-: invalid date' }])
  assert.equal(settleDelay(d.state), null, 'settled once')
  // Typing on starts over.
  d.type('report :modified >=2026-0', parse)
  assert.equal(d.state.settled, false)
  assert.equal(settleDelay(d.state), SETTLE_MS)
  // A draft without a problem (a value flag with no value yet) never settles.
  const quiet = flagParse([], { drafts: [':type'] })
  d.type('report :type', quiet)
  assert.equal(settleDelay(d.state), null)
})

scenario('Tab accepts the completion and makes the flag a chip', () => {
  const d = new Driver()
  const typing = flagParse([':type p'], { completion: 'df' })
  d.type('report :type p', typing)
  assert.equal(ghost(d.state), 'df')
  d.type('report :type p', typing, 3)
  assert.equal(ghost(d.state), null, 'only with the caret at the end')
  d.type('report :type p', typing)
  const effects = d.parsed(d.send({ type: 'tab' }), flagParse([':type pdf']))
  assert.deepEqual(d.state.chips, [':type pdf'])
  assert.equal(d.state.text, 'report ')
  assert.equal(searches(effects).length, 1, 'pdf is a new request')
  // Tab with nothing to complete chips the flag at the end.
  const e = new Driver()
  const parse = flagParse([':exact'])
  e.type('report :exact', parse)
  e.parsed(e.send({ type: 'tab' }), parse)
  assert.deepEqual(e.state.chips, [':exact'])
  assert.equal(e.state.text, 'report ')
  // On a draft with a problem it shows the problem at once.
  const f = new Driver()
  f.type('report :typ', flagParse([], { drafts: [':typ'], problem: 'not a flag' }))
  assert.deepEqual(f.send({ type: 'tab' }), [{ type: 'parse', text: 'report :typ', seq: f.state.lastParse, settled: true }])
})

scenario('Backspace at the start turns the last chip into text; × removes a chip', () => {
  const d = new Driver()
  const parse = flagParse([':type pdf', ':exact'])
  d.type(':type pdf :exact report', parse, ':type pdf :exact '.length)
  assert.deepEqual(d.state.chips, [':type pdf', ':exact'])
  assert.equal(d.state.text, 'report')
  d.parsed(d.send({ type: 'unchip' }), parse)
  assert.deepEqual(d.state.chips, [':type pdf'])
  assert.equal(d.state.text, ':exact report', 'editable again, and not chipped at once')
  assert.equal(d.state.caret, ':exact'.length)
  d.parsed(d.send({ type: 'removeChip', index: 0 }), parse)
  assert.deepEqual(d.state.chips, [])
  assert.equal(d.state.full, ':exact report')
  assert.deepEqual(d.send({ type: 'unchip' }), [], 'no chip: nothing')
  // Esc clears the chips with the text.
  d.type(':exact report ', parse, 7)
  assert.deepEqual(d.state.chips, [':exact'])
  d.parsed(d.send({ type: 'escape' }))
  assert.deepEqual([d.state.chips, d.state.text, isExpanded(d.state)], [[], '', false])
})

scenario('an Enter pressed before the parse answers opens the new rows', () => {
  const d = new Driver()
  d.type('a')
  d.ok(d.seq, A)
  const typed = d.send({ type: 'input', text: 'ab' })
  d.send({ type: 'enter' })
  assert.notEqual(d.state.deferredEnter, null)
  d.parsed(typed)
  assert.deepEqual(opens(d.ok(d.seq, AB)), [AB[0]])
  // A draft: the rows already answer, so it opens when the parse does.
  const e = new Driver()
  e.type('a')
  e.ok(e.seq, A)
  const draft = e.send({ type: 'input', text: 'a :typ' })
  e.send({ type: 'enter' })
  assert.deepEqual(opens(e.parsed(draft, flagParse([], { drafts: [':typ'] }))), [A[0]])
})

scenario('an action names the text of the search its row came from', () => {
  const d = new Driver()
  const parse = flagParse([':type pdf'])
  d.type('report :type pdf', parse)
  d.ok(d.seq, A)
  const action = actionOf(d.send({ type: 'enter' }), 'open')
  assert.equal(action.query, 'report :type pdf')
})

// --- Paths --------------------------------------------------------------------

scenario('parent paths and the middle-ellipsis split', () => {
  assert.equal(parentPath('C:\\Users\\me\\a.txt'), 'C:\\Users\\me')
  assert.equal(parentPath('C:\\a.txt'), 'C:\\')
  assert.equal(parentPath('C:\\'), '', 'a drive root has none')
  assert.equal(parentPath('C:\\Users\\'), 'C:\\')
  assert.equal(parentPath('\\\\server\\share\\a.txt'), '\\\\server\\share')
  assert.deepEqual(splitForEllipsis('C:\\Users\\me'), { head: 'C:\\Users', tail: '\\me' })
  assert.deepEqual(splitForEllipsis('C:\\'), { head: 'C:\\', tail: '' })
  assert.deepEqual(splitForEllipsis('C:\\Users'), { head: 'C:', tail: '\\Users' })
})

console.log('all search checks passed')
