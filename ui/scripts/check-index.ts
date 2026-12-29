import assert from 'node:assert/strict'
import {
  canPause,
  chosenVolume,
  initialIndexPage,
  REFRESH_MS,
  shownStatus,
  stepIndex,
  type IndexEffect,
  type IndexEvent,
  type IndexPage,
  type Up,
} from '../src/indexPage.ts'
import {
  ago,
  barWidths,
  BAR_WIDTH,
  details,
  facts,
  formatCount,
  headline,
  markOf,
  otherProblems,
  segments,
  volumeName,
  volumeNote,
  volumeProblems,
  when,
} from '../src/indexStatus.ts'
import { createNeedle, HOMING_MS } from '../src/needle.ts'
import { initialSettings, stepSettings, type SettingsEvent, type SettingsState } from '../src/settings.ts'
import type { Condition, DriveName, IndexStatus, Severity, Volume } from '../src/types.ts'
import { serviceSentence } from '../src/service.ts'

const NOW = Math.floor(new Date(2026, 11, 22, 15, 30).getTime() / 1000)
const NAMES: DriveName[] = [
  { path: 'C:\\', label: 'Windows', file_system: 'NTFS' },
  { path: 'D:\\', label: null, file_system: 'exFAT' },
  { path: 'G:\\', label: 'Google Drive', file_system: 'FAT32' },
]
const LINUX_NAMES: DriveName[] = [
  { path: '/', label: 'fedora', file_system: 'btrfs' },
  { path: '/home', label: 'fedora', file_system: 'btrfs' },
  { path: '/mnt/data', label: null, file_system: 'ext4' },
  { path: '/mnt/odd\u{10F000}', label: 'Odd', file_system: 'xfs' },
]

function volume(path: string, change: Partial<Volume> = {}): Volume {
  return {
    path,
    state: 'ready',
    complete: true,
    files: 900,
    folders: 100,
    metadata_pending: false,
    followed: 'journal',
    denied: 0,
    last_caught_up_unix: NOW,
    last_update_unix: NOW - 120,
    last_scan_unix: NOW - 3600,
    conditions: [],
    ...change,
  }
}

function up(change: Partial<Up> = {}): Up {
  return { state: 'up', entries: 1000, complete: true, indexing: false, volumes: [volume('C:\\')], conditions: [], ...change }
}

function condition(code: string, change: Partial<Condition> = {}, severity: Severity = 'warning'): Condition {
  return { severity, code, message: `message of ${code}`, count: 1, ...change }
}

const DOWN: IndexStatus = { state: 'down', severity: 'fatal', code: 'service.not_running', message: '' }

class Driver {
  state: IndexPage = initialIndexPage()

  send(event: IndexEvent): IndexEffect[] {
    const next = stepIndex(this.state, event)
    this.state = next.state
    return next.effects
  }

  entered(): number {
    const [effect] = this.send({ type: 'enter' })
    assert.equal(effect.type, 'ask')
    return effect.type === 'ask' ? effect.id : 0
  }

  answered(id: number, answer: IndexStatus): IndexEffect[] {
    return this.send({ type: 'answered', id, answer, now: NOW })
  }
}

let checks = 0
function check(name: string, run: () => void): void {
  try {
    run()
  } catch (error) {
    console.error(`FAILED: ${name}`)
    throw error
  }
  checks += 1
}

const asked = (effects: IndexEffect[]) => effects.filter((effect) => effect.type === 'ask')
const waits = (effects: IndexEffect[]) => effects.filter((effect) => effect.type === 'wait')

check('a settled index is asked once, and its drives named', () => {
  const d = new Driver()
  const effects = d.answered(d.entered(), up())
  assert.deepEqual(effects.map((effect) => effect.type), ['name'])
  assert.equal(canPause(d.state), false)
  assert.equal(shownStatus(d.state)?.entries, 1000)
})

