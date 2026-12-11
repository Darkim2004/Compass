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
import {
  createSerial,
  initialSettings,
  isOpen,
  stepSettings,
  type SettingsEffect,
  type SettingsEvent,
  type SettingsState,
} from './settings'
import type { WindowView } from './types'

let state = initialState()
let settings = initialSettings()
const listeners = new Set<() => void>()
const settingsListeners = new Set<() => void>()
let retryTimer: number | undefined
let settleTimer: number | undefined
let gateTimer: number | undefined
let settleView: SearchState['view'] = null
let sentView: WindowView | null = null

export function getState(): SearchState {
  return state
}

export function getSettings(): SettingsState {
  return settings
}

export function subscribe(listener: () => void): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

export function subscribeSettings(listener: () => void): () => void {
  settingsListeners.add(listener)
  return () => {
    settingsListeners.delete(listener)
  }
}

export function windowView(): WindowView {
  return isOpen(settings) ? 'settings' : viewOf(state)
}

function syncView(): void {
  const view = windowView()
  if (view === sentView) return
  sentView = view
  api.setView(view)
}

export function dispatch(event: SearchEvent): void {
  const next = step(state, event)
  const changed = next.state !== state
  state = next.state
  // The search leaves before React hears of the change.
  next.effects.forEach(run)
  syncView()
  syncRetry()
  syncSettle()
  if (changed) [...listeners].forEach((listener) => listener())
}

export function dispatchSettings(event: SettingsEvent): void {
  const next = stepSettings(settings, event)
  const changed = next.state !== settings
  settings = next.state
  next.effects.forEach(runSettings)
  syncView()
  if (changed) [...settingsListeners].forEach((listener) => listener())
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

function settingsFailed(error: unknown): void {
  const message = api.errorMessage(error)
  dispatchSettings(message === api.STALE ? { type: 'stale' } : { type: 'failed', message })
}

const inOrder = createSerial()

function runSettings(effect: SettingsEffect): void {
  switch (effect.type) {
    case 'open': {
      const { request } = effect
      inOrder(api.settingsOpen)
        .then((view) => dispatchSettings({ type: 'opened', request, view }))
        .catch((error: unknown) => dispatchSettings({ type: 'openFailed', request, message: api.errorMessage(error) }))
      return
    }
    case 'edit':
      inOrder(() => api.settingsEdit(effect.session, effect.edit))
        .then((view) => dispatchSettings({ type: 'view', view }))
        .catch(settingsFailed)
      return
    case 'commit':
      inOrder(() => api.settingsCommit(effect.session))
        .then((view) => dispatchSettings({ type: 'view', view }))
        .catch(settingsFailed)
      return
    case 'close':
      inOrder(() => api.settingsClose(effect.session)).catch(settingsFailed)
      return
    case 'record': {
      const { attempt } = effect
      inOrder(() => api.settingsRecord(effect.session, effect.on, attempt))
        .then((allowed) => dispatchSettings({ type: 'recordAnswer', attempt, allowed }))
        .catch(settingsFailed)
      return
    }
    case 'setHotkey':
      inOrder(() => api.settingsSetHotkey(effect.session, effect.hotkey))
        .then((view) => dispatchSettings({ type: 'view', view }))
        .catch(settingsFailed)
      return
    case 'clearHistory':
      api.clearHistory()
      return
    case 'checkUpdates':
      api.checkUpdates()
      return
    case 'updateStatus':
      api
        .updateStatus()
        .then((status) => dispatchSettings({ type: 'updates', status }))
        .catch(api.warnOnce)
      return
    case 'openFile':
      api.openSettingsFile()
      return
    case 'openLogs':
      api.openLogFolder().catch(settingsFailed)
      return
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
    hidden: () => {
      dispatchSettings({ type: 'hidden' })
      dispatch({ type: 'hidden' })
    },
    results: (reply) => dispatch({ type: 'reply', reply }),
    service: (probe) => dispatch({ type: 'service', probe }),
    options: (generation) => dispatch({ type: 'optionsChanged', generation }),
    updates: (status) => dispatchSettings({ type: 'updates', status }),
    hotkeyRecorded: (recorded) => dispatchSettings({ type: 'delivered', recorded }),
  })
  api.appearance().then(onAppearance).catch(api.warnOnce)
  syncView()
  return detach
}
