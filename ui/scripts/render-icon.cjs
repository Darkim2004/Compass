// Render an SVG at each size, symmetric: draw it at 16x the size, then
// average every 16x16 block (premultiplied alpha). A direct small render
// leans toward the bottom-right where an edge lies on the image border.
// usage (from ui/): npm run tray-icon
//   or: node scripts/render-icon.cjs <svg> <out-prefix> <size>...
const { Resvg } = require('@resvg/resvg-js');
const fs = require('fs');
const zlib = require('zlib');
const [svgPath, prefix, ...sizes] = process.argv.slice(2);
const svg = fs.readFileSync(svgPath);
const FACTOR = 16;

function crc32(buffer) {
  let crc = ~0;
  for (const byte of buffer) {
    crc ^= byte;
    for (let k = 0; k < 8; k++) crc = (crc >>> 1) ^ (0xedb88320 & -(crc & 1));
  }
  return ~crc >>> 0;
}
function chunk(type, data) {
  const length = Buffer.alloc(4); length.writeUInt32BE(data.length);
  const body = Buffer.concat([Buffer.from(type), data]);
  const crc = Buffer.alloc(4); crc.writeUInt32BE(crc32(body));
  return Buffer.concat([length, body, crc]);
}
function png(size, rgba) {
  const header = Buffer.alloc(13);
  header.writeUInt32BE(size, 0); header.writeUInt32BE(size, 4);
  header[8] = 8; header[9] = 6; // 8-bit RGBA
  const rows = Buffer.alloc(size * (size * 4 + 1));
  for (let y = 0; y < size; y++) rgba.copy(rows, y * (size * 4 + 1) + 1, y * size * 4, (y + 1) * size * 4);
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk('IHDR', header), chunk('IDAT', zlib.deflateSync(rows)), chunk('IEND', Buffer.alloc(0)),
  ]);
}

for (const size of sizes.map(Number)) {
  const big = size * FACTOR;
  const rendered = new Resvg(svg, { fitTo: { mode: 'width', value: big } }).render();
  const pixels = rendered.pixels; // RGBA, straight alpha
  const out = Buffer.alloc(size * size * 4);
  for (let y = 0; y < size; y++) for (let x = 0; x < size; x++) {
    let r = 0, g = 0, b = 0, a = 0;
    for (let dy = 0; dy < FACTOR; dy++) for (let dx = 0; dx < FACTOR; dx++) {
      const i = ((y * FACTOR + dy) * big + x * FACTOR + dx) * 4;
      const alpha = pixels[i + 3];
      r += pixels[i] * alpha; g += pixels[i + 1] * alpha; b += pixels[i + 2] * alpha; a += alpha;
    }
    const o = (y * size + x) * 4;
    if (a > 0) { out[o] = Math.round(r / a); out[o + 1] = Math.round(g / a); out[o + 2] = Math.round(b / a); }
    out[o + 3] = Math.round(a / (FACTOR * FACTOR));
  }
  fs.writeFileSync(`${prefix}-${size}.png`, png(size, out));
  console.log(`${prefix}-${size}.png`);
}
