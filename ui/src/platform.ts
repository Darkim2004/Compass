export const LINUX = /Linux/.test(globalThis.navigator?.userAgent ?? '')

// WebKitGTK says nothing of the Super key, so the launcher tells of it before the key pressed with it.
let superHeld = false

export function holdSuper(held: boolean): void {
  superHeld = held
}

export function isSuperHeld(): boolean {
  return superHeld
}
