// `window.__compass`: the hook the keystroke-to-paint benchmark and outside
// tests drive the page with.

import { footerWarning, ghost, isExpanded, retryDelay } from './search'
import { changeText, getState, subscribe } from './store'

interface Sample {
  text: string
  /** From the change of the text to the paint of its reply. */
  ms: number
  /** The reply's status, `empty` for a collapse, `superseded` if another query took over. */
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

// A hidden window paints no frame; fail instead of timing nothing.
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
    // The text is parsed first (issue #60); its revision is known after.
    const typed = getState().full

    const outcome = (): { status: string; rows: number } | null => {
      const state = getState()
      if (state.full !== typed) return { status: 'superseded', rows: 0 }
      if (state.parsing !== null) return null
      if (!isExpanded(state)) return { status: 'empty', rows: 0 }
      const shown = state.shown
      if (state.awaiting !== null || shown === null || shown.revision !== state.revision) return null
      return { status: shown.status, rows: shown.entries.length }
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

function snapshot(): unknown {
  const state = getState()
  return {
    text: state.text,
    chips: state.chips,
    /** The chips and the input as searched, trimmed. */
    query: state.full.trim(),
    ghost: ghost(state),
    parsing: state.parsing !== null,
    revision: state.revision,
    session: state.session,
    visible: state.visible,
    expanded: isExpanded(state),
    pending: state.awaiting !== null || state.parsing !== null,
    rowsRevision: state.shown?.revision ?? null,
    status: state.shown?.status ?? null,
    rows: state.shown?.entries.map((entry) => entry.path) ?? [],
    selected: state.selected,
    statusRow: state.shown?.message ?? null,
    footerWarning: footerWarning(state)?.first ?? null,
    actionError: state.actionError,
    deferredEnter: state.deferredEnter !== null,
    seq: state.lastSeq,
    retryDelay: retryDelay(state),
  }
}

export function installMeasuringHook(): void {
  window.__compass = { replay, state: snapshot }
}
