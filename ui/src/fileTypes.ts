import { shown } from './paths.ts'
import { LINUX } from './platform.ts'
import type { Entry } from './types'

export const CATEGORY_EXTENSIONS: Record<string, readonly string[]> = {
  Application: ['exe', 'appref-ms'],
  Shortcut: ['lnk', 'url'],
  Installer: ['msi', 'msix', 'msixbundle', 'appx', 'appxbundle', 'msp', 'deb', 'rpm', 'apk', 'dmg', 'pkg'],
  Script: ['bat', 'cmd', 'ps1', 'psm1', 'sh', 'bash', 'zsh', 'vbs', 'wsf', 'reg', 'ahk'],
  PDF: ['pdf'],
  Document: ['doc', 'docx', 'docm', 'dot', 'dotx', 'odt', 'ott', 'rtf', 'txt', 'md', 'markdown', 'tex', 'pages', 'epub', 'mobi', 'log', 'wpd'],
  Spreadsheet: ['xls', 'xlsx', 'xlsm', 'xlsb', 'xlt', 'xltx', 'ods', 'csv', 'tsv', 'numbers'],
  Presentation: ['ppt', 'pptx', 'pptm', 'pps', 'ppsx', 'pot', 'potx', 'odp', 'key'],
  Image: [
    'png', 'jpg', 'jpeg', 'jfif', 'gif', 'bmp', 'webp', 'svg', 'ico', 'tif', 'tiff', 'heic', 'heif',
    'avif', 'psd', 'ai', 'eps', 'raw', 'cr2', 'nef', 'arw', 'dng', 'xcf', 'kra',
  ],
  Video: ['mp4', 'mkv', 'avi', 'mov', 'wmv', 'flv', 'webm', 'm4v', 'mpg', 'mpeg', 'm2ts', '3gp', 'ogv', 'vob'],
  Audio: ['mp3', 'wav', 'flac', 'aac', 'ogg', 'oga', 'opus', 'm4a', 'wma', 'aiff', 'aif', 'mid', 'midi', 'amr'],
  Archive: ['zip', '7z', 'rar', 'tar', 'gz', 'tgz', 'bz2', 'tbz2', 'xz', 'txz', 'zst', 'lz', 'lzma', 'cab', 'z', 'jar', 'war'],
  'Disk image': ['iso', 'img', 'vhd', 'vhdx', 'vmdk', 'vdi', 'wim'],
  Code: [
    'c', 'h', 'cpp', 'cc', 'cxx', 'hpp', 'hh', 'cs', 'java', 'kt', 'kts', 'scala', 'go', 'rs', 'py', 'pyw', 'rb',
    'php', 'js', 'mjs', 'cjs', 'jsx', 'ts', 'tsx', 'mts', 'cts', 'html', 'htm', 'css', 'scss', 'sass', 'less', 'vue',
    'svelte', 'swift', 'm', 'mm', 'dart', 'lua', 'pl', 'pm', 'r', 'jl', 'hs', 'ex', 'exs', 'erl', 'clj', 'fs',
    'fsx', 'vb', 'zig', 'nim', 'sql', 'asm', 's', 'sol', 'glsl', 'hlsl', 'wgsl', 'proto', 'graphql', 'gql',
    'json', 'jsonc', 'json5', 'xml', 'yaml', 'yml', 'toml', 'ini', 'cfg', 'conf', 'properties', 'gradle', 'cmake',
    'mk', 'diff', 'patch', 'ipynb', 'tf', 'ps1xml', 'xaml', 'csproj', 'sln', 'vcxproj',
  ],
  Font: ['ttf', 'otf', 'woff', 'woff2', 'eot', 'ttc', 'fon', 'pfb'],
  '3D model': ['blend', 'fbx', 'obj', 'stl', 'glb', 'gltf', '3ds', 'dae', 'ply', 'usdz', 'step', 'stp', 'dwg', 'dxf'],
  Library: ['dll', 'so', 'dylib', 'lib', 'a', 'ocx'],
  'System file': ['sys', 'drv', 'cpl', 'scr', 'mui', 'cat'],
}

export const HIDDEN_EXTENSIONS: readonly string[] = ['exe', 'appref-ms', 'lnk', 'url']

const BY_EXTENSION = new Map<string, string>()
for (const [label, extensions] of Object.entries(CATEGORY_EXTENSIONS)) {
  for (const extension of extensions) BY_EXTENSION.set(extension, label)
}

const IS_DRIVE_ROOT = /^[a-z]:\\?$/i
const IN_START_MENU = /\\start menu\\programs\\/i

type Named = Pick<Entry, 'name' | 'is_dir' | 'app' | 'setting'>

export function typeLabel(entry: Named & { path: string }, linux = LINUX): string {
  if (entry.app === true) return 'Application'
  if (entry.setting !== undefined) {
    if (linux) return 'System setting'
    return entry.setting.symbol === null ? 'Control Panel' : 'Windows setting'
  }
  if (entry.is_dir) return IS_DRIVE_ROOT.test(entry.path) ? 'Drive' : 'Folder'
  const dot = entry.name.lastIndexOf('.')
  if (dot === -1) return 'File'
  const extension = entry.name.slice(dot + 1).toLowerCase()
  if (extension === 'lnk') return IN_START_MENU.test(entry.path) ? 'Application' : 'Shortcut'
  return BY_EXTENSION.get(extension) ?? 'File'
}

export function displayName(entry: Named): string {
  const name = shown(entry.name)
  if (entry.is_dir || entry.app === true || entry.setting !== undefined) return name
  const dot = name.lastIndexOf('.')
  // A leading dot starts the name, not an extension (`.lnk` stays).
  if (dot <= 0) return name
  return HIDDEN_EXTENSIONS.includes(name.slice(dot + 1).toLowerCase()) ? name.slice(0, dot) : name
}
