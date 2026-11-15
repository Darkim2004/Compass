// Writes the icon lookup (src/icons/manifest.json) and copies the SVGs it can
// return (public/material-icons/) from the material-icon-theme package.
// Both outputs are generated and ignored by git. Run: npm run gen-icons
import { generateManifest } from 'material-icon-theme'
import { copyFileSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs'
import { basename, dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = join(dirname(fileURLToPath(import.meta.url)), '..')
const packageDir = join(root, 'node_modules', 'material-icon-theme')
const manifestFile = join(root, 'src', 'icons', 'manifest.json')
const outDir = join(root, 'public', 'material-icons')

// The theme maps most source and config extensions through VS Code language
// ids instead of `fileExtensions`. This table gives the extension -> language
// id step; the theme's own `fileExtensions` entries win over it.
const EXTENSION_LANGUAGE: Record<string, string> = {
  bash: 'shellscript', zsh: 'shellscript', fish: 'shellscript', sh: 'shellscript',
  bat: 'bat', cmd: 'bat',
  c: 'c', h: 'c', cc: 'cpp', cpp: 'cpp', cxx: 'cpp', hpp: 'cpp', hh: 'cpp', hxx: 'cpp', inl: 'cpp',
  cs: 'csharp', csx: 'csharp', fs: 'fsharp', fsx: 'fsharp', vb: 'vb',
  clj: 'clojure', cljs: 'clojure', cljc: 'clojure', coffee: 'coffeescript',
  css: 'css', scss: 'scss', sass: 'sass', less: 'less', styl: 'stylus', pcss: 'postcss',
  csv: 'csv', tsv: 'tsv',
  dart: 'dart', diff: 'diff', patch: 'diff',
  dockerfile: 'dockerfile',
  elm: 'elm', ex: 'elixir', exs: 'elixir', erl: 'erlang', hrl: 'erlang',
  glsl: 'glsl', vert: 'glsl', frag: 'glsl', hlsl: 'hlsl', wgsl: 'wgsl',
  go: 'go', gql: 'graphql', graphql: 'graphql', groovy: 'groovy', gradle: 'groovy',
  hs: 'haskell', lhs: 'haskell', hbs: 'handlebars', handlebars: 'handlebars',
  htm: 'html', html: 'html', xhtml: 'html',
  ini: 'ini', cfg: 'ini', conf: 'ini', properties: 'properties',
  java: 'java', js: 'javascript', mjs: 'javascript', cjs: 'javascript', jsx: 'javascriptreact',
  json: 'json', jsonc: 'jsonc', json5: 'json5', jsonl: 'jsonl',
  jl: 'julia', tex: 'latex', bib: 'bibtex',
  lua: 'lua', luau: 'luau', log: 'log', mk: 'makefile', makefile: 'makefile',
  md: 'markdown', markdown: 'markdown', m: 'objective-c', mm: 'objective-cpp',
  nim: 'nim', nix: 'nix', pl: 'perl', pm: 'perl', php: 'php',
  ps1: 'powershell', psm1: 'powershell', psd1: 'powershell', proto: 'proto',
  py: 'python', pyw: 'python', pyi: 'python', r: 'r', rb: 'ruby', rake: 'ruby', gemspec: 'ruby',
  rs: 'rust', scala: 'scala', sc: 'scala', sol: 'solidity', sql: 'sql',
  svelte: 'svelte', svg: 'svg', swift: 'swift', tf: 'terraform', tfvars: 'terraform',
  toml: 'toml', ts: 'typescript', mts: 'typescript', cts: 'typescript', tsx: 'typescriptreact',
  txt: 'plaintext', vue: 'vue', xml: 'xml', xsl: 'xsl', xslt: 'xsl',
  yaml: 'yaml', yml: 'yaml',
}

type IconTable = Record<string, string>
const manifest = generateManifest() as {
  iconDefinitions: Record<string, { iconPath: string }>
  fileNames: IconTable
  fileExtensions: IconTable
  folderNames: IconTable
  languageIds: IconTable
  file: string
  folder: string
}

const sorted = (table: IconTable): IconTable =>
  Object.fromEntries(Object.entries(table).sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)))

// Lower-cases the keys; when two keys fold together the one sorted first wins.
function lowered(table: IconTable): IconTable {
  const out: IconTable = {}
  for (const key of Object.keys(table).sort()) {
    const folded = key.toLowerCase()
    if (!(folded in out)) out[folded] = table[key]
  }
  return out
}

const fileNames = lowered(manifest.fileNames)
const folderNames = lowered(manifest.folderNames)
const fileExtensions = lowered(manifest.fileExtensions)
for (const [extension, language] of Object.entries(EXTENSION_LANGUAGE)) {
  const icon = manifest.languageIds[language]
  if (icon === undefined) {
    console.error(`gen-icons: language id "${language}" (.${extension}) is not in the theme`)
  } else if (!(extension in fileExtensions)) {
    fileExtensions[extension] = icon
  }
}

const used = new Set<string>([
  manifest.file,
  manifest.folder,
  ...Object.values(fileNames),
  ...Object.values(fileExtensions),
  ...Object.values(folderNames),
])

rmSync(outDir, { recursive: true, force: true })
mkdirSync(outDir, { recursive: true })
mkdirSync(dirname(manifestFile), { recursive: true })
for (const icon of [...used].sort()) {
  const definition = manifest.iconDefinitions[icon]
  if (!definition) throw new Error(`icon "${icon}" has no definition`)
  copyFileSync(join(packageDir, 'icons', basename(definition.iconPath)), join(outDir, `${icon}.svg`))
}
copyFileSync(join(packageDir, 'LICENSE'), join(outDir, 'LICENSE'))

const lookup = {
  file: manifest.file,
  folder: manifest.folder,
  fileNames: sorted(fileNames),
  fileExtensions: sorted(fileExtensions),
  folderNames: sorted(folderNames),
}
writeFileSync(manifestFile, JSON.stringify(lookup) + '\n')

const bytes = readdirSync(outDir).reduce((sum, name) => sum + statSync(join(outDir, name)).size, 0)
const version = JSON.parse(readFileSync(join(packageDir, 'package.json'), 'utf8')).version
console.log(
  `gen-icons: material-icon-theme ${version}: ${Object.keys(fileNames).length} file names, ` +
    `${Object.keys(fileExtensions).length} extensions, ${Object.keys(folderNames).length} folder names, ` +
    `${used.size} SVGs (${Math.round(bytes / 1024)} KiB)`,
)