check('an index at work is asked again after one wait, until it is done', () => {
  const d = new Driver()
  const [wait] = waits(d.answered(d.entered(), up({ indexing: true })))
  assert.ok(wait.type === 'wait' && wait.ms === REFRESH_MS)
  assert.equal(canPause(d.state), true)
  assert.deepEqual(d.send({ type: 'due', id: wait.id - 1 }), [], 'a wait replaced since says nothing')
  const [again] = asked(d.send({ type: 'due', id: wait.id }))
  assert.deepEqual(d.send({ type: 'due', id: wait.id }), [], 'a wait is due once')
  assert.ok(again.type === 'ask')
  assert.deepEqual(waits(d.answered(again.id, up())), [])
})

check('a service that is down or answers with an error is asked again', () => {
  for (const answer of [DOWN, { state: 'failed', message: 'no' } as const]) {
    const d = new Driver()
    assert.equal(waits(d.answered(d.entered(), answer)).length, 1)
  }
})

check('one question is in flight across visits, and an old answer frees the next', () => {
  const d = new Driver()
  const first = d.entered()
  d.send({ type: 'leave' })
  assert.deepEqual(d.send({ type: 'enter' }), [], 'the first is still being answered')
  const effects = d.answered(first, up({ entries: 5 }))
  assert.equal(asked(effects).length, 1)
  assert.equal(d.state.answer, null, 'an answer asked for by an earlier visit is not shown')
  d.send({ type: 'leave' })
  assert.deepEqual(d.answered(d.state.asking!.id, up()), [], 'nothing is asked with the page closed')
  assert.equal(d.state.asking, null)
})

check('leaving forgets what was shown, chosen and paused', () => {
  const d = new Driver()
  d.answered(d.entered(), up({ indexing: true }))
  d.send({ type: 'choose', path: 'C:\\' })
  d.send({ type: 'pause' })
  d.send({ type: 'leave' })
  assert.deepEqual({ ...d.state, visit: 0, ids: 0 }, initialIndexPage())
  d.entered()
  assert.equal(d.state.paused, false)
})

check('paused, nothing is asked and a late answer is dropped; resumed, it asks at once', () => {
  const d = new Driver()
  const [wait] = waits(d.answered(d.entered(), up({ indexing: true })))
  d.send({ type: 'pause' })
  assert.ok(wait.type === 'wait')
  assert.deepEqual(d.send({ type: 'due', id: wait.id }), [])
  assert.equal(canPause(d.state), true)
  const [ask] = asked(d.send({ type: 'resume' }))
  assert.ok(ask.type === 'ask')
  d.send({ type: 'pause' })
  assert.deepEqual(d.answered(ask.id, up({ entries: 7 })), [])
  assert.equal(shownStatus(d.state)?.entries, 1000)
  assert.equal(asked(d.send({ type: 'resume' })).length, 1)
})

check('names are asked for when the drives change, and an old answer is not used', () => {
  const d = new Driver()
  const volumes = [volume('C:\\'), volume('E:\\', { state: 'missing' }), volume('\\\\server\\share')]
  const [name] = d.answered(d.entered(), up({ indexing: true, volumes })).filter((effect) => effect.type === 'name')
  assert.ok(name.type === 'name')
  assert.deepEqual(name.paths, ['C:\\'], 'neither a share nor a drive that is away is looked at')
  const refresh = (next: Volume[]) => {
    const [ask] = asked(d.send({ type: 'due', id: d.state.waiting! }))
    assert.ok(ask.type === 'ask')
    return d.answered(ask.id, up({ indexing: true, volumes: next })).filter((effect) => effect.type === 'name')
  }
  assert.deepEqual(refresh(volumes), [])
  d.send({ type: 'named', visit: name.visit, drives: name.drives, names: NAMES })
  assert.equal(d.state.names, NAMES)
  assert.equal(refresh([volume('C:\\'), volume('E:\\')]).length, 1)
  assert.equal(d.state.names, NAMES, 'the old names stay until the new ones are told')
  d.send({ type: 'named', visit: name.visit, drives: name.drives, names: [] })
  assert.equal(d.state.names, NAMES)
})

