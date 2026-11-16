// Checks for the search window's state machine (src/search.ts) and the row
// path helpers. Run from ui/:  node scripts/check-search.ts
import assert from 'node:assert/strict'
import {
  footerWarning,
  initialState,
  isExpanded,
  NO_MATCHES,
  NOT_RESPONDING,
  NOT_RUNNING,
  RETRY_MAX_MS,
  RETRY_MIN_MS,
  retryDelay,
  rowsAreCurrent,
  selectedEntry,
  step,
  wantsRetry,
  type Effect,
  type SearchEvent,
  type SearchState,
} from '../src/search.ts'
import type { Entry, SearchReply } from '../src/types.ts'
import { parentPath, splitForEllipsis } from '../src/paths.ts'

const entry = (path: string, attributes = 0): Entry => ({
  path,
  name: path.slice(path.lastIndexOf('\\') + 1),
  is_dir: false,
  attributes,
  modified: null,
})

type Body = SearchReply extends infer R ? (R extends unknown ? Omit<R, 'seq'> : never) : never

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

  type(text: string): Effect[] {
    return this.send({ type: 'input', text })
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

  get paths(): string[] {
    return this.state.shown?.entries.map((e) => e.path) ?? []
  }

  get selectedPath(): string | undefined {
    return selectedEntry(this.state)?.path
  }
}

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
    { type: 'search', text: 'a', seq: 1 },
    { type: 'setExpanded', expanded: true },
  ])
  assert.equal(d.state.revision, 1)
  assert.equal(isExpanded(d.state), true)
  assert.deepEqual(d.type('a'), [], 'same trimmed query: same revision, nothing sent')
  assert.equal(d.state.revision, 1)
  const next = d.type('ab')
  assert.deepEqual(next, [{ type: 'search', text: 'ab', seq: 2 }], 'still expanded: no resize')
  assert.equal(d.state.revision, 2)
})

scenario('an empty query sends nothing, clears the rows and collapses', () => {
  const d = new Driver()
  d.type('a')
  d.ok(d.seq, A)
  assert.deepEqual(d.paths, A)
  const effects = d.type('')
  assert.deepEqual(effects, [{ type: 'setExpanded', expanded: false }])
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

scenario('status replies show a single muted row', () => {
  const cases: Array<[Body, string]> = [
    [{ status: 'ok', entries: [], complete: true, warnings: [] }, NO_MATCHES],
    [{ status: 'invalid', message: 'bad filter' }, 'bad filter'],
    [{ status: 'not_running', message: 'pipe missing' }, NOT_RUNNING],
    [{ status: 'not_responding', message: 'timeout' }, NOT_RESPONDING],
    [{ status: 'failed', message: 'service error' }, 'service error'],
  ]
  for (const [body, text] of cases) {
    const d = new Driver()
    d.type('a')
    d.ok(d.seq, A)
    d.type('ab')
    d.reply(d.seq, body)
    assert.deepEqual(d.paths, [], `${body.status}: rows replaced`)
    assert.equal(d.state.shown?.message, text, `${body.status}: message`)
    assert.equal(d.state.selected, -1)
    assert.equal(selectedEntry(d.state), null)
  }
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
      assert.deepEqual(effects, [{ type: 'search', text: 'a', seq: 2 }], 'same query, new seq')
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

scenario('the footer shows the first warning of an incomplete reply', () => {
  const d = new Driver()
  d.type('a')
  d.ok(d.seq, A, false, ['first', 'second'])
  assert.deepEqual(footerWarning(d.state), { first: 'first', all: ['first', 'second'] })
  d.send({ type: 'retry' })
  d.ok(d.seq, A, true, ['ignored'])
  assert.equal(footerWarning(d.state), null)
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
  assert.deepEqual(d.send({ type: 'reveal' }), [{ type: 'reveal', path: AB[1], epoch: d.state.actionEpoch }])
  assert.deepEqual(d.send({ type: 'copyPath' }), [{ type: 'copyPath', path: AB[1], epoch: d.state.actionEpoch }])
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
  assert.equal(g.state.shown?.message, NO_MATCHES)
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

  // 5. The request fails: the state row shows and nothing opens.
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
  assert.deepEqual(d.send({ type: 'escape' }), [{ type: 'setExpanded', expanded: false }])
  assert.equal(d.state.text, '')
  d.type('   ')
  assert.deepEqual(d.send({ type: 'escape' }), [], 'white space only: cleared, no hide')
  assert.equal(d.state.text, '')
  assert.deepEqual(d.send({ type: 'escape' }), [{ type: 'hide' }])
})

scenario('shown starts a session, focuses, and reruns a non-empty query', () => {
  const d = new Driver()
  const focus = d.state.signals.focus
  assert.deepEqual(d.send({ type: 'shown' }), [], 'empty query: nothing sent')
  assert.equal(d.state.session, 1)
  assert.equal(d.state.signals.focus, focus + 1)
  d.type('a')
  d.ok(d.seq, A)
  d.send({ type: 'hidden' })
  const effects = d.send({ type: 'shown' })
  assert.deepEqual(effects, [{ type: 'search', text: 'a', seq: 2 }])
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
