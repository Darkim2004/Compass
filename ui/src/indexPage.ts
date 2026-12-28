import { hasFileSystem } from './indexStatus.ts'
import type { DriveName, IndexStatus, Volume } from './types'

export const REFRESH_MS = 2000

export type Up = Extract<IndexStatus, { state: 'up' }>

export interface IndexPage {
  readonly open: boolean
  readonly visit: number
  readonly ids: number
  readonly asking: { readonly id: number; readonly wanted: boolean } | null
  readonly waiting: number | null
  readonly paused: boolean
  readonly answer: IndexStatus | null
  readonly answeredAt: number
  readonly last: Up | null
  readonly names: readonly DriveName[] | null
  readonly drives: string
  readonly chosen: string | null
  readonly expanded: string | null
  readonly copy: { readonly id: number; readonly pending: boolean; readonly error: string | null } | null
}

export type IndexEvent =
  | { type: 'enter' }
  | { type: 'leave' }
  | { type: 'answered'; id: number; answer: IndexStatus; now: number }
  | { type: 'due'; id: number }
  | { type: 'named'; visit: number; drives: string; names: readonly DriveName[] }
  | { type: 'choose'; path: string }
  | { type: 'toggle'; problem: string }
  | { type: 'pause' }
  | { type: 'resume' }
  | { type: 'copy'; text: string }
  | { type: 'copied'; id: number; error: string | null }

export type IndexEffect =
  | { type: 'ask'; id: number }
  | { type: 'wait'; id: number; ms: number }
  | { type: 'name'; visit: number; drives: string; paths: string[] }
  | { type: 'copy'; id: number; text: string }

export interface IndexStep {
  state: IndexPage
  effects: IndexEffect[]
}

const NO_DRIVES = '[]'

export function initialIndexPage(): IndexPage {
  return {
    open: false,
    visit: 0,
    ids: 0,
    asking: null,
    waiting: null,
    paused: false,
    answer: null,
    answeredAt: 0,
    last: null,
    names: null,
    drives: NO_DRIVES,
    chosen: null,
    expanded: null,
    copy: null,
  }
}

export function stepIndex(state: IndexPage, event: IndexEvent): IndexStep {
  switch (event.type) {
    case 'enter': {
      const fresh = { ...initialIndexPage(), visit: state.visit + 1, ids: state.ids, asking: unwanted(state) }
      return ask({ ...fresh, open: true })
    }
    case 'leave':
      return just({ ...initialIndexPage(), visit: state.visit, ids: state.ids, asking: unwanted(state) })
    case 'answered': {
      if (state.asking?.id !== event.id) return just(state)
      const free = { ...state, asking: null }
      return state.asking.wanted ? shown(free, event.answer, event.now) : ask(free)
    }
    case 'due':
      return state.waiting === event.id ? ask({ ...state, waiting: null }) : just(state)
    case 'named':
      if (event.visit !== state.visit || event.drives !== state.drives) return just(state)
      return just({ ...state, names: event.names })
    case 'choose':
      if (state.chosen === event.path) return just(state)
      return just({ ...state, chosen: event.path, expanded: null })
    case 'toggle':
      return just({ ...state, expanded: state.expanded === event.problem ? null : event.problem })
    case 'pause':
      if (!state.open || state.paused) return just(state)
      return just({ ...state, paused: true, waiting: null, asking: unwanted(state) })
    case 'resume':
      return state.paused ? ask({ ...state, paused: false }) : just(state)
    case 'copy': {
      if (!state.open || state.copy?.pending) return just(state)
      const id = state.ids + 1
      return {
        state: { ...state, ids: id, copy: { id, pending: true, error: null } },
        effects: [{ type: 'copy', id, text: event.text }],
      }
    }
    case 'copied':
      if (state.copy?.id !== event.id) return just(state)
      return just({ ...state, copy: { ...state.copy, pending: false, error: event.error } })
  }
}

function just(state: IndexPage): IndexStep {
  return { state, effects: [] }
}

function unwanted(state: IndexPage): IndexPage['asking'] {
  return state.asking === null ? null : { ...state.asking, wanted: false }
}

function ask(state: IndexPage): IndexStep {
  if (!state.open || state.paused || state.asking !== null) return just(state)
  const id = state.ids + 1
  return { state: { ...state, ids: id, asking: { id, wanted: true }, waiting: null }, effects: [{ type: 'ask', id }] }
}

function shown(state: IndexPage, answer: IndexStatus, now: number): IndexStep {
  const effects: IndexEffect[] = []
  let next: IndexPage = { ...state, answer, answeredAt: now }
  if (answer.state === 'up') {
    const named = namedDrives(answer.volumes)
    const drives = JSON.stringify(named.map((volume) => [volume.path, volume.state]))
    if (drives !== state.drives) {
      next = { ...next, drives }
      effects.push({ type: 'name', visit: state.visit, drives, paths: named.map((volume) => volume.path) })
    }
    next = { ...next, last: answer }
  }
  if (refreshes(answer)) {
    const id = next.ids + 1
    next = { ...next, ids: id, waiting: id }
    effects.push({ type: 'wait', id, ms: REFRESH_MS })
  }
  return { state: next, effects }
}

function namedDrives(volumes: readonly Volume[]): Volume[] {
  return volumes.filter((volume) => hasFileSystem(volume.path) && volume.state !== 'missing')
}

function refreshes(answer: IndexStatus): boolean {
  return answer.state !== 'up' || answer.indexing
}

export function canPause(state: IndexPage): boolean {
  return state.paused || (state.answer !== null && refreshes(state.answer))
}

export function shownStatus(state: IndexPage): Up | null {
  if (state.answer === null || state.answer.state === 'down') return null
  return state.answer.state === 'up' ? state.answer : state.last
}

export function chosenVolume(state: IndexPage): Volume | null {
  const volumes = shownStatus(state)?.volumes ?? []
  return volumes.find((volume) => volume.path === state.chosen) ?? volumes[0] ?? null
}
