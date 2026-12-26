import assert from 'node:assert/strict'
import { existsSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { shellIconUrl, themeIcon, wantsShellIcon } from '../src/icons/index.ts'
import { CATEGORY_EXTENSIONS, HIDDEN_EXTENSIONS, displayName, typeLabel } from '../src/fileTypes.ts'

const publicDir = join(dirname(fileURLToPath(import.meta.url)), '..', 'public')
const icon = (name: string, isDir = false) => themeIcon(name, isDir)
const file = (path: string) => ({ path, name: path.slice(path.lastIndexOf('\\') + 1), is_dir: false })
const dir = (path: string) => ({ path, name: path.slice(path.lastIndexOf('\\') + 1), is_dir: true })

const samples = [
  ['Cargo.toml', false], ['package.json', false], ['Dockerfile', false], ['main.rs', false], ['index.d.ts', false],
  ['a.ts', false], ['x.py', false], ['README.md', false], ['x.unknownext', false], ['noextension', false],
  ['src', true], ['.git', true], ['node_modules', true], ['some folder', true], ['', false], ['', true],
] as const
for (const [name, isDir] of samples) {
  const url = themeIcon(name, isDir)
  assert.match(url, /^\/material-icons\/[^/]+\.svg$/, `url shape for "${name}"`)
  assert.ok(existsSync(join(publicDir, url)), `${url} exists for "${name}"`)
}
assert.ok(existsSync(join(publicDir, 'material-icons', 'LICENSE')), 'licence notice shipped')

const generic = icon('noextension')
assert.equal(icon('x.unknownext'), generic)
assert.equal(icon('a.ts'), '/material-icons/typescript.svg')
assert.equal(icon('A.TS'), icon('a.ts'), 'case-insensitive')
assert.equal(icon('index.d.ts'), '/material-icons/typescript-def.svg', 'compound extension before the short one')
assert.notEqual(icon('index.d.ts'), icon('index.ts'))
assert.equal(icon('x.py'), '/material-icons/python.svg', 'extension through a language id')
assert.equal(icon('main.rs'), '/material-icons/rust.svg')
assert.equal(icon('README.md'), '/material-icons/readme.svg', 'exact name beats the extension')
assert.equal(icon('notes.md'), '/material-icons/markdown.svg')
assert.equal(icon('DOCKERFILE'), icon('Dockerfile'))
assert.notEqual(icon('package.json'), icon('other.json'), 'exact name beats the extension')
assert.notEqual(icon('Dockerfile'), generic)
assert.notEqual(icon('Cargo.toml'), generic)
assert.notEqual(icon('x.py'), generic)

const genericFolder = icon('some folder', true)
assert.equal(icon('src', true), '/material-icons/folder-src.svg')
assert.equal(icon('.git', true), '/material-icons/folder-git.svg')
assert.equal(icon('node_modules', true), '/material-icons/folder-node.svg')
assert.equal(icon('NODE_MODULES', true), icon('node_modules', true))
assert.notEqual(genericFolder, icon('src', true))
assert.equal(icon('x.ts', true), genericFolder, 'a folder is never looked up by extension')

assert.ok(wantsShellIcon(file('C:\\Windows\\notepad.exe')))
assert.ok(wantsShellIcon(file('C:\\a\\B.LNK')))
for (const extension of ['url', 'appref-ms', 'ico', 'msi', 'cpl', 'scr']) {
  assert.ok(wantsShellIcon(file(`C:\\a\\x.${extension}`)), extension)
}
assert.ok(!wantsShellIcon(file('C:\\a\\x.txt')))
assert.ok(!wantsShellIcon(file('C:\\a\\exe')))
assert.ok(wantsShellIcon(dir('C:\\')), 'drive root')
assert.ok(wantsShellIcon(dir('d:')), 'drive root without the slash')
assert.ok(!wantsShellIcon(dir('C:\\x.exe')), 'a folder named x.exe')
assert.ok(!wantsShellIcon(dir('C:\\Users')))
const setting = (symbol: string | null) => ({ ...file('settings:x'), setting: { symbol, own_font: false, page: null } })
assert.ok(wantsShellIcon(setting(null)), "a Control Panel tool has the Shell's icon")
assert.ok(!wantsShellIcon(setting('\ue713')), 'a page of Windows Settings has its own symbol')
assert.equal(typeLabel(setting(null)), 'Control Panel')
assert.equal(typeLabel(setting('\ue713')), 'Windows setting')
assert.equal(
  shellIconUrl('C:\\a b\\x.exe', 1700000000, 40),
  'http://icon.localhost/icon?path=C%3A%5Ca%20b%5Cx.exe&size=40&v=1700000000',
)
assert.ok(shellIconUrl('C:\\x.exe', null, 40).endsWith('&v=0'))
assert.equal(shellIconUrl('app:a b.desktop', null, 40, true), 'icon://localhost/icon?path=app%3Aa%20b.desktop&size=40&v=0')
assert.equal(typeLabel(setting('\ue713'), true), 'System setting')

const labels: [string, string][] = [
  ['C:\\a\\x.exe', 'Application'], ['C:\\a\\x.appref-ms', 'Application'], ['C:\\a\\x.url', 'Shortcut'],
  ['C:\\a\\x.lnk', 'Shortcut'], ['C:\\a\\x.msi', 'Installer'], ['C:\\a\\x.bat', 'Script'],
  ['C:\\a\\x.ps1', 'Script'], ['C:\\a\\x.pdf', 'PDF'], ['C:\\a\\x.docx', 'Document'],
  ['C:\\a\\x.xlsx', 'Spreadsheet'], ['C:\\a\\x.pptx', 'Presentation'], ['C:\\a\\x.png', 'Image'],
  ['C:\\a\\x.webp', 'Image'], ['C:\\a\\x.mp4', 'Video'], ['C:\\a\\x.mp3', 'Audio'], ['C:\\a\\x.zip', 'Archive'],
  ['C:\\a\\x.tar.gz', 'Archive'], ['C:\\a\\x.tgz', 'Archive'], ['C:\\a\\x.iso', 'Disk image'],
  ['C:\\a\\x.vhdx', 'Disk image'], ['C:\\a\\x.rs', 'Code'], ['C:\\a\\x.ts', 'Code'], ['C:\\a\\x.json', 'Code'],
  ['C:\\a\\x.ttf', 'Font'], ['C:\\a\\x.glb', '3D model'], ['C:\\a\\x.dll', 'Library'], ['C:\\a\\x.sys', 'System file'],
  ['C:\\a\\x.unknownext', 'File'], ['C:\\a\\noextension', 'File'],
  ['C:\\a\\X.PDF', 'PDF'], ['C:\\a\\X.EXE', 'Application'], ['C:\\a\\Photo.JPG', 'Image'],
  ['C:\\ProgramData\\Microsoft\\Windows\\Start Menu\\Programs\\Notes.lnk', 'Application'],
  ['c:\\programdata\\microsoft\\windows\\start menu\\programs\\sub\\Notes.LNK', 'Application'],
  ['C:\\Users\\me\\Desktop\\Notes.lnk', 'Shortcut'],
]
for (const [path, label] of labels) assert.equal(typeLabel(file(path)), label, path)
assert.equal(typeLabel(dir('C:\\Users')), 'Folder')
assert.equal(typeLabel(dir('C:\\')), 'Drive')
assert.equal(typeLabel(dir('C:\\x.exe')), 'Folder')

const shown: [string, string][] = [
  ['C:\\a\\Google Chrome.lnk', 'Google Chrome'], ['C:\\Windows\\NOTEPAD.EXE', 'NOTEPAD'], ['C:\\a\\x.url', 'x'],
  ['C:\\a\\App.appref-ms', 'App'], ['C:\\a\\Notepad++.lnk', 'Notepad++'], ['C:\\a\\v1.2.exe', 'v1.2'],
  ['C:\\a\\.lnk', '.lnk'], ['C:\\a\\notes.txt', 'notes.txt'], ['C:\\a\\x.dll', 'x.dll'], ['C:\\a\\exe', 'exe'],
  ['C:\\a\\odd\u{10F000}.txt', 'odd\uFFFD.txt'],
]
for (const [path, name] of shown) assert.equal(displayName(file(path)), name, path)
assert.equal(displayName(dir('C:\\x.exe')), 'x.exe', 'a folder keeps its whole name')
for (const extension of HIDDEN_EXTENSIONS) assert.notEqual(typeLabel(file(`C:\\a\\x.${extension}`)), 'File', extension)

const seen = new Map<string, string>()
for (const [label, extensions] of Object.entries(CATEGORY_EXTENSIONS)) {
  for (const extension of extensions) {
    assert.equal(extension, extension.toLowerCase(), `${extension} is lower-case`)
    assert.ok(!seen.has(extension), `${extension} is in both ${seen.get(extension)} and ${label}`)
    seen.set(extension, label)
  }
}

console.log('check-icons: ok')
