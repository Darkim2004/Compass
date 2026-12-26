import type { Entry } from '../types'
import manifest from './manifest.json' with { type: 'json' }
import { LINUX } from '../platform.ts'

const fileNames: Record<string, string> = manifest.fileNames
const fileExtensions: Record<string, string> = manifest.fileExtensions
const folderNames: Record<string, string> = manifest.folderNames

const SHELL_EXTENSIONS = new Set(['exe', 'lnk', 'url', 'appref-ms', 'ico', 'msi', 'cpl', 'scr'])

const url = (icon: string) => `/material-icons/${icon}.svg`

export function themeIcon(name: string, isDir: boolean): string {
  const lower = name.toLowerCase()
  if (isDir) return url(folderNames[lower] ?? manifest.folder)

  const byName = fileNames[lower]
  if (byName !== undefined) return url(byName)
  for (let dot = lower.indexOf('.'); dot !== -1; dot = lower.indexOf('.', dot + 1)) {
    const byExtension = fileExtensions[lower.slice(dot + 1)]
    if (byExtension !== undefined) return url(byExtension)
  }
  return url(manifest.file)
}

type Pictured = Pick<Entry, 'path' | 'name' | 'is_dir' | 'app' | 'setting'>

export function wantsShellIcon(entry: Pictured): boolean {
  if (entry.app === true) return true
  if (entry.setting !== undefined) return entry.setting.symbol === null
  if (entry.is_dir) return /^[a-z]:\\?$/i.test(entry.path)
  const dot = entry.name.lastIndexOf('.')
  return dot !== -1 && SHELL_EXTENSIONS.has(entry.name.slice(dot + 1).toLowerCase())
}

export function shellIconUrl(path: string, modified: number | null, size: number, linux = LINUX): string {
  const origin = linux ? 'icon://localhost' : 'http://icon.localhost'
  return `${origin}/icon?path=${encodeURIComponent(path)}&size=${size}&v=${modified ?? 0}`
}
