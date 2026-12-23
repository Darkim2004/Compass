// CSS pixels, which are logical pixels on the screen.
export const DRAG_DISTANCE = 8

interface Press {
  readonly id: number
  readonly path: string
  readonly x: number
  readonly y: number
  dragging: boolean
}

export interface DragStart {
  readonly press: number
  readonly path: string
}

export function createGesture(seed: number) {
  let last = seed
  let press: Press | null = null
  let dragged = false

  // The press whose drag the host was asked for and may not have started yet.
  function release(): number | null {
    const asked = press?.dragging ? press.id : null
    press = null
    return asked
  }

  return {
    press(path: string | null, x: number, y: number): number | null {
      const stale = release()
      dragged = false
      if (path !== null) {
        last += 1
        press = { id: last, path, x, y, dragging: false }
      }
      return stale
    },
    move(x: number, y: number): DragStart | null {
      if (press === null || press.dragging || Math.hypot(x - press.x, y - press.y) <= DRAG_DISTANCE) return null
      press.dragging = true
      dragged = true
      return { press: press.id, path: press.path }
    },
    release,
    // A press that became a drag is no click, even when the button comes up over its row.
    swallowsClick: () => dragged,
  }
}
