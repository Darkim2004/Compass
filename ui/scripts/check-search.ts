import assert from 'node:assert/strict'
import {
  actionTarget,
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
  shownAnswer,
  settleDelay,
  step,
  viewOf,
  wantsProbe,
  wantsRetry,
  type Effect,
  type Reply,
  type SearchEvent,
  type SearchState,
} from '../src/search.ts'
import type { Entry, FlagView, ParseView } from '../src/types.ts'
import { parentPath, splitForEllipsis } from '../src/paths.ts'
import { createGesture, DRAG_DISTANCE } from '../src/drag.ts'

const entry = (path: string, attributes = 0): Entry => ({
  path,
  name: path.slice(path.lastIndexOf('\\') + 1),
  is_dir: false,
  attributes,
  modified: null,
})

type Body = Reply extends infer R ? (R extends unknown ? Omit<R, 'seq'> : never) : never

const FAILED = {
  invalid: { status: 'invalid', message: 'x', severity: 'error', code: 'query.invalid' },
  not_running: { status: 'not_running', message: 'x', severity: 'fatal', code: 'service.not_running' },
  not_responding: { status: 'not_responding', message: 'x', severity: 'fatal', code: 'service.not_responding' },
  failed: { status: 'failed', message: 'x', severity: 'error', code: 'service.error' },
} as const satisfies Record<string, Body>
const HOST_FAILED: Body = { status: 'failed', message: 'x' }

function plainParse(full: string): ParseView {
  const key = full.trim()
  return key === ''
    ? { status: 'nothing', flags: [], notes: [], completion: null, answer: null }
    : { status: 'search', key, flags: [], notes: [], completion: null, answer: null }
}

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

class Driver {
  state: SearchState = initialState()
  effects: Effect[] = []

  send(event: SearchEvent): Effect[] {
    const next = step(this.state, event)
    this.state = next.state
    this.effects.push(...next.effects)
    return next.effects
  }

  type(text: string, answer?: (full: string) => ParseView, caret: number | null = null): Effect[] {
    return this.parsed(this.send({ type: 'input', text, caret }), answer)
  }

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

  get seq(): number {
    const searches = this.effects.filter((e) => e.type === 'search')
    const last = searches[searches.length - 1]
    assert.ok(last !== undefined && last.type === 'search', 'a search was sent')
    return last.seq
  }

  reply(seq: number, body: Body): Effect[] {
    return this.send({ type: 'reply', reply: { seq, ...body } as Reply })
  }

  ok(seq: number, paths: string[], complete = true, warnings: string[] = [], indexing = false): Effect[] {
    return this.reply(seq, { status: 'ok', entries: paths.map((p) => entry(p)), complete, warnings, indexing, conditions: [] })
  }

  retry(): number {
    const delay = retryDelay(this.state)
    assert.ok(delay !== null, 'a retry is wanted')
    assert.equal(searches(this.send({ type: 'retry' })).length, 1, 'the retry searches')
    return delay
  }

  get paths(): string[] {
    return listedEntries(this.state).map((e) => e.path)
  }

  get selectedPath(): string | undefined {
    return selectedEntry(this.state)?.path
  }
}

const isExpanded = (state: SearchState) => viewOf(state) !== 'bar'

const opens = (effects: Effect[]) => effects.filter((e) => e.type === 'open').map((e) => ('path' in e ? e.path : ''))
const searches = (effects: Effect[]) => effects.filter((e) => e.type === 'search')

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
  d.type('b')
  const pending = d.seq
  d.type('')
  const before = d.state
  d.ok(pending, A)
  assert.equal(d.state, before, 'reply after the collapse ignored')
  assert.equal(d.state.shown, null)
})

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

  const retry = d.send({ type: 'retry' })
  assert.equal(searches(retry).length, 1)
  assert.equal(d.state.revision, revision)
  d.ok(d.seq, ['C:\\new.txt', A[0], A[2], A[1]], false)
  assert.equal(d.selectedPath, A[1], 'selection followed its entry')
  assert.equal(d.state.selected, 3)
  assert.equal(d.state.signals.scrollTop, scroll, 'no scroll to the top')
  assert.equal(d.state.signals.reveal, reveal, 'no scroll at all')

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