check('a chosen drive stays chosen, and one that goes gives its place to the first', () => {
  const d = new Driver()
  d.answered(d.entered(), up({ indexing: true, volumes: [volume('C:\\'), volume('D:\\')] }))
  assert.equal(chosenVolume(d.state)?.path, 'C:\\')
  d.send({ type: 'choose', path: 'D:\\' })
  d.send({ type: 'toggle', problem: 'x' })
  assert.equal(d.state.expanded, 'x')
  assert.equal(chosenVolume(d.state)?.path, 'D:\\')
  const [ask] = asked(d.send({ type: 'due', id: d.state.waiting! }))
  assert.ok(ask.type === 'ask')
  d.answered(ask.id, up())
  assert.equal(chosenVolume(d.state)?.path, 'C:\\')
  d.send({ type: 'choose', path: 'C:\\' })
  assert.equal(d.state.expanded, null)
})

check('a failed answer keeps the last good one, a service that is gone does not', () => {
  const d = new Driver()
  d.answered(d.entered(), up({ indexing: true }))
  const next = (answer: IndexStatus) => {
    const [ask] = asked(d.send({ type: 'due', id: d.state.waiting! }))
    assert.ok(ask.type === 'ask')
    d.answered(ask.id, answer)
  }
  next({ state: 'failed', message: 'busy' })
  assert.equal(shownStatus(d.state)?.entries, 1000)
  next(DOWN)
  assert.equal(shownStatus(d.state), null)
})

check('details are copied one at a time, and what became of it is told', () => {
  const d = new Driver()
  d.answered(d.entered(), up())
  const [copy] = d.send({ type: 'copy', text: 'a' })
  assert.ok(copy.type === 'copy' && copy.text === 'a')
  assert.deepEqual(d.send({ type: 'copy', text: 'b' }), [])
  d.send({ type: 'copied', id: copy.id - 1, error: 'old' })
  assert.equal(d.state.copy?.pending, true)
  d.send({ type: 'copied', id: copy.id, error: null })
  assert.deepEqual(d.state.copy, { id: copy.id, pending: false, error: null })
})

check('the page is entered and left through the settings, from wherever they go', () => {
  let state: SettingsState = initialSettings()
  const send = (event: SettingsEvent) => {
    const next = stepSettings(state, event)
    state = next.state
    return next.effects.filter((effect) => effect.type === 'index')
  }
  send({ type: 'open' })
  assert.equal(state.index.open, false)
  assert.equal(send({ type: 'navigate', page: 'index' }).length, 1)
  assert.equal(state.index.open, true)
  assert.deepEqual(send({ type: 'navigate', page: 'index' }), [], 'already there')
  send({ type: 'back' })
  assert.equal(state.index.open, false)
  send({ type: 'navigate', page: 'index' })
  send({ type: 'hidden' })
  assert.equal(state.index.open, false)
})

