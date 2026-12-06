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
          api.warnOnce(error)
          const plain = text.trim()
          const plan = plain === '' ? { status: 'nothing' as const } : { status: 'search' as const, key: plain }
          dispatch({ type: 'parsed', seq, view: { ...plan, flags: [], notes: [], completion: null } })
        })
      return
    }
    case 'search': {
      const { seq } = effect
      api.search(effect.text, seq, effect.settled).catch((error: unknown) => {
        api.warnOnce(error)
        dispatch({ type: 'reply', reply: { seq, status: 'failed', message: api.errorMessage(error) } })
      })
      return
    }
    case 'probe': {
      const { seq } = effect
      api.probe(seq).catch((error: unknown) => {
        api.warnOnce(error)
        dispatch({ type: 'service', probe: { seq, state: 'ok' } })
      })
      return
    }
    case 'startGate': {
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

export function connect(onAppearance: (appearance: api.Appearance) => void): () => void {
  const detach = api.subscribe({
    appearance: onAppearance,
    shown: () => dispatch({ type: 'shown' }),
    hidden: () => dispatch({ type: 'hidden' }),
    results: (reply) => dispatch({ type: 'reply', reply }),
    service: (probe) => dispatch({ type: 'service', probe }),
  })
  api.appearance().then(onAppearance).catch(api.warnOnce)
  api.setView(viewOf(state))
  return detach
}
