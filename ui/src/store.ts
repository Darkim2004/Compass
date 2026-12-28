import * as api from './api'
import { surfaceDriver } from './surface'
import { surfacePort } from './surfacePage'
import { holdSuper, keepTyped } from './platform'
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
import type { IndexEffect, IndexEvent } from './indexPage.ts'
import type { WindowView } from './types'

let state = initialState()
let settings = initialSettings()
const listeners = new Set<() => void>()
const settingsListeners = new Set<() => void>()
let retryTimer: number | undefined
let settleTimer: number | undefined
let gateTimer: number | undefined
let indexTimer: number | undefined
let settleView: SearchState['view'] = null
let sentView: WindowView | null = null
const copiesInOrder = createSerial()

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

export function cancelDrag(press: number): void {
  api.dragCancel(press)
  dispatch({ type: 'dragEnded', press })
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
          dispatch({ type: 'parsed', seq, view: { ...plan, flags: [], notes: [], completion: null, answer: null } })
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
    case 'drag': {
      const { epoch, press } = effect
      api
        .drag(press, effect.path, effect.query)
        .catch((error: unknown) => {
          dispatch({ type: 'actionFailed', epoch, message: api.errorMessage(error) })
        })
        .finally(() => dispatch({ type: 'dragEnded', press }))
      return
    }
    case 'dragCancel':
      api.dragCancel(effect.press)
      return
    case 'copyAnswer': {
      const { epoch, value } = effect
      void copiesInOrder(async () => {
        if (state.actionEpoch !== epoch) return
        try {
          await api.copyText(value)
          dispatch({ type: 'copied', epoch })
        } catch (error: unknown) {
          dispatch({ type: 'actionFailed', epoch, message: api.errorMessage(error) })
        }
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
        .then((answer) => dispatchSettings({ type: 'recordAnswer', attempt, allowed: answer.recording, view: answer.view }))
        .catch(settingsFailed)
      return
    }
    case 'taken':
      inOrder(() => api.settingsTaken(effect.session, effect.field, effect.hotkey, effect.virtualKey))
        .then((view) => {
          if (view !== null) dispatchSettings({ type: 'view', view })
        })
        .catch(api.warnOnce)
      return
    case 'refreshView':
      inOrder(() => api.settingsView(effect.session))
        .then((view) => {
          if (view !== null) dispatchSettings({ type: 'view', view })
        })
        .catch(api.warnOnce)
      return
    case 'setHotkey':
      inOrder(() => api.settingsSetHotkey(effect.session, effect.hotkey))
        .then((view) => dispatchSettings({ type: 'view', view }))
        .catch(settingsFailed)
      return
    case 'startConfirm': {
      const { until } = effect
      window.setTimeout(() => dispatchSettings({ type: 'confirmExpired', until }), effect.ms)
      return
    }
    case 'clearHistory': {
      const { id } = effect
      api
        .clearHistory()
        .then(() => dispatchSettings({ type: 'cleared', id, error: null }))
        .catch((error: unknown) => dispatchSettings({ type: 'cleared', id, error: api.errorMessage(error) }))
      return
    }
    case 'checkUpdates': {
      const { id } = effect
      api
        .checkUpdates()
        .then((outcome) => dispatchSettings({ type: 'checked', id, outcome }))
        .catch((error: unknown) =>
          dispatchSettings({ type: 'checked', id, outcome: { outcome: 'failed', message: api.errorMessage(error) } }),
        )
      return
    }
    case 'install': {
      const { id, version } = effect
      // It takes its turn and does not hold the next ones: the question for a password can stay open.
      inOrder(async () => {
        api
          .installUpdate(version)
          .then(() => dispatchSettings({ type: 'installed', id, error: null }))
          .catch((error: unknown) => dispatchSettings({ type: 'installed', id, error: api.errorMessage(error) }))
      }).catch(settingsFailed)
      return
    }
    case 'updateStatus':
      askUpdateStatus()
      return
    case 'index':
      runIndex(effect.effect)
      return
    case 'openFile':
      api.openSettingsFile()
      return
    case 'openLogs': {
      const { visit } = effect
      api
        .openLogFolder()
        .catch((error: unknown) => dispatchSettings({ type: 'logsFailed', visit, message: api.errorMessage(error) }))
      return
    }
  }
}

function runIndex(effect: IndexEffect): void {
  switch (effect.type) {
    case 'ask': {
      const { id } = effect
      api
        .indexStatus()
        .catch((error: unknown) => ({ state: 'failed' as const, message: api.errorMessage(error) }))
        .then((answer) => dispatchIndex({ type: 'answered', id, answer, now: Math.floor(Date.now() / 1000) }))
      return
    }
    case 'wait': {
      const { id } = effect
      window.clearTimeout(indexTimer)
      indexTimer = window.setTimeout(() => dispatchIndex({ type: 'due', id }), effect.ms)
      return
    }
    case 'name': {
      const { visit, drives } = effect
      api
        .driveNames(effect.paths)
        .then((names) => dispatchIndex({ type: 'named', visit, drives, names }))
        .catch(api.warnOnce)
      return
    }
    case 'copy': {
      const { id } = effect
      copiesInOrder(() => api.copyText(effect.text))
        .then(() => dispatchIndex({ type: 'copied', id, error: null }))
        .catch((error: unknown) => dispatchIndex({ type: 'copied', id, error: api.errorMessage(error) }))
      return
    }
  }
}

function dispatchIndex(event: IndexEvent): void {
  dispatchSettings({ type: 'index', event })
}

function askUpdateStatus(): void {
  api
    .updateStatus()
    .then((snapshot) => dispatchSettings({ type: 'updates', snapshot }))
    .catch(api.warnOnce)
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
  let appliedLook = -1
  let appliedSurface = -1
  const drive = surfaceDriver(surfacePort(api.surfacePainted))
  const applySurface = (surface: api.Surface) => {
    if (surface.serial <= appliedSurface) return
    appliedSurface = surface.serial
    drive(surface)
  }
  const applyNewer = (appearance: api.Appearance) => {
    if (appearance.seq <= appliedLook) return
    appliedLook = appearance.seq
    onAppearance(appearance)
  }
  const { detach, ready } = api.subscribe({
    appearance: applyNewer,
    shown: () => dispatch({ type: 'shown' }),
    hidden: () => {
      dispatchSettings({ type: 'hidden' })
      dispatch({ type: 'hidden' })
    },
    results: (reply) => dispatch({ type: 'reply', reply }),
    service: (probe) => dispatch({ type: 'service', probe }),
    options: (generation) => dispatch({ type: 'optionsChanged', generation }),
    reparse: () => dispatch({ type: 'reparse' }),
    updates: (snapshot) => dispatchSettings({ type: 'updates', snapshot }),
    hotkeyRecorded: (recorded) => dispatchSettings({ type: 'delivered', recorded }),
    keys: (snapshot) => dispatchSettings({ type: 'keys', snapshot }),
    superKey: holdSuper,
    typed: keepTyped,
    surface: applySurface,
  })
  // Asked once every listener is in place, so nothing published meanwhile is lost.
  void ready.then(() => {
    askUpdateStatus()
    api
      .windowKeys()
      .then((snapshot) => dispatchSettings({ type: 'keys', snapshot }))
      .catch(api.warnOnce)
    api.appearance().then(applyNewer).catch(api.warnOnce)
    api.surface().then(applySurface).catch(api.warnOnce)
    // A launcher started hidden gets no event to say so.
    api
      .windowVisible()
      .then((visible) => {
        if (!visible && state.session === 0) dispatch({ type: 'hidden' })
      })
      .catch(api.warnOnce)
  })
  syncView()
  return detach
}