scenario('an empty answer shows the muted "No matches" row', () => {
  const d = new Driver()
  d.type('a')
  d.reply(d.seq, { status: 'ok', entries: [], complete: true, warnings: [], indexing: false, conditions: [] })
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

scenario('retry is wanted for incomplete or unreachable replies only, while visible', () => {
  const wanted: Array<[Body, boolean]> = [
    [{ status: 'ok', entries: [entry(A[0])], complete: false, warnings: ['scan running'], indexing: false, conditions: [] }, true],
    [{ status: 'ok', entries: [entry(A[0])], complete: true, warnings: [], indexing: false, conditions: [] }, false],
    [FAILED.not_running, true],
    [FAILED.not_responding, true],
    [FAILED.failed, true],
    [HOST_FAILED, true],
    [FAILED.invalid, false],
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
  d.retry()
  d.ok(d.seq, A, false, DENIED, false)
  assert.equal(retryDelay(d.state), RETRY_MIN_MS)
  d.retry()
  d.ok(d.seq, A, false, DENIED, false)
  assert.equal(retryDelay(d.state), 2000, 'then it backs off')

  for (const status of ['not_running', 'not_responding', 'failed'] as const) {
    d.retry()
    d.reply(d.seq, FAILED[status])
    assert.equal(retryDelay(d.state), RETRY_MIN_MS, status)
    d.retry()
    d.reply(d.seq, FAILED[status])
    assert.equal(retryDelay(d.state), RETRY_MIN_MS, `${status}, again`)
  }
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

const NOT_RUNNING: Body = { status: 'not_running', message: 'no pipe', severity: 'fatal', code: 'service.not_running' }
const down = (seq: number) =>
  ({ type: 'service', probe: { seq, state: 'down', severity: 'fatal', code: 'service.not_running', message: 'no pipe' } }) as const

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
  const host = new Driver()
  host.send({ type: 'gate', session: host.state.session })
  host.type('a')
  host.reply(host.seq, HOST_FAILED)
  assert.equal(viewOf(host.state), 'results', 'a search the host could not take has no severity')
  assert.equal(host.state.fatal, null)
})

scenario('down with a query that sends nothing: the probe keeps checking', () => {
  const d = downOnShow()
  d.send({ type: 'gate', session: d.state.session })
  d.send({ type: 'retry' })
  d.send(down(d.state.lastProbe))
  d.type('a :size >1XB', () => ({ status: 'invalid', message: 'bad size', flags: [], notes: [], completion: null, answer: null }))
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

scenario('the footer acts exactly when its key would act at once (issue #145)', () => {
  const d = new Driver()
  assert.equal(actionTarget(d.state), null, 'no rows')
  d.type('a')
  assert.equal(actionTarget(d.state), null, 'the first search is in flight')
  d.ok(d.seq, A)
  assert.equal(actionTarget(d.state)?.path, A[0], 'current rows with a selection')
  d.send({ type: 'move', delta: 1 })
  assert.deepEqual(opens(d.send({ type: 'openSelected' })), [A[1]], 'the footer opens the selected row')

  d.type('ab')
  assert.equal(actionTarget(d.state), null, 'a new query in flight over the old rows')
  assert.deepEqual(d.send({ type: 'openSelected' }), [], 'the footer neither opens nor defers')
  assert.equal(d.state.deferredEnter, null)
  d.ok(d.seq, AB)
  assert.equal(actionTarget(d.state)?.path, AB[0], 'the delayed reply brings a different top hit')
  assert.deepEqual(opens(d.send({ type: 'openSelected' })), [AB[0]], 'which is what the footer opens, not the old row')

  d.type('abc')
  d.reply(d.seq, FAILED.failed)
  assert.equal(actionTarget(d.state), null, 'stale rows with nothing selected')
  d.send({ type: 'move', delta: 1 })
  assert.equal(actionTarget(d.state)?.path, AB[0], 'a settled stale row selected again')
  assert.deepEqual(opens(d.send({ type: 'openSelected' })), [AB[0]])
})

scenario('the footer does nothing on the fatal screen', () => {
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
  assert.equal(actionTarget(d.state), null)
  assert.deepEqual(d.send({ type: 'openSelected' }), [])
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

  const e = new Driver()
  e.type('a')
  e.send({ type: 'enter' })
  const deferred = e.state.deferredEnter
  assert.ok(deferred !== null)
  e.state = { ...e.state, session: e.state.session + 1 }
  assert.deepEqual(opens(e.ok(e.seq, A)), [], 'other session: nothing opens')

  const f = new Driver()
  f.type('a')
  const old = f.seq
  f.type('ab')
  f.send({ type: 'enter' })
  assert.deepEqual(opens(f.ok(old, A)), [], 'reply to an older revision: nothing')
  assert.notEqual(f.state.deferredEnter, null, 'still waiting for its own revision')
  assert.deepEqual(opens(f.ok(f.seq, AB)), [AB[0]])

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

  let d = pending()
  d.type('abc')
  assert.equal(d.state.deferredEnter, null, 'query change')
  assert.deepEqual(opens(d.ok(d.seq, AB)), [])

  d = pending()
  const seq = d.seq
  d.send({ type: 'escape' })
  assert.equal(d.state.deferredEnter, null, 'Esc')
  assert.deepEqual(opens(d.ok(seq, AB)), [])

  d = pending()
  const hiddenSeq = d.seq
  d.send({ type: 'hidden' })
  assert.equal(d.state.deferredEnter, null, 'hidden')
  assert.deepEqual(opens(d.ok(hiddenSeq, AB)), [])
  d = pending()
  d.send({ type: 'hidden' })
  d.send({ type: 'shown' })
  assert.deepEqual(opens(d.ok(d.seq, AB)), [], 'hidden then shown again')

  for (const delta of [1, -1, 8, -8]) {
    d = pending()
    d.send({ type: 'move', delta })
    assert.equal(d.state.deferredEnter, null, `move ${delta}`)
    assert.deepEqual(opens(d.ok(d.seq, AB)), [])
  }
  d = pending()
  d.send({ type: 'hover', index: 1 })
  assert.equal(d.state.deferredEnter, null, 'hover')
  assert.deepEqual(opens(d.ok(d.seq, AB)), [])

  const failures: Body[] = [
    FAILED.invalid,
    FAILED.not_running,
    FAILED.not_responding,
    FAILED.failed,
    HOST_FAILED,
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

const drags = (effects: Effect[]) => effects.filter((e) => e.type === 'drag')

scenario('a drag names the row by path, selects it and carries the query (issue #192)', () => {
  const d = new Driver()
  d.type('a')
  d.ok(d.seq, A)
  const [effect] = drags(d.send({ type: 'drag', press: 7, path: A[2] }))
  assert.ok(effect !== undefined && effect.type === 'drag')
  assert.deepEqual([effect.press, effect.path, effect.query], [7, A[2], 'a'])
  assert.equal(d.selectedPath, A[2])
  d.send({ type: 'actionFailed', epoch: effect.epoch, message: 'it no longer exists.' })
  assert.equal(d.state.actionError, 'it no longer exists.')
})

scenario('a drag follows its row when the rows are replaced, and is nothing once it is gone', () => {
  const d = new Driver()
  d.type('a')
  d.ok(d.seq, A)
  d.type('ab')
  d.ok(d.seq, [A[2], A[0]])
  assert.equal(drags(d.send({ type: 'drag', press: 1, path: A[2] })).length, 1)
  assert.equal(d.state.selected, 0)
  assert.deepEqual(d.send({ type: 'drag', press: 2, path: A[1] }), [])
})

scenario('old rows are dragged as they are clicked; apps and Windows settings are not', () => {
  const d = new Driver()
  d.type('a')
  const app: Entry = { ...entry('shell:AppsFolder\\App'), app: true }
  const setting: Entry = { ...entry('settings:display'), setting: { symbol: '', own_font: false, page: null } }
  d.reply(d.seq, { status: 'ok', entries: [app, setting, entry(A[0])], complete: true, warnings: [], indexing: false, conditions: [] })
  d.type('ab')
  assert.deepEqual(d.send({ type: 'drag', press: 1, path: app.path }), [])
  assert.deepEqual(d.send({ type: 'drag', press: 2, path: setting.path }), [])
  assert.equal(drags(d.send({ type: 'drag', press: 3, path: A[0] })).length, 1)
})

scenario('a press becomes a drag once, past the distance, and then is no click', () => {
  const gesture = createGesture(100)
  assert.equal(gesture.press(A[0], 10, 10), null)
  assert.equal(gesture.move(10 + DRAG_DISTANCE, 10), null, 'the distance itself is not past it')
  assert.equal(gesture.swallowsClick(), false)
  assert.deepEqual(gesture.move(16, 16), { press: 101, path: A[0] })
  assert.equal(gesture.move(200, 200), null, 'once a press')
  assert.equal(gesture.release(), 101, 'the host may still be preparing it')
  assert.equal(gesture.swallowsClick(), true)
  assert.equal(gesture.release(), null)
  assert.equal(gesture.press(A[1], 0, 0), null)
  assert.equal(gesture.swallowsClick(), false, 'the next press clicks')
  assert.equal(gesture.release(), null, 'a click asks for nothing')
})

scenario('a press that follows a drag never released cancels it, with a higher number', () => {
  const gesture = createGesture(0)
  gesture.press(A[0], 0, 0)
  gesture.move(20, 0)
  assert.equal(gesture.press(A[1], 0, 0), 1, 'the drop swallowed the release')
  assert.equal(gesture.swallowsClick(), false)
  assert.deepEqual(gesture.move(0, 20), { press: 2, path: A[1] })
})

scenario('a press on a row that cannot be dragged keeps its click', () => {
  const gesture = createGesture(0)
  gesture.press(null, 0, 0)
  assert.equal(gesture.move(50, 50), null)
  assert.equal(gesture.swallowsClick(), false)
})

function dragged() {
  const d = new Driver()
  d.type('a')
  d.ok(d.seq, A)
  d.send({ type: 'drag', press: 5, path: A[0] })
  return d
}

scenario('the Escape that cancels a drag keeps the query, and so do its repeats', () => {
  const d = dragged()
  assert.deepEqual(d.send({ type: 'escape' }), [{ type: 'dragCancel', press: 5 }])
  assert.deepEqual(d.send({ type: 'escape', repeat: true }), [])
  assert.equal(d.state.text, 'a')
  d.send({ type: 'escape' })
  assert.equal(d.state.text, '', 'the next Escape is an ordinary one')
  assert.deepEqual(d.send({ type: 'escape', repeat: true }), [{ type: 'hide' }], 'held after that, as before')
})

scenario('an Escape still held from one drag does not cancel the next', () => {
  const d = dragged()
  d.send({ type: 'escape' })
  d.send({ type: 'drag', press: 6, path: A[1] })
  assert.deepEqual(d.send({ type: 'escape', repeat: true }), [])
  assert.deepEqual(d.send({ type: 'escape' }), [{ type: 'dragCancel', press: 6 }])
})

scenario('Escape is ordinary again once its drag has ended', () => {
  const d = dragged()
  d.send({ type: 'dragEnded', press: 5 })
  d.send({ type: 'escape' })
  assert.equal(d.state.text, '')
})

scenario('a drag that ends late leaves the next one its Escape', () => {
  const d = dragged()
  d.send({ type: 'drag', press: 6, path: A[1] })
  d.send({ type: 'dragEnded', press: 5 })
  assert.deepEqual(d.send({ type: 'escape' }), [{ type: 'dragCancel', press: 6 }])
})

scenario('hiding or showing the window forgets the drag', () => {
  for (const type of ['hidden', 'shown'] as const) {
    const d = dragged()
    d.send({ type })
    d.send({ type: 'escape' })
    assert.equal(d.state.text, '', type)
  }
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
        ? { status: 'nothing', flags: [], notes: [], completion: null, answer: null }
        : { status: 'search', key, flags: [], notes: [], completion: null, answer: null }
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
  d.type('report final', parse)
  assert.equal(d.state.full, ':type pdf report final')
  assert.equal(searches(d.effects.slice(-1))[0]?.type, 'search')
})

scenario('a flag edited before the caret stays text; pasted flags are all chipped', () => {
  const d = new Driver()
  const parse = flagParse([':type pdf', ':in C:\\x'])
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
    answer: null,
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
    answer: null,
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
    answer: null,
  }))
  assert.deepEqual(notices(d.state), [{ kind: 'error', message: ':modified >=2026-: invalid date' }])
  assert.equal(settleDelay(d.state), null, 'settled once')
  d.type('report :modified >=2026-0', parse)
  assert.equal(d.state.settled, false)
  assert.equal(settleDelay(d.state), SETTLE_MS)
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
  const e = new Driver()
  const parse = flagParse([':exact'])
  e.type('report :exact', parse)
  e.parsed(e.send({ type: 'tab' }), parse)
  assert.deepEqual(e.state.chips, [':exact'])
  assert.equal(e.state.text, 'report ')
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

const ANSWERS: Readonly<Record<string, string>> = { '2*21': '42', '3*21': '63' }

function calcParse(full: string): ParseView {
  const trimmed = full.trim()
  const alone = trimmed.endsWith('=')
  const value = ANSWERS[alone ? trimmed.slice(0, -1).trim() : trimmed]
  if (value === undefined) return plainParse(full)
  if (!alone) return { ...plainParse(full), answer: { value, ghost: ` = ${value}` } }
  return { status: 'nothing', flags: [], notes: [], completion: null, answer: { value, ghost: ` ${value}` } }
}

const copies = (effects: Effect[]) => effects.filter((e) => e.type === 'copyAnswer').map((e) => ('value' in e ? e.value : ''))

function copyOf(effects: Effect[]): number {
  const copy = effects.find((e) => e.type === 'copyAnswer')
  if (copy === undefined || copy.type !== 'copyAnswer') throw new Error('expected a copy of the answer')
  return copy.epoch
}

scenario('an answer shows beside the search, and Tab puts it in the box', () => {
  const d = new Driver()
  assert.equal(searches(d.type('2*21', calcParse)).length, 1, 'the text is searched as typed')
  assert.equal(ghost(d.state), ' = 42')
  assert.equal(shownAnswer(d.state)?.value, '42')
  d.ok(d.seq, A)
  assert.equal(announcement(d.state), '= 42 3 results')
  assert.deepEqual(opens(d.send({ type: 'enter' })), [A[0]], 'the Open key still opens the row')
  assert.deepEqual(d.send({ type: 'input', text: '2*21', caret: 2 }), [], 'moving the caret parses nothing')
  assert.equal(ghost(d.state), ' = 42', 'the answer stays wherever the caret is')
  assert.equal(shownAnswer(d.state)?.value, '42')
  const caret = d.state.signals.caret
  const effects = d.send({ type: 'tab' })
  assert.equal(d.state.text, '42')
  assert.equal(d.state.signals.caret, caret + 1, 'the caret goes to the end')
  assert.deepEqual(effects, [{ type: 'parse', text: '42', seq: d.state.lastParse, settled: false }])
})

scenario('a calculation alone searches nothing and the Open key copies its answer', () => {
  const d = new Driver()
  d.send({ type: 'shown' })
  assert.equal(searches(d.type('2*21=', calcParse)).length, 0)
  assert.equal(viewOf(d.state), 'bar')
  assert.equal(ghost(d.state), ' 42')
  assert.equal(announcement(d.state), '= 42')
  const effects = d.send({ type: 'enter' })
  assert.deepEqual(copies(effects), ['42'])
  assert.deepEqual(d.send({ type: 'copied', epoch: copyOf(effects) }), [{ type: 'hide' }])
  assert.deepEqual(d.send({ type: 'reveal' }), [], 'the other keys do nothing on a calculation')
  assert.deepEqual(d.send({ type: 'copyPath' }), [])
})

scenario('an Enter pressed before a calculation parses copies it, whatever the old search answers', () => {
  const late = (old: (d: Driver, seq: number) => void) => {
    const d = new Driver()
    d.type('2*21', calcParse)
    const seq = d.seq
    const typed = d.send({ type: 'input', text: '2*21=' })
    d.send({ type: 'enter' })
    const before = d.effects.length
    old(d, seq)
    assert.notEqual(d.state.deferredEnter, null, 'the old reply leaves the Enter to the parse')
    const effects = d.parsed(typed, calcParse)
    assert.deepEqual(copies(effects), ['42'])
    assert.deepEqual(opens(d.effects.slice(before)), [])
  }
  late((d, seq) => d.ok(seq, ['C:\\2x21.txt']))
  late((d, seq) => d.reply(seq, { status: 'empty' }))
  late((d, seq) => d.reply(seq, FAILED.failed))
  const d = new Driver()
  d.type('2*21', calcParse)
  const seq = d.seq
  const typed = d.send({ type: 'input', text: '2*21=' })
  d.send({ type: 'enter' })
  assert.deepEqual(copies(d.parsed(typed, calcParse)), ['42'])
  assert.deepEqual(opens(d.ok(seq, ['C:\\2x21.txt'])), [], 'a reply after the parse is not awaited')
})

const MONEY = '100 usd in eur='

function moneyParse(converting: () => boolean): (full: string) => ParseView {
  return (full) => {
    if (full.trim() !== MONEY) return calcParse(full)
    if (!converting()) return plainParse(full)
    return { status: 'nothing', flags: [], notes: [], completion: null, answer: { value: '93.42 EUR', ghost: ' 93.42 EUR' } }
  }
}

scenario('switching currency conversion re-reads the text: a currency answer goes or comes, a calculation stays', () => {
  let converting = true
  const parse = moneyParse(() => converting)
  const d = new Driver()
  d.send({ type: 'shown' })
  assert.equal(searches(d.type(MONEY, parse)).length, 0)
  assert.equal(ghost(d.state), ' 93.42 EUR')
  converting = false
  const again = d.parsed(d.send({ type: 'reparse' }), parse)
  assert.equal(ghost(d.state), null, 'the answer goes at once, with no edit')
  assert.equal(shownAnswer(d.state), null)
  assert.equal(searches(again).length, 1, 'the text is searched instead')
  assert.deepEqual(copies(d.send({ type: 'enter' })), [], 'the Open key copies nothing')
  assert.deepEqual(copies(d.send({ type: 'tab' })), [])
  assert.equal(d.state.text, MONEY, 'Tab puts nothing in the box')
  const calc = new Driver()
  calc.send({ type: 'shown' })
  calc.type('2*21=', parse)
  calc.parsed(calc.send({ type: 'reparse' }), parse)
  assert.equal(ghost(calc.state), ' 42', 'a calculation keeps its answer')
  assert.deepEqual(copies(calc.send({ type: 'enter' })), ['42'])
  assert.deepEqual(new Driver().send({ type: 'reparse' }), [], 'nothing typed, nothing parsed')
})

scenario('a currency re-read keeps the rows, and an Enter meanwhile opens the selected row only if it is still there', () => {
  const FIRST = 'C:\\first.txt'
  const SECOND = 'C:\\second.txt'
  const run = (retried: string[]) => {
    const d = new Driver()
    d.send({ type: 'shown' })
    d.type('report')
    d.ok(d.seq, [FIRST, SECOND], false, [], true)
    d.send({ type: 'move', delta: 1 })
    d.retry()
    const retry = d.seq
    const reparse = d.send({ type: 'reparse' })
    d.send({ type: 'enter' })
    const effects = [...d.ok(retry, retried, false, [], true), ...d.parsed(reparse)]
    assert.equal(searches(effects).length, 0, 'the same query is not searched again')
    return opens(effects)
  }
  assert.deepEqual(run([FIRST, SECOND]), [SECOND])
  assert.deepEqual(run([SECOND, FIRST]), [SECOND], 'the selection follows its file')
  assert.deepEqual(run([FIRST]), [], 'nothing opens when the selected file went away')

  const typed = new Driver()
  typed.type('report')
  typed.ok(typed.seq, A)
  typed.send({ type: 'move', delta: 1 })
  const edit = typed.send({ type: 'input', text: 'report ' })
  typed.send({ type: 'enter' })
  assert.deepEqual(opens(typed.parsed(edit)), [A[1]], 'an edit that keeps the query opens the selected row')
})

scenario('an Enter pressed while the switch changes what it does is dropped, not redirected', () => {
  for (const options of ['none', 'before', 'after']) {
    const refresh = (d: Driver, when: string) => (options === when ? d.send({ type: 'optionsChanged', generation: 1 }) : [])
    const switched = (d: Driver) => [...refresh(d, 'before'), ...d.send({ type: 'reparse' }), ...refresh(d, 'after')]
    let converting = true
    const parse = moneyParse(() => converting)
    const off = new Driver()
    off.send({ type: 'shown' })
    off.type(MONEY, parse)
    converting = false
    const effects = switched(off)
    off.send({ type: 'enter' })
    const searched = off.parsed(effects, parse)
    assert.equal(searches(searched).length, 1, `off (${options}): the text is searched`)
    assert.deepEqual(opens(off.ok(off.seq, ['C:\\100 usd in eur.txt'])), [], `off (${options}): no file opens`)
    assert.deepEqual(copies(off.effects), [], `off (${options}): nothing is copied`)

    converting = false
    const on = new Driver()
    on.send({ type: 'shown' })
    on.type(MONEY, parse)
    on.ok(on.seq, ['C:\\100 usd in eur.txt'])
    converting = true
    const again = switched(on)
    on.send({ type: 'enter' })
    const answered = on.parsed(again, parse)
    assert.equal(ghost(on.state), ' 93.42 EUR', `on (${options}): the answer is back`)
    assert.deepEqual([...copies(answered), ...opens(answered)], [], `on (${options}): nothing is copied or opened`)
  }

  const edit = new Driver()
  edit.send({ type: 'shown' })
  edit.type('2*21=', calcParse)
  const typed = edit.send({ type: 'input', text: '3*21=' })
  const reparse = edit.send({ type: 'reparse' })
  edit.send({ type: 'enter' })
  assert.deepEqual(copies(edit.parsed([...typed, ...reparse], calcParse)), ['63'], 'an Enter that still copies is kept')
})

scenario('an Enter typed ahead opens a row of the new search, not of the one before', () => {
  const d = new Driver()
  d.type('a')
  const seq = d.seq
  const typed = d.send({ type: 'input', text: 'ab' })
  d.send({ type: 'enter' })
  assert.deepEqual(opens(d.ok(seq, A)), [])
  d.parsed(typed)
  assert.deepEqual(opens(d.ok(d.seq, AB)), [AB[0]])
})

scenario('a copy that ends after the text changed or the window hid does nothing', () => {
  const d = new Driver()
  d.send({ type: 'shown' })
  d.type('2*21=', calcParse)
  const first = copyOf(d.send({ type: 'enter' }))
  d.type('3*21=', calcParse)
  assert.deepEqual(d.send({ type: 'copied', epoch: first }), [])
  d.send({ type: 'actionFailed', epoch: first, message: 'held' })
  assert.equal(d.state.actionError, null)
  assert.equal(viewOf(d.state), 'bar')
  const second = copyOf(d.send({ type: 'enter' }))
  d.send({ type: 'hidden' })
  d.send({ type: 'shown' })
  assert.deepEqual(d.send({ type: 'copied', epoch: second }), [])
  d.send({ type: 'actionFailed', epoch: second, message: 'held' })
  assert.equal(d.state.actionError, null)
})

scenario('a copy that fails shows its reason under the bar', () => {
  const d = new Driver()
  d.send({ type: 'shown' })
  d.type('2*21=', calcParse)
  const epoch = copyOf(d.send({ type: 'enter' }))
  assert.deepEqual(d.send({ type: 'actionFailed', epoch, message: 'another program is using the clipboard' }), [
    { type: 'setView', view: 'results' },
  ])
  assert.deepEqual(notices(d.state), [{ kind: 'error', message: 'another program is using the clipboard' }])
  d.type('3*21=', calcParse)
  assert.equal(viewOf(d.state), 'bar', 'typing clears it')
})

scenario('the fatal screen wins over a calculation, typed or waiting for its parse', () => {
  const d = downOnShow()
  d.send({ type: 'gate', session: d.state.session })
  d.type('2*21=', calcParse)
  assert.equal(viewOf(d.state), 'alert')
  assert.deepEqual(copies(d.send({ type: 'enter' })), [], 'the Open key retries instead')
  const e = new Driver()
  e.send({ type: 'shown' })
  e.type('2*21', calcParse)
  const typed = e.send({ type: 'input', text: '2*21=' })
  e.send({ type: 'enter' })
  e.reply(e.seq, FAILED.not_running)
  e.send({ type: 'gate', session: e.state.session })
  assert.equal(viewOf(e.state), 'alert')
  const effects = e.parsed(typed, calcParse)
  assert.deepEqual(copies(effects), [])
  assert.equal(e.state.deferredEnter, null, 'the Enter is dropped')
  assert.equal(viewOf(e.state), 'alert')
})

scenario('a calculation drops an Enter the fatal screen took, with the same empty key', () => {
  const d = new Driver()
  d.send({ type: 'shown' })
  d.type('2*21=', calcParse)
  const typed = d.send({ type: 'input', text: '3*21=' })
  d.send({ type: 'enter' })
  assert.notEqual(d.state.deferredEnter, null)
  d.send(down(d.state.lastProbe))
  d.send({ type: 'gate', session: d.state.session })
  assert.equal(viewOf(d.state), 'alert')
  assert.deepEqual(copies(d.parsed(typed, calcParse)), [])
  assert.equal(d.state.deferredEnter, null, 'the Enter is dropped')
  d.send({ type: 'retry' })
  d.send({ type: 'service', probe: { seq: d.state.lastProbe, state: 'ok' } })
  assert.equal(viewOf(d.state), 'bar')
  const again = d.send({ type: 'optionsChanged', generation: 1 })
  assert.deepEqual(copies(d.parsed(again, calcParse)), [], 'a later parse copies nothing nobody asked for')
})

scenario('parent paths and the middle-ellipsis split', () => {
  assert.equal(parentPath('C:\\Users\\me\\a.txt'), 'C:\\Users\\me')
  assert.equal(parentPath('C:\\a.txt'), 'C:\\')
  assert.equal(parentPath('C:\\'), '', 'a drive root has none')
  assert.equal(parentPath('C:\\Users\\'), 'C:\\')
  assert.equal(parentPath('\\\\server\\share\\a.txt'), '\\\\server\\share')
  assert.equal(parentPath('C:\\odd\u{10F000}\\a.txt'), 'C:\\odd\uFFFD', 'what is not Unicode is shown as U+FFFD')
  assert.equal(parentPath('/home/me/a.txt', true), '/home/me')
  assert.equal(parentPath('/home/me/', true), '/home')
  assert.equal(parentPath('/etc', true), '/')
  assert.equal(parentPath('/', true), '', 'the root has none')
  assert.equal(parentPath('/home/a\\b.txt', true), '/home', 'on Linux a backslash belongs to the name')
  assert.deepEqual(splitForEllipsis('/home/me/a\\b', true), { head: '/home/me', tail: '/a\\b' })
  assert.deepEqual(splitForEllipsis('/', true), { head: '/', tail: '' })
  assert.deepEqual(splitForEllipsis('C:\\Users\\me'), { head: 'C:\\Users', tail: '\\me' })
  assert.deepEqual(splitForEllipsis('C:\\'), { head: 'C:\\', tail: '' })
  assert.deepEqual(splitForEllipsis('C:\\Users'), { head: 'C:', tail: '\\Users' })
})

scenario('changed options search the same text again and drop the answer in flight', () => {
  const d = new Driver()
  d.type('report')
  const old = d.seq
  const parses = d.send({ type: 'optionsChanged', generation: 1 })
  assert.equal(parses.length, 1)
  assert.equal(parses[0].type, 'parse')
  assert.equal(d.state.awaiting, null)
  d.ok(old, A)
  assert.deepEqual(d.paths, [], 'the old answer is dropped')
  const sent = searches(d.parsed(parses))
  assert.equal(sent.length, 1, 'the same text searches again')
  d.reply(d.seq, { status: 'ok', generation: 1, entries: [entry(AB[0])], complete: true, warnings: [], indexing: false, conditions: [] })
  assert.deepEqual(d.paths, [AB[0]])
  assert.deepEqual(d.send({ type: 'optionsChanged', generation: 1 }), [], 'a generation is taken once')
})

scenario('changed options with nothing typed only remember the generation', () => {
  const d = new Driver()
  assert.deepEqual(d.send({ type: 'optionsChanged', generation: 3 }), [])
  assert.equal(d.state.generation, 3)
  assert.equal(viewOf(d.state), 'bar')
})

scenario('an answer from older options is not shown and the search is sent again', () => {
  const d = new Driver()
  d.send({ type: 'optionsChanged', generation: 2 })
  d.type('report')
  const seq = d.seq
  const again = d.reply(seq, { status: 'ok', generation: 1, entries: [entry(A[0])], complete: true, warnings: [], indexing: false, conditions: [] })
  assert.deepEqual(d.paths, [])
  assert.equal(searches(again).length, 1)
  assert.notEqual(d.seq, seq)
})

console.log('all search checks passed')
