// The type label shown on a result row (plan.md "Type labels"). One editable
// table: label -> extensions, lower-case and without the dot. The same table
// can drive `:kind image`-style filters later.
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

// Extensions a row does not show (issue #6): the type label and the icon
// already say what the file is, and Explorer and the Start menu hide them
// for shortcuts. Searching still matches the real name.
export const HIDDEN_EXTENSIONS: readonly string[] = ['exe', 'appref-ms', 'lnk', 'url']

const BY_EXTENSION = new Map<string, string>()
for (const [label, extensions] of Object.entries(CATEGORY_EXTENSIONS)) {
  for (const extension of extensions) BY_EXTENSION.set(extension, label)
}

const IS_DRIVE_ROOT = /^[a-z]:\\?$/i
const IN_START_MENU = /\\start menu\\programs\\/i

/** The type label of a row: Folder, Drive, Application, Shortcut, PDF, ..., File (plan.md "Type labels"). */
export function typeLabel(entry: { path: string; name: string; is_dir: boolean; app?: boolean }): string {
  if (entry.app === true) return 'Application'
  if (entry.is_dir) return IS_DRIVE_ROOT.test(entry.path) ? 'Drive' : 'Folder'
  const dot = entry.name.lastIndexOf('.')
  if (dot === -1) return 'File'
  const extension = entry.name.slice(dot + 1).toLowerCase()
  if (extension === 'lnk') return IN_START_MENU.test(entry.path) ? 'Application' : 'Shortcut'
  return BY_EXTENSION.get(extension) ?? 'File'
}

/** The name a row shows: without the extension for applications and shortcuts (`Google Chrome`). */
export function displayName(entry: { name: string; is_dir: boolean; app?: boolean }): string {
  // An app's name is a display name, not a file name (`Python 3.14`).
  if (entry.is_dir || entry.app === true) return entry.name
  const dot = entry.name.lastIndexOf('.')
  // A leading dot starts the name, not an extension (`.lnk` stays).
  if (dot <= 0) return entry.name
  return HIDDEN_EXTENSIONS.includes(entry.name.slice(dot + 1).toLowerCase()) ? entry.name.slice(0, dot) : entry.name
}
