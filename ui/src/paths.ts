export function parentPath(path: string): string {
  const trimmed = path.replace(/\\+$/, '')
  const cut = trimmed.lastIndexOf('\\')
  if (cut < 0) return ''
  const parent = trimmed.slice(0, cut)
  // A bare `C:` means the current directory of the drive, not its root.
  return /^[A-Za-z]:$/.test(parent) ? `${parent}\\` : parent
}

export function splitForEllipsis(parent: string): { head: string; tail: string } {
  const cut = parent.lastIndexOf('\\')
  if (cut < 0 || cut === parent.length - 1) return { head: parent, tail: '' }
  return { head: parent.slice(0, cut), tail: parent.slice(cut) }
}
