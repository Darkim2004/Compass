import type { KeyboardEvent as ReactKeyboardEvent } from 'react'
import type { Chord, KeyPress } from './settings'
import { isSuperHeld, lastTyped } from './platform'

type AnyKeyboardEvent = KeyboardEvent | ReactKeyboardEvent

function nativeOf(event: AnyKeyboardEvent): KeyboardEvent {
  return 'nativeEvent' in event ? event.nativeEvent : event
}

export function keyPress(event: AnyKeyboardEvent): KeyPress {
  const native = nativeOf(event)
  return {
    keyCode: native.keyCode,
    ctrlKey: native.ctrlKey,
    altKey: native.altKey,
    shiftKey: native.shiftKey,
    metaKey: native.metaKey || isSuperHeld(),
    composing: native.isComposing,
    altGraph: native.getModifierState('AltGraph'),
  }
}

export function chordOf(event: AnyKeyboardEvent): Chord {
  const native = nativeOf(event)
  return { ...keyPress(event), code: native.code, key: native.key, types: lastTyped() }
}

export function modified(event: AnyKeyboardEvent): boolean {
  return event.ctrlKey || event.altKey || event.shiftKey || event.metaKey
}
