// The one search state of the page: holds it, runs the effects the state
// machine asks for, and keeps the retry timer. Components read it through
// `useSyncExternalStore`; handlers call `dispatch`, so none of them closes
// over stale state.

import * as api from './api'
import {
  initialState,
  isExpanded,
  step,
  wantsRetry,
  type Effect,
  type SearchEvent,
  type SearchState,
} from './search'

const RETRY_MS = 1000

let state = initialState()
const listeners = new Set<() => void>()
let retryTimer: number | undefined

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
  if (changed) [...listeners].forEach((listener) => listener())
}

/** The input's change handler; the measuring hook types through it too. */
export function changeText(text: string): void {
  dispatch({ type: 'input', text })
}

function run(effect: Effect): void {
  switch (effect.type) {
    case 'search': {
      const { seq } = effect
      // A command that fails outright would leave the query pending for ever.
      api.search(effect.text, seq).catch((error: unknown) => {
        api.warnOnce(error)
        dispatch({ type: 'reply', reply: { seq, status: 'failed', message: api.errorMessage(error) } })
      })
      return
    }
    case 'setExpanded':
      api.setExpanded(effect.expanded)
      return
    case 'hide':
      api.hide()
      return
    case 'open':
    case 'reveal':
    case 'copyPath': {
      const { epoch } = effect
      api[effect.type](effect.path).catch((error: unknown) => {
        dispatch({ type: 'actionFailed', epoch, message: api.errorMessage(error) })
      })
      return
    }
  }
}

// The timer runs from a reply that asks for a retry, not on a fixed beat: a
// request that takes its whole deadline is not overtaken by the next one.
function syncRetry(): void {
  const wanted = wantsRetry(state)
  if (wanted && retryTimer === undefined) {
    retryTimer = window.setTimeout(() => {
      retryTimer = undefined
      dispatch({ type: 'retry' })
    }, RETRY_MS)
  } else if (!wanted && retryTimer !== undefined) {
    window.clearTimeout(retryTimer)
    retryTimer = undefined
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
  })
  // The appearance event may have fired before the listener existed.
  api.appearance().then(onAppearance).catch(api.warnOnce)
  // After a reload the shell may still hold the size of the previous page.
  api.setExpanded(isExpanded(state))
  return detach
}
