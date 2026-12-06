import { emptyMessage, ghost, isStale, listedEntries, notices, retryDelay, viewOf, type SearchState } from './search'
import { changeText, getState, subscribe } from './store'

interface Sample {
  text: string
  ms: number
  status: string
  rows: number
}

declare global {
  interface Window {
    __compass?: {
      replay(texts: string[]): Promise<Sample[]>
      state(): unknown
    }
  }
}

const PAINT_TIMEOUT_MS = 5000

function afterPaint(): Promise<void> {
  return new Promise((resolve, reject) => {
    const guard = window.setTimeout(
      () => reject(new Error('no frame was painted (is the window hidden?)')),
      PAINT_TIMEOUT_MS,
    )
    // The frame callback runs just before the paint, a task queued from it just after.
    requestAnimationFrame(() => {
      const channel = new MessageChannel()
      channel.port1.onmessage = () => {
        window.clearTimeout(guard)
        channel.port1.close()
        resolve()
      }
      channel.port2.postMessage(null)
    })
  })
}

function measure(text: string): Promise<Sample> {
  return new Promise((resolve, reject) => {
    const start = performance.now()
    changeText(text)
    const typed = getState().full

    const outcome = (): { status: string; rows: number } | null => {
      const state = getState()
      if (state.full !== typed) return { status: 'superseded', rows: 0 }
      if (state.parsing !== null) return null
      if (state.key === '') return { status: 'empty', rows: 0 }
      if (state.awaiting !== null) return null
      const status = currentStatus(state)
      return status === null ? null : { status, rows: status === 'ok' ? (state.shown?.entries.length ?? 0) : 0 }
    }
    const finish = (result: { status: string; rows: number }) => {
      afterPaint().then(() => resolve({ text, ms: performance.now() - start, ...result }), reject)
    }

    const ready = outcome()
    if (ready !== null) {
      finish(ready)
      return
    }
    const unsubscribe = subscribe(() => {
      const result = outcome()
      if (result === null) return
      unsubscribe()
      finish(result)
    })
  })
}

async function replay(texts: string[]): Promise<Sample[]> {
  const samples: Sample[] = []
  for (const text of texts) samples.push(await measure(text))
  return samples
}

function currentStatus(state: SearchState): string | null {
  if (state.failure !== null && state.failure.revision === state.revision) return state.failure.status
  return state.shown !== null && state.shown.revision === state.revision ? 'ok' : null
}

function snapshot(): unknown {
  const state = getState()
  const view = viewOf(state)
  return {
    text: state.text,
    chips: state.chips,
    query: state.full.trim(),
    ghost: ghost(state),
    parsing: state.parsing !== null,
    revision: state.revision,
    session: state.session,
    visible: state.visible,
    view,
    expanded: view !== 'bar',
    pending: state.awaiting !== null || state.parsing !== null,
    rowsRevision: state.shown?.revision ?? null,
    status: currentStatus(state),
    rows: listedEntries(state).map((entry) => entry.path),
    stale: isStale(state),
    selected: state.selected,
    emptyRow: emptyMessage(state),
    notices: notices(state),
    service: state.service,
    fatalCode: state.fatal?.code ?? null,
    actionError: state.actionError,
    deferredEnter: state.deferredEnter !== null,
    seq: state.lastSeq,
    retryDelay: retryDelay(state),
  }
}

export function installMeasuringHook(): void {
  window.__compass = { replay, state: snapshot }
}
