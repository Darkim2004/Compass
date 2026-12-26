export const LINUX = /Linux/.test(globalThis.navigator?.userAgent ?? '')

// WebKitGTK says nothing of the Super key, so the launcher tells of it before the key pressed with it.
let superHeld = false

export function holdSuper(held: boolean): void {
  superHeld = held
}

export function isSuperHeld(): boolean {
  return superHeld
}

// The character of the last key pressed with a modifier, by itself: empty for an accent that waits
// for a letter, null where the launcher tells nothing.
let typed: string | null = null

export function keepTyped(character: string | null): void {
  typed = character
}

export function lastTyped(): string | null {
  return typed
}