check('the headline says the worst first', () => {
  assert.equal(headline(DOWN, NAMES).title, 'Search unavailable')
  assert.match(headline(DOWN, NAMES).detail, /isn't running/)
  assert.match(serviceSentence('service.not_running', false), /compass service start as administrator/)
  assert.match(serviceSentence('service.not_running', true), /sudo systemctl start compass/)
  assert.deepEqual(headline({ state: 'failed', message: 'busy' }, NAMES), {
    error: true,
    title: "The index status couldn't be read",
    detail: 'busy',
  })
  const c = volume('C:\\')
  const google = volume('G:\\', { state: 'unsupported', complete: false, files: 0, folders: 0 })
  assert.equal(
    headline(up({ volumes: [c, google] }), NAMES).detail,
    'New and changed files appear within seconds. Google Drive (G:) is not indexed.',
  )
  const reading = volume('D:\\', { state: 'indexing', complete: false })
  assert.equal(headline(up({ indexing: true, complete: false, volumes: [c, reading] }), NAMES).title, 'Indexing D:\\')
  const named = { ...reading, metadata_pending: true }
  assert.match(headline(up({ indexing: true, volumes: [named] }), NAMES).detail, /^File names are searchable/)
  assert.equal(headline(up({ indexing: true, volumes: [reading, { ...reading, path: 'E:\\' }] }), NAMES).title, 'Indexing 2 locations')
  assert.equal(headline(up({ indexing: true }), NAMES).title, 'Updating the index')
})

check('an incomplete index says where to look', () => {
  const bad = (path: string) => volume(path, { complete: false })
  const said = (...volumes: Volume[]) => headline(up({ complete: false, volumes }), NAMES).detail
  assert.equal(said(volume('C:\\'), bad('D:\\')), 'See D:\\ below.')
  assert.equal(said(bad('C:\\'), bad('D:\\')), 'See Windows (C:) and D:\\ below.')
  assert.equal(said(...['C:\\', 'D:\\', 'E:\\', 'F:\\'].map(bad)), 'See 4 locations below.')
  assert.equal(said(volume('C:\\')), 'The reason is below.')
})

check('a service older than the window says so', () => {
  assert.match(headline(up({ volumes: [] }), NAMES).detail, /older than this window/)
  assert.doesNotMatch(headline(up({ volumes: [], entries: 0 }), NAMES).detail, /older/)
})

check('the bar is filled exactly, whatever the number of drives', () => {
  for (const count of [1, 2, 23, 26, 60, 319, 320, 321, 400]) {
    for (const counts of [Array(count).fill(0), Array(count).fill(5), Array.from({ length: count }, (_, at) => 10 ** (at % 7))]) {
      const parts = segments(counts.map((files, at) => volume(`${at}`, { files, folders: 0 })))
      const last = parts[parts.length - 1]
      assert.ok(Math.abs(last.left + last.width - BAR_WIDTH) < 1e-6, `${count} drives end at ${last.left + last.width}`)
      assert.ok(parts.every((part) => part.width > 0), `${count} drives`)
    }
  }
  assert.deepEqual(barWidths([]), [])
})

check('widths follow the counts, and no drive is too narrow to click', () => {
  assert.deepEqual(barWidths([0, 0]), [319, 319])
  const [large, small] = barWidths([1_000_000, 1])
  assert.deepEqual([large, small], [612, 26])
  const [a, b, c] = barWidths([600, 300, 1])
  assert.equal(c, 26)
  assert.ok(Math.abs(a - 2 * b) < 1e-9, 'the others keep their proportion')
})

check('amber marks only what cannot be read', () => {
  assert.equal(markOf(volume('C:\\')), 'none')
  assert.equal(markOf(volume('C:\\', { state: 'indexing', complete: false })), 'none')
  assert.equal(markOf(volume('C:\\', { state: 'indexing', complete: false, denied: 1 })), 'part')
  assert.equal(markOf(volume('C:\\', { complete: false })), 'part')
  assert.equal(markOf(volume('C:\\', { state: 'unreadable', complete: false })), 'whole')
  assert.equal(markOf(volume('C:\\', { state: 'missing', complete: false })), 'whole')
  assert.equal(markOf(volume('G:\\', { state: 'unsupported', complete: false })), 'hollow')
})

check('names, notes and numbers', () => {
  assert.equal(volumeName('C:\\', NAMES), 'Windows (C:)')
  assert.equal(volumeName('D:\\', NAMES), 'D:\\')
  assert.equal(volumeName('D:\\odd\u{10F000}', NAMES), 'D:\\odd\uFFFD')
  assert.equal(volumeName('\\\\server\\share', NAMES), '\\\\server\\share')
  assert.equal(formatCount(1835055), '1,835,055')
  assert.equal(volumeNote(volume('C:\\')), '1,000')
  assert.equal(volumeNote(volume('C:\\', { state: 'indexing' })), 'Indexing')
  assert.equal(volumeNote(volume('G:\\', { state: 'unsupported' })), 'Not indexed')
})

const fact = (of: Volume, label: string, linux = false) => facts(of, NAMES, NOW, linux).find((one) => one.label === label)

check('the facts of a drive', () => {
  assert.deepEqual(
    facts(volume('C:\\'), NAMES, NOW).map((one) => [one.label, one.value, one.warning]),
    [
      ['File system', 'NTFS', false],
      ['Names', 'Complete', false],
      ['Sizes and dates', 'Complete', false],
      ['Changes', 'Followed live', false],
      ['Last change', '2 min ago', false],
      ['Last scanned', 'Today, 14:30', false],
    ],
  )
  assert.deepEqual(fact(volume('C:\\', { denied: 1, complete: false }), 'Names')?.value, '1 item unreadable')
  assert.deepEqual(fact(volume('C:\\', { denied: 43, complete: false }), 'Names'), {
    label: 'Names',
    value: '43 items unreadable',
    warning: true,
  })
  const pending = volume('C:\\', { state: 'indexing', complete: false, metadata_pending: true, followed: 'unknown', last_scan_unix: null })
  assert.equal(fact(pending, 'Names')?.value, 'Complete')
  assert.equal(fact(pending, 'Sizes and dates')?.value, 'Being read')
  assert.equal(fact(pending, 'Changes')?.value, 'Followed after the scan')
  assert.equal(fact(pending, 'Last scanned')?.value, 'Never')
  assert.equal(fact(volume('D:\\', { followed: 'watch' }), 'Changes')?.value, 'Followed live, rescanned every 15 min')
  assert.equal(fact(volume('/', { followed: 'watch' }), 'Changes', true)?.value, 'Followed live')
  const unwatched = volume('/mnt', { followed: 'watch', conditions: [condition('watch.unavailable', { path: '/mnt' })] })
  for (const linux of [false, true]) assert.equal(fact(unwatched, 'Changes', linux)?.value, 'Rescanned every 15 min')
  assert.equal(fact(volume('D:\\', { last_update_unix: null }), 'Last change')?.value, 'None since the service started')
})

check('a drive that cannot be read claims nothing about itself', () => {
  const locked = volume('E:\\', { state: 'unreadable', complete: false, files: 0, folders: 0 })
  assert.equal(fact(locked, 'Names')?.value, 'None')
  assert.equal(fact({ ...locked, files: 3 }, 'Names')?.value, 'As last read')
  assert.deepEqual([fact(locked, 'Changes')?.value, fact(locked, 'Changes')?.warning], ['Not followed', true])
  const google = facts(volume('G:\\', { state: 'unsupported', complete: false }), NAMES, NOW)
  assert.deepEqual(google.map((one) => one.value), ['FAT32', 'No'])
  assert.equal(fact(locked, 'File system')?.value, 'Unknown')
})

check('the file system has its place before its name comes, on a drive only', () => {
  const labels = (of: Volume, names: DriveName[] | null) => facts(of, names, NOW).map((one) => one.label)
  assert.deepEqual(labels(volume('C:\\'), null), labels(volume('C:\\'), NAMES))
  assert.equal(facts(volume('C:\\'), null, NOW)[0].value, '')
  assert.equal(labels(volume('\\\\server\\share'), NAMES)[0], 'Names')
  assert.equal(labels(volume('E:\\', { state: 'missing' }), NAMES)[0], 'Names')
})

check('a disk of Linux is named with its whole path, and has its file system', () => {
  assert.equal(volumeName('/', LINUX_NAMES), 'fedora (/)')
  assert.equal(volumeName('/home', LINUX_NAMES), 'fedora (/home)')
  assert.equal(volumeName('/mnt/data', LINUX_NAMES), '/mnt/data')
  assert.equal(volumeName('/mnt/odd\u{10F000}', LINUX_NAMES), 'Odd (/mnt/odd\uFFFD)')
  assert.equal(volumeName('/home', null), '/home')
  const first = (of: Volume, names: DriveName[] | null) => facts(of, names, NOW).map((one) => [one.label, one.value])[0]
  assert.deepEqual(first(volume('/home'), LINUX_NAMES), ['File system', 'btrfs'])
  assert.deepEqual(first(volume('/mnt/data'), LINUX_NAMES), ['File system', 'ext4'])
  assert.deepEqual(first(volume('/home'), null), ['File system', ''])
  assert.deepEqual(first(volume('/srv/link'), LINUX_NAMES), ['File system', 'Unknown'])
  assert.deepEqual(first(volume('/mnt/data', { state: 'missing' }), LINUX_NAMES), ['Names', 'As last read'])
})

check('every location of Linux is asked for its name, but one that is not there', () => {
  const d = new Driver()
  const effects = d.answered(d.entered(), up({ volumes: [volume('/'), volume('/srv/files'), volume('/mnt/gone', { state: 'missing' })] }))
  assert.deepEqual(effects.map((effect) => effect.type === 'name' && effect.paths), [['/', '/srv/files']])
})

check('times are told by the day', () => {
  const at = (...date: [number, number, number, number, number]) => Math.floor(new Date(...date).getTime() / 1000)
  assert.equal(when(at(2026, 11, 22, 0, 0), NOW), 'Today, 00:00')
  assert.equal(when(at(2026, 11, 21, 23, 59), NOW), 'Yesterday, 23:59')
  assert.equal(when(at(2026, 11, 20, 23, 59), NOW), '20 December')
  assert.equal(when(at(2025, 11, 20, 9, 5), NOW), '20 December 2025')
  assert.equal(ago(NOW - 59, NOW), 'Just now')
  assert.equal(ago(NOW - 60, NOW), '1 min ago')
  assert.equal(ago(NOW - 3599, NOW), '59 min ago')
  assert.equal(ago(NOW - 3600, NOW), 'Today, 14:30')
})

check('problems are grouped by kind, the worst first, with what is not listed', () => {
  const found = volumeProblems(
    volume('C:\\', {
      complete: false,
      denied: 43,
      conditions: [
        condition('scan.journal_created', { path: 'C:\\' }, 'info'),
        condition('index.replaying', {}, 'info'),
        condition('scan.access_denied', { path: 'C:\\a' }),
        condition('scan.access_denied', { path: 'C:\\b', count: 3 }),
        condition('journal.read_failed', { path: 'c:/' }, 'error'),
      ],
    }),
  )
  assert.deepEqual(found.map((one) => one.code), ['journal.read_failed', 'scan.access_denied', 'scan.journal_created'])
  assert.deepEqual(found[0].places, [], 'the drive itself is not listed under itself')
  const denied = found[1]
  assert.equal(denied.title, "43 items can't be read")
  assert.deepEqual(denied.places.map((place) => place.count), [1, 3])
  assert.equal(denied.more, 39)
})

check('a Linux path is the drive only when it is written the same', () => {
  const denied = (path: string) => condition('scan.access_denied', { path })
  const places = (drive: string, path: string) => volumeProblems(volume(drive, { conditions: [denied(path)] }))[0].places
  assert.deepEqual(places('/', '/'), [])
  assert.deepEqual(places('/', '/\\'), [{ path: '/\\', count: 1 }])
  assert.deepEqual(places('/srv/Data', '/srv/data'), [{ path: '/srv/data', count: 1 }])
})

check('a code this window does not know keeps its message, each on its own', () => {
  const unknown = (message: string) => condition('new.code', { message })
  const found = volumeProblems(volume('C:\\', { conditions: [unknown('one'), unknown('two'), unknown('two')] }))
  assert.deepEqual(found.map((one) => one.title), ['one', 'two'])
})

check('what belongs to no drive is told apart, without counting the denials twice', () => {
  const denied = condition('scan.access_denied', { count: 40 })
  const store = condition('store.write_failed')
  const clean = up({ conditions: [denied, store] })
  assert.deepEqual(otherProblems(clean).map((one) => one.code), ['scan.access_denied', 'store.write_failed'])
  const counted = up({ conditions: [denied, store], volumes: [volume('C:\\', { denied: 43 })] })
  assert.deepEqual(otherProblems(counted).map((one) => one.code), ['store.write_failed'])
})

check('the copied details hold the state, the counts, the facts and the paths', () => {
  const status = up({
    complete: false,
    volumes: [volume('C:\\', { complete: false, denied: 5, conditions: [condition('scan.access_denied', { path: 'C:\\a', count: 2 })] })],
    conditions: [condition('store.write_failed')],
  })
  const text = details(status, null, NAMES, '1.3.0', NOW)
  const expected = [
    'Compass 1.3.0',
    '22 December 2026, 15:30',
    '',
    'Some files may be missing',
    'See Windows (C:) below.',
    '1,000 files and folders',
    '',
    'Windows (C:): ready',
    '  900 files, 100 folders',
    '  File system: NTFS',
    '  Names: 5 items unreadable',
    '  Sizes and dates: 5 items unreadable',
    '  Changes: Followed live',
    '  Last change: 2 min ago',
    '  Last scanned: Today, 14:30',
    "  warning: 5 items can't be read (scan.access_denied)",
    '    C:\\a (2)',
    '    and 3 more',
    '',
    'Compass',
    "  warning: The index can't be saved (store.write_failed)",
  ]
  assert.deepEqual(text.split('\n'), expected)
  assert.doesNotMatch(details(DOWN, status, NAMES, null, NOW), /files and folders/)
  assert.match(details({ state: 'failed', message: 'busy' }, status, NAMES, null, NOW), /busy[^]*Windows \(C:\)/)
})

class Dial {
  turns: Array<{ degrees: number; ms: number }> = []
  timers: Array<{ run: () => void; ms: number; live: boolean }> = []
  randoms: number[] = []

  needle() {
    return createNeedle({
      turn: (degrees, ms) => this.turns.push({ degrees, ms }),
      later: (run, ms) => {
        const timer = { run, ms, live: true }
        this.timers.push(timer)
        return () => (timer.live = false)
      },
      random: () => this.randoms.shift() ?? 0.5,
    })
  }

  elapse(): void {
    const timer = this.timers[this.timers.length - 1]
    assert.ok(timer.live)
    timer.run()
  }
}

check('the needle wanders with one timer, and seeking again changes nothing', () => {
  const dial = new Dial()
  const needle = dial.needle()
  needle.seek()
  needle.seek()
  assert.equal(dial.turns.length, 1)
  assert.equal(dial.timers.length, 1)
  for (let at = 0; at < 50; at++) dial.elapse()
  assert.equal(dial.turns.length, 51)
  assert.ok(dial.turns.every((turn) => turn.ms >= 600 && turn.ms <= 2200))
  assert.ok(dial.timers.every((timer, at) => timer.ms >= dial.turns[at].ms), 'a turn is never cut short')
})

check('the needle turns both ways, at different speeds, and sometimes waits', () => {
  const dial = new Dial()
  const needle = dial.needle()
  dial.randoms = [0.1, 0, 0, 0.9, 0.9, 1, 1, 0.1, 1]
  needle.seek()
  dial.elapse()
  assert.deepEqual(dial.turns, [{ degrees: -50, ms: 600 }, { degrees: 370, ms: 2200 }])
  assert.deepEqual(dial.timers.map((timer) => timer.ms), [600, 2800])
})

check('at rest the needle goes back to where it is drawn, by the short way, and stays', () => {
  const dial = new Dial()
  const needle = dial.needle()
  dial.randoms = [0.9, 1, 0.5, 0.9]
  needle.seek()
  assert.equal(dial.turns[0].degrees, 420)
  needle.rest(HOMING_MS)
  assert.deepEqual(dial.turns[1], { degrees: 360, ms: HOMING_MS })
  assert.equal(dial.timers[0].live, false)
  needle.seek()
  assert.equal(dial.timers.length, 2)
})

console.log(`all ${checks} index checks passed`)
