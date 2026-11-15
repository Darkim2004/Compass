import manifest from './manifest.json' with { type: 'json' }

const fileNames: Record<string, string> = manifest.fileNames
const fileExtensions: Record<string, string> = manifest.fileExtensions
const folderNames: Record<string, string> = manifest.folderNames

// Extensions whose real icon lives in the file (or the shell) and not in the theme.
const SHELL_EXTENSIONS = new Set(['exe', 'lnk', 'url', 'appref-ms', 'ico', 'msi', 'cpl', 'scr'])

const url = (icon: string) => `/material-icons/${icon}.svg`

/** URL of a material-icon-theme SVG for this name; always returns one (generic file/folder as the fallback). */
export function themeIcon(name: string, isDir: boolean): string {
  const lower = name.toLowerCase()
  if (isDir) return url(folderNames[lower] ?? manifest.folder)

  const byName = fileNames[lower]
  if (byName !== undefined) return url(byName)
  // "a.b.ts" tries "b.ts" and then "ts", so the longest compound extension wins.
  for (let dot = lower.indexOf('.'); dot !== -1; dot = lower.indexOf('.', dot + 1)) {
    const byExtension = fileExtensions[lower.slice(dot + 1)]
    if (byExtension !== undefined) return url(byExtension)
  }
  return url(manifest.file)
}

/** Whether the row should ask Rust for the real shell icon (.exe .lnk .url .appref-ms .ico .msi .cpl .scr, and drive roots). */
export function wantsShellIcon(entry: { path: string; name: string; is_dir: boolean; app?: boolean }): boolean {
  // An app's icon comes from its shell item (`shell:AppsFolder\...`).
  if (entry.app === true) return true
  if (entry.is_dir) return /^[a-z]:\\?$/i.test(entry.path)
  const dot = entry.name.lastIndexOf('.')
  return dot !== -1 && SHELL_EXTENSIONS.has(entry.name.slice(dot + 1).toLowerCase())
}

/** The `icon://` URL for a path (see "Native icons"). */
export function shellIconUrl(path: string, modified: number | null, size: number): string {
  return `http://icon.localhost/icon?path=${encodeURIComponent(path)}&size=${size}&v=${modified ?? 0}`
}
