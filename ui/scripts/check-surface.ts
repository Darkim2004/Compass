import assert from 'node:assert/strict'
import { DURATION_MS, ease, PAINT_MS, surfaceDriver, type Cut } from '../src/surface.ts'
import { surfacePort } from '../src/surfacePage.ts'

function page(reduced = false) {
  const frames = new Map<number, (now: number) => void>()
  let next = 0
  let now = 0
  const shown: (Cut | null)[] = []
  const reports: [number, number, number][] = []
  const drive = surfaceDriver({
    frame: (run) => {
      frames.set((next += 1), run)
      return next
    },
    cancel: (id) => frames.delete(id),
    show: (cut) => shown.push(cut),
    report: (serial, sequence, height) => reports.push([serial, sequence, height]),
    reducedMotion: () => reduced,
  })
  const frame = () => {
    const [id, run] = [...frames][0]
    frames.delete(id)
    now += 16
    run(now)
  }
  const settle = () => {
    for (let count = 0; frames.size > 0; count += 1) {
      assert(count < 100, 'the frames never end')
      frame()
    }
  }
  const last = () => shown.at(-1)
  return { drive, frame, settle, last, shown, reports, frames }
}

const ROOM = { side: 32, top: 20 }

const tall = (height: number, serial: number, animate = true) => ({ tall: true, ...ROOM, height, animate, serial })

const scenarios: [string, () => void][] = [
  [
    'the curve starts and ends where it should',
    () => {
      assert(Math.abs(ease(0)) < 1e-6)
      assert(Math.abs(ease(1) - 1) < 1e-6)
      assert(ease(0.5) > 0.8)
    },
  ],
  [
    'the first height is applied at once and reported only when it is taken for painted',
    () => {
      const view = page()
      view.drive(tall(56, 1))
      assert.deepEqual(view.last(), { ...ROOM, visible: 56, layout: 56 })
      for (let waited = 0; waited < PAINT_MS; waited += 16) view.frame()
      assert.deepEqual(view.reports, [])
      view.frame()
      assert.deepEqual(view.reports, [[1, 1, 56]])
      assert.equal(view.frames.size, 0)
    },
  ],
  [
    'a growth is laid out at once and every report trails what is applied',
    () => {
      const view = page()
      view.drive(tall(56, 1))
      view.settle()
      view.drive(tall(432, 2))
      assert.deepEqual(view.last(), { ...ROOM, visible: 56, layout: 432 })
      const applied: number[] = []
      const before = view.reports.length
      while (view.frames.size > 0) {
        const reports = view.reports.length
        view.frame()
        applied.push(view.last()!.visible)
        if (view.reports.length === reports) continue
        const height = view.reports.at(-1)![2]
        // Frames are 16 ms apart here.
        const age = (applied.length - 1 - applied.indexOf(height)) * 16
        assert(height === 56 || age >= PAINT_MS, `${height} reported after ${age} ms`)
      }
      assert.deepEqual(view.last(), { ...ROOM, visible: 432, layout: 432 })
      assert(view.reports.length > before + 1)
      assert.equal(view.reports.at(-1)![2], 432)
      assert(applied.length > (DURATION_MS + PAINT_MS) / 16)
      assert.deepEqual(applied, [...applied].sort((a, b) => a - b))
    },
  ],
  [
    'a shrink keeps the taller layout until it ends',
    () => {
      const view = page()
      view.drive(tall(432, 1))
      view.settle()
      view.drive(tall(56, 2))
      view.frame()
      view.frame()
      assert.equal(view.last()!.layout, 432)
      assert(view.last()!.visible < 432)
      view.settle()
      assert.deepEqual(view.last(), { ...ROOM, visible: 56, layout: 56 })
    },
  ],
  [
    'a reversal starts where the page was, and the old frames are gone',
    () => {
      const view = page()
      view.drive(tall(56, 1))
      view.settle()
      view.drive(tall(432, 2))
      view.frame()
      view.frame()
      const reached = view.last()!.visible
      view.drive(tall(56, 3))
      assert.equal(view.frames.size, 1)
      assert.deepEqual(view.last(), { ...ROOM, visible: reached, layout: reached })
      view.settle()
      assert.deepEqual(view.reports.at(-1), [3, view.reports.at(-1)![1], 56])
    },
  ],
  [
    'reduced motion changes the height in one step',
    () => {
      const view = page(true)
      view.drive(tall(56, 1))
      view.settle()
      view.drive(tall(432, 2))
      assert.deepEqual(view.last(), { ...ROOM, visible: 432, layout: 432 })
    },
  ],
  [
    'a window of the page size is not cut and gets no report',
    () => {
      const view = page()
      view.drive(tall(56, 1))
      view.drive({ tall: false, side: 0, top: 0, height: 56, animate: false, serial: 2 })
      assert.equal(view.last(), null)
      assert.equal(view.frames.size, 0)
      assert.deepEqual(view.reports, [])
    },
  ],
  [
    'a window of the page size leaves no length behind for the styles that read it',
    () => {
      const set = new Map<string, string>()
      const classes = new Set<string>()
      const root = {
        classList: { toggle: (name: string, on: boolean) => (on ? classes.add(name) : classes.delete(name)) },
        style: {
          setProperty: (name: string, value: string) => set.set(name, value),
          removeProperty: (name: string) => set.delete(name),
        },
      } as unknown as HTMLElement
      const port = surfacePort(() => {}, root, { matches: false })
      port.show({ side: 31.875, top: 20, visible: 56, layout: 432 })
      assert.deepEqual(Object.fromEntries(set), {
        '--side': '31.875px',
        '--top': '20px',
        '--visible': '56px',
        '--layout': '432px',
      })
      assert(classes.has('tall'))
      port.show(null)
      assert.equal(set.size, 0)
      assert(!classes.has('tall'))
    },
  ],
]

for (const [name, run] of scenarios) {
  run()
  console.log(`ok ${name}`)
}
