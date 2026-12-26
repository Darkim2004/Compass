import { LINUX } from './platform.ts'

// Marks stand for what is not Unicode in a name (native.rs). Actions keep them; people get U+FFFD.
export function shown(text: string): string {
  return text.replace(/[\u{10F000}-\u{10F7FF}]/gu, '\uFFFD')
}

export function parentPath(path: string, linux = LINUX): string {
  if (linux) {
    const cut = path.replace(/\/+$/, '').lastIndexOf('/')
    return cut < 0 ? '' : shown(path.slice(0, Math.max(cut, 1)))
  }
  const trimmed = path.replace(/\\+$/, '')
  const cut = trimmed.lastIndexOf('\\')
  if (cut < 0) return ''
  const parent = shown(trimmed.slice(0, cut))
  // A bare `C:` means the current directory of the drive, not its root.
  return /^[A-Za-z]:$/.test(parent) ? `${parent}\\` : parent
}

export function splitForEllipsis(parent: string, linux = LINUX): { head: string; tail: string } {
  const cut = parent.lastIndexOf(linux ? '/' : '\\')
  if (cut < 0 || cut === parent.length - 1) return { head: parent, tail: '' }
  return { head: parent.slice(0, cut), tail: parent.slice(cut) }
}
