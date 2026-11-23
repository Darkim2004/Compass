// Checks for the launcher's committed artwork in crates/compass-ui: the tray
// icons are the regeneration of their SVG, the app icons are what Tauri's
// build accepts, and both sources render. Run from ui/:  npm run check-artwork
import { Resvg } from '@resvg/resvg-js'
import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { mkdtempSync, readdirSync, readFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { inflateSync } from 'node:zlib'

const here = dirname(fileURLToPath(import.meta.url))
const artwork = join(here, '..', '..', 'crates', 'compass-ui')
const iconsDir = join(artwork, 'icons')
const SIGNATURE = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])

type Image = { width: number; height: number; colorType: number; depth: number; pixels: Buffer }

// Decodes the PNGs this project commits: 8-bit RGBA, not interlaced. Anything
// else is an error, since Tauri's build refuses it as an icon as well.
function decodePng(bytes: Buffer, name: string): Image {
  assert.ok(bytes.subarray(0, 8).equals(SIGNATURE), `${name}: not a PNG`)
  let header: Buffer | undefined
  const data: Buffer[] = []
  for (let at = 8; at + 8 <= bytes.length; ) {
    const length = bytes.readUInt32BE(at)
    const type = bytes.toString('latin1', at + 4, at + 8)
    const body = bytes.subarray(at + 8, at + 8 + length)
    if (type === 'IHDR') header = body
    if (type === 'IDAT') data.push(body)
    at += 12 + length
  }
  assert.ok(header && data.length, `${name}: no IHDR or IDAT chunk`)
  const width = header.readUInt32BE(0)
  const height = header.readUInt32BE(4)
  const [depth, colorType, , , interlace] = header.subarray(8, 13)
  const image = { width, height, colorType, depth, pixels: Buffer.alloc(0) }
  if (colorType !== 6 || depth !== 8) return image
  assert.equal(interlace, 0, `${name}: interlaced PNG`)

  const stride = width * 4
  const raw = inflateSync(Buffer.concat(data))
  assert.equal(raw.length, height * (stride + 1), `${name}: pixel data has the wrong length`)
  const pixels = Buffer.alloc(height * stride)
  for (let y = 0; y < height; y++) {
    const filter = raw[y * (stride + 1)]
    for (let x = 0; x < stride; x++) {
      const left = x >= 4 ? pixels[y * stride + x - 4] : 0
      const up = y > 0 ? pixels[(y - 1) * stride + x] : 0
      const upLeft = y > 0 && x >= 4 ? pixels[(y - 1) * stride + x - 4] : 0
      const p = left + up - upLeft
      const [dl, du, dul] = [Math.abs(p - left), Math.abs(p - up), Math.abs(p - upLeft)]
      const paeth = dl <= du && dl <= dul ? left : du <= dul ? up : upLeft
      const predictor = [0, left, up, (left + up) >> 1, paeth][filter]
      assert.notEqual(predictor, undefined, `${name}: unknown PNG filter ${filter}`)
      pixels[y * stride + x] = (raw[y * (stride + 1) + 1 + x] + predictor) & 0xff
    }
  }
  return { ...image, pixels }
}

const pngs = readdirSync(iconsDir).filter((name) => name.endsWith('.png')).sort()
const isTray = (name: string) => /^tray-\d+\.png$/.test(name)

// Tray icons: regenerated from the SVG and compared by pixels, not bytes, as
// the compressed stream can differ between Node versions.
const traySizes = pngs.filter(isTray).map((name) => Number(name.slice(5, -4)))
assert.ok(traySizes.length > 0, 'icons/tray-<size>.png: no tray icons committed')
const scratch = mkdtempSync(join(tmpdir(), 'compass-tray-'))
try {
  execFileSync(
    process.execPath,
    [join(here, 'render-icon.cjs'), join(artwork, 'icons-tray-source.svg'), join(scratch, 'tray'), ...traySizes.map(String)],
    { stdio: 'pipe' },
  )
  for (const size of traySizes) {
    const name = `icons/tray-${size}.png`
    const committed = decodePng(readFileSync(join(iconsDir, `tray-${size}.png`)), name)
    const fresh = decodePng(readFileSync(join(scratch, `tray-${size}.png`)), `regenerated ${name}`)
    assert.deepEqual([committed.width, committed.height], [size, size], `${name}: wrong size`)
    assert.equal(committed.colorType, 6, `${name}: not RGBA`)
    let differing = 0
    let largest = 0
    for (let i = 0; i < fresh.pixels.length; i += 4) {
      const delta = Math.max(...[0, 1, 2, 3].map((c) => Math.abs(fresh.pixels[i + c] - committed.pixels[i + c])))
      if (delta > 0) differing++
      largest = Math.max(largest, delta)
    }
    assert.equal(differing, 0, `${name} differs from icons-tray-source.svg in ${differing} pixels (largest channel difference ${largest}); run \`npm run tray-icon\` in ui/ and commit the result`)
  }
} finally {
  rmSync(scratch, { recursive: true, force: true })
}

// App icons: Tauri compiles in only RGBA PNGs, so every one must be.
const appSizes: Record<string, number> = { '32x32.png': 32, '64x64.png': 64, '128x128.png': 128, '128x128@2x.png': 256 }
for (const name of pngs.filter((n) => !isTray(n))) {
  const image = decodePng(readFileSync(join(iconsDir, name)), `icons/${name}`)
  assert.deepEqual([image.depth, image.colorType], [8, 6], `icons/${name}: must be an 8-bit RGBA PNG`)
  assert.equal(image.width, image.height, `icons/${name}: not square (${image.width}x${image.height})`)
  if (name === 'icon.png') assert.ok(image.width >= 256, `icons/${name}: ${image.width} px, want at least 256`)
  else assert.equal(image.width, appSizes[name], `icons/${name}: ${image.width} px does not match its name`)
}

// icon.ico is what Windows shows for the executable and the shortcut.
const ico = readFileSync(join(iconsDir, 'icon.ico'))
assert.equal(ico.readUInt16LE(0), 0, 'icons/icon.ico: reserved field is not 0')
assert.equal(ico.readUInt16LE(2), 1, 'icons/icon.ico: not an icon (type 1)')
const count = ico.readUInt16LE(4)
assert.ok(count > 0 && 6 + count * 16 <= ico.length, 'icons/icon.ico: bad entry count')
const icoSizes: number[] = []
for (let i = 0; i < count; i++) {
  const entry = 6 + i * 16
  const size = ico[entry] || 256 // the width byte holds 0 for 256
  const [length, offset] = [ico.readUInt32LE(entry + 8), ico.readUInt32LE(entry + 12)]
  assert.ok(offset >= 6 + count * 16 && offset + length <= ico.length, `icons/icon.ico: ${size} px image lies outside the file`)
  icoSizes.push(size)
}
assert.deepEqual(icoSizes, [16, 24, 32, 48, 64, 256], 'icons/icon.ico: sizes changed')

// Sources: resvg renders them, as the generators do, and they are square.
for (const name of ['icons-source.svg', 'icons-tray-source.svg']) {
  const { width, height } = new Resvg(readFileSync(join(artwork, name))).render()
  assert.equal(width, height, `${name}: not square (${width}x${height})`)
}

console.log(`check-artwork: ok (tray ${traySizes.join('/')}, ico ${icoSizes.join('/')})`)
