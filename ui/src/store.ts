// The one search state of the page: holds it, runs the effects the state
// machine asks for, and keeps the retry timer. Components read it through
// `useSyncExternalStore`; handlers call `dispatch`, so none of them closes
// over stale state.

import * as api from './api'
import {
  initialState,
  retryDelay,
  settleDelay,
  step,
  viewOf,
  type Effect,
  type SearchEvent,
  type SearchState,
} from './search'

let state = initialState()
const listeners = new Set<() => void>()
let retryTimer: number | undefined
let settleTimer: number | undefined
let gateTimer: number | undefined
/** The parse the settle timer was armed for. */
let settleView: SearchState['view'] = null

export function getState(): SearchState {
  return state
}

export function subscribe(listener: () => void): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

export function dispatch(event: SearchEvent): void {
  const next = step(state, event)
  const changed = next.state !== state
  state = next.state
  // The search leaves before React hears of the change.
  next.effects.forEach(run)
  syncRetry()
  syncSettle()
  if (changed) [...listeners].forEach((listener) => listener())
}

/**
 * The input's change handler, with its caret when known; the measuring hook
 * types through it too.
 */
export function changeText(text: string, caret: number | null = null): void {
  dispatch({ type: 'input', text, caret })
}

function run(effect: Effect): void {
  switch (effect.type) {
    case 'parse': {
      const { seq, text } = effect
      api
        .parse(text, effect.settled)
        .then((view) => dispatch({ type: 'parsed', seq, view }))
        .catch((error: unknown) => {
          // Without the parse the text is still searched as it is, so that
          // the search reports what is wrong.
          api.warnOnce(error)
          const plain = text.trim()
          const plan = plain === '' ? { status: 'nothing' as const } : { status: 'search' as const, key: plain }
          dispatch({ type: 'parsed', seq, view: { ...plan, flags: [], notes: [], completion: null } })
        })
      return
    }
    case 'search': {
      const { seq } = effect
      // A command that fails outright would leave the query pending for ever.
      api.search(effect.text, seq, effect.settled).catch((error: unknown) => {
        api.warnOnce(error)
        dispatch({ type: 'reply', reply: { seq, status: 'failed', message: api.errorMessage(error) } })
      })
      return
    }
    case 'probe': {
      const { seq } = effect
      // A command that fails outright would leave the probe outstanding for
      // ever. It is answered as reachable: it proved nothing, and a search
      // still finds out.
      api.probe(seq).catch((error: unknown) => {
        api.warnOnce(error)
        dispatch({ type: 'service', probe: { seq, state: 'ok' } })
      })
      return
    }
    case 'startGate': {
      // One timer per show; a gate for an older session is ignored by the state.
      window.clearTimeout(gateTimer)
      const { session } = effect
      gateTimer = window.setTimeout(() => dispatch({ type: 'gate', session }), effect.ms)
      return
    }
    case 'setView':
      api.setView(effect.view)
      return
    case 'hide':
      api.hide()
      return
    case 'open':
    case 'reveal':
    case 'copyPath': {
      const { epoch } = effect
      api[effect.type](effect.path, effect.query).catch((error: unknown) => {
        dispatch({ type: 'actionFailed', epoch, message: api.errorMessage(error) })
      })
      return
    }
  }
}

// The timer runs from a reply that asks for a retry, not on a fixed beat: a
// request that takes its whole deadline is not overtaken by the next one.
// Every search clears it (nothing is wanted while a reply is outstanding),
// so it is always armed with the delay the latest reply set.
function syncRetry(): void {
  const delay = retryDelay(state)
  if (delay !== null && retryTimer === undefined) {
    retryTimer = window.setTimeout(() => {
      retryTimer = undefined
      dispatch({ type: 'retry' })
    }, delay)
  } else if (delay === null && retryTimer !== undefined) {
    window.clearTimeout(retryTimer)
    retryTimer = undefined
  }
}

// The pause after a draft flag (issue #61): armed once for each parse that
// leaves a draft with a problem, and dropped when the text changes.
function syncSettle(): void {
  const delay = settleDelay(state)
  if (delay === null || state.view !== settleView) {
    window.clearTimeout(settleTimer)
    settleTimer = undefined
    settleView = null
  }
  if (delay !== null && settleTimer === undefined) {
    settleView = state.view
    settleTimer = window.setTimeout(() => {
      settleTimer = undefined
      dispatch({ type: 'settle' })
    }, delay)
  }
}

/**
 * Connects the state to the shell's events and tells the shell which size
 * the page is in. The result disconnects.
 */
export function connect(onAppearance: (appearance: api.Appearance) => void): () => void {
  const detach = api.subscribe({
    appearance: onAppearance,
    shown: () => dispatch({ type: 'shown' }),
    hidden: () => dispatch({ type: 'hidden' }),
    results: (reply) => dispatch({ type: 'reply', reply }),
    service: (probe) => dispatch({ type: 'service', probe }),
  })
  // The appearance event may have fired before the listener existed.
  api.appearance().then(onAppearance).catch(api.warnOnce)
  // After a reload the shell may still hold the size of the previous page.
  api.setView(viewOf(state))
  return detach
}
