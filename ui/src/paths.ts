// Path helpers for the result rows. No imports (also run by the Node check script).

/**
 * The path without its last component: `C:\Users\me` for `C:\Users\me\a.txt`,
 * `C:\` for `C:\a.txt`, and nothing for a drive root.
 */
export function parentPath(path: string): string {
  const trimmed = path.replace(/\\+$/, '')
  const cut = trimmed.lastIndexOf('\\')
  if (cut < 0) return ''
  const parent = trimmed.slice(0, cut)
  // A bare `C:` means the current directory of the drive, not its root.
  return /^[A-Za-z]:$/.test(parent) ? `${parent}\\` : parent
}

/**
 * Splits a parent path for the middle ellipsis: the head is cut when the row
 * is too narrow, the tail (the last component with its separator) is kept.
 */
export function splitForEllipsis(parent: string): { head: string; tail: string } {
  const cut = parent.lastIndexOf('\\')
  // No separator, or only the one that ends a drive root.
  if (cut < 0 || cut === parent.length - 1) return { head: parent, tail: '' }
  return { head: parent.slice(0, cut), tail: parent.slice(cut) }
}
