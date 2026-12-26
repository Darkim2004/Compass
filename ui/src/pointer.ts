let last: { x: number; y: number } | null = null

export function forgetPointer(): void {
  last = null
}

// Engines tell of a move when what is under a still pointer changes.
export function pointerMoved(event: { screenX: number; screenY: number }): boolean {
  const before = last
  last = { x: event.screenX, y: event.screenY }
  return before !== null && (before.x !== last.x || before.y !== last.y)
}
