import { shown } from './paths.ts'
import { LINUX } from './platform.ts'
import { serviceSentence } from './service.ts'
import type { Condition, DriveName, IndexStatus, Severity, Volume } from './types'

type Up = Extract<IndexStatus, { state: 'up' }>
type Names = readonly DriveName[] | null

export const BAR_WIDTH = 640
const GAP = 2
const SMALLEST = 26
const SHADES = 4
const DAY = 24 * 60 * 60

const LANGUAGE = 'en-GB'
const numbers = new Intl.NumberFormat(LANGUAGE)
const plural = new Intl.PluralRules('en')
const clock = new Intl.DateTimeFormat(LANGUAGE, { hour: '2-digit', minute: '2-digit' })
const day = new Intl.DateTimeFormat(LANGUAGE, { day: 'numeric', month: 'long' })
const dayAndYear = new Intl.DateTimeFormat(LANGUAGE, { day: 'numeric', month: 'long', year: 'numeric' })

export function formatCount(count: number): string {
  return numbers.format(count)
}

function many(count: number, one: string): string {
  return `${formatCount(count)} ${plural.select(count) === 'one' ? one : `${one}s`}`
}

export function total(volume: Pick<Volume, 'files' | 'folders'>): number {
  return volume.files + volume.folders
}

export function isDrive(path: string): boolean {
  return /^[a-z]:\\$/i.test(path)
}

export function hasFileSystem(path: string): boolean {
  return isDrive(path) || path.startsWith('/')
}

export function volumeName(path: string, names: Names): string {
  const label = names?.find((name) => name.path === path)?.label
  const place = isDrive(path) ? path.slice(0, 2) : shown(path)
  return label ? `${label} (${place})` : shown(path)
}

export interface Headline {
  readonly error: boolean
  readonly title: string
  readonly detail: string
}

export function headline(status: IndexStatus, names: Names): Headline {
  if (status.state === 'down') return { error: true, title: 'Search unavailable', detail: serviceSentence(status.code) }
  if (status.state === 'failed') {
    return { error: true, title: "The index status couldn't be read", detail: status.message }
  }
  const older = status.volumes.length === 0 && status.entries > 0
  const plain = (title: string, detail: string): Headline => ({
    error: false,
    title,
    detail: older ? 'The Compass service is older than this window. Update it to see each drive.' : detail,
  })
  if (status.indexing) return plain(...indexingWords(status, names))
  if (!status.complete) return plain('Some files may be missing', whereToLook(status, names))
  const outside = status.volumes.filter((volume) => volume.state === 'unsupported')
  return plain(
    'Everything is indexed',
    [
      'New and changed files appear within seconds.',
      ...outside.map((volume) => `${volumeName(volume.path, names)} is not indexed.`),
    ].join(' '),
  )
}

function indexingWords(status: Up, names: Names): [string, string] {
  const busy = status.volumes.filter((volume) => volume.state === 'indexing')
  if (busy.length === 0) return ['Updating the index', 'Recent changes may be missing from the results.']
  const title = busy.length === 1 ? `Indexing ${volumeName(busy[0].path, names)}` : `Indexing ${busy.length} locations`
  const named = busy.every((volume) => volume.metadata_pending)
  return [
    title,
    named
      ? 'File names are searchable. Sizes and dates are still being read.'
      : "Files that aren't indexed yet are missing from the results.",
  ]
}

const NAMED_AT_MOST = 3

function whereToLook(status: Up, names: Names): string {
  const places = status.volumes
    .filter((volume) => !volume.complete && volume.state !== 'unsupported')
    .map((volume) => volumeName(volume.path, names))
  if (places.length === 0) return 'The reason is below.'
  if (places.length > NAMED_AT_MOST) return `See ${places.length} locations below.`
  return `See ${new Intl.ListFormat(LANGUAGE).format(places)} below.`
}

export type Mark = 'none' | 'part' | 'whole' | 'hollow'

export interface Segment {
  readonly path: string
  readonly left: number
  readonly width: number
  readonly shade: number
  readonly mark: Mark
  readonly indexing: boolean
}

export function segments(volumes: readonly Volume[]): Segment[] {
  const widths = barWidths(volumes.map(total))
  const gap = barGap(volumes.length)
  let left = 0
  return volumes.map((volume, at) => {
    const segment = {
      path: volume.path,
      left,
      width: widths[at],
      shade: Math.min(at, SHADES - 1),
      mark: markOf(volume),
      indexing: volume.state === 'indexing',
    }
    left += widths[at] + gap
    return segment
  })
}

function barGap(segments: number): number {
  return (segments - 1) * GAP < BAR_WIDTH ? GAP : 0
}

export function barWidths(counts: readonly number[]): number[] {
  if (counts.length === 0) return []
  const room = BAR_WIDTH - (counts.length - 1) * barGap(counts.length)
  const least = Math.min(SMALLEST, room / counts.length)
  const small = new Set<number>()
  for (;;) {
    const large = counts.map((_, at) => at).filter((at) => !small.has(at))
    const sum = large.reduce((all, at) => all + counts[at], 0)
    const rest = room - small.size * least
    const share = (at: number) => (sum === 0 ? rest / large.length : (rest * counts[at]) / sum)
    const raised = large.filter((at) => share(at) < least)
    if (raised.length === 0 || raised.length === large.length) {
      return counts.map((_, at) => (small.has(at) ? least : share(at)))
    }
    raised.forEach((at) => small.add(at))
  }
}

export function markOf(volume: Volume): Mark {
  switch (volume.state) {
    case 'unreadable':
    case 'missing':
      return 'whole'
    case 'unsupported':
      return 'hollow'
    case 'indexing':
      return volume.denied > 0 ? 'part' : 'none'
    default:
      return volume.complete ? 'none' : 'part'
  }
}

export function volumeNote(volume: Volume): string {
  switch (volume.state) {
    case 'indexing':
      return 'Indexing'
    case 'unreadable':
      return "Can't be read"
    case 'missing':
      return 'Not connected'
    case 'unsupported':
      return 'Not indexed'
    default:
      return formatCount(total(volume))
  }
}

export interface Fact {
  readonly label: string
  readonly value: string
  readonly warning: boolean
}

export function facts(volume: Volume, names: Names, now: number, linux = LINUX): Fact[] {
  const fact = (label: string, value: string, warning = false): Fact => ({ label, value, warning })
  const known = hasFileSystem(volume.path) && volume.state !== 'missing' ? [fact('File system', fileSystem(volume.path, names))] : []
  if (volume.state === 'unsupported') return [...known, fact('In the index', 'No')]
  const [contents, metadata] = coverage(volume)
  const lost = volume.state === 'unreadable' || volume.state === 'missing'
  return [
    ...known,
    fact('Names', contents.value, contents.warning),
    fact('Sizes and dates', metadata.value, metadata.warning),
    fact('Changes', lost ? 'Not followed' : followed(volume, linux), lost),
    fact('Last change', volume.last_update_unix === null ? 'None since the service started' : ago(volume.last_update_unix, now)),
    fact('Last scanned', volume.last_scan_unix === null ? 'Never' : when(volume.last_scan_unix, now)),
  ]
}

function fileSystem(path: string, names: Names): string {
  return names === null ? '' : (names.find((name) => name.path === path)?.file_system ?? 'Unknown')
}

type Coverage = Pick<Fact, 'value' | 'warning'>

function coverage(volume: Volume): [Coverage, Coverage] {
  const both = (value: string, warning: boolean): [Coverage, Coverage] => [
    { value, warning },
    { value, warning },
  ]
  if (volume.state === 'unreadable' || volume.state === 'missing') {
    return both(total(volume) > 0 ? 'As last read' : 'None', true)
  }
  if (volume.state === 'indexing') {
    const reading = { value: 'Being read', warning: false }
    return [volume.metadata_pending ? { value: 'Complete', warning: false } : reading, reading]
  }
  if (volume.denied > 0) return both(`${many(volume.denied, 'item')} unreadable`, true)
  return volume.complete ? both('Complete', false) : both('May be incomplete', true)
}

function followed(volume: Volume, linux: boolean): string {
  switch (volume.followed) {
    case 'journal':
      return 'Followed live'
    case 'watch':
      if (volume.conditions.some((one) => one.code === 'watch.unavailable')) return 'Rescanned every 15 min'
      return linux ? 'Followed live' : 'Followed live, rescanned every 15 min'
    default:
      return volume.state === 'indexing' ? 'Followed after the scan' : 'Not followed'
  }
}

export function when(unix: number, now: number): string {
  const then = new Date(unix * 1000)
  const today = new Date(now * 1000)
  const midnight = new Date(today.getFullYear(), today.getMonth(), today.getDate()).getTime() / 1000
  if (unix >= midnight) return `Today, ${clock.format(then)}`
  if (unix >= midnight - DAY) return `Yesterday, ${clock.format(then)}`
  return (then.getFullYear() === today.getFullYear() ? day : dayAndYear).format(then)
}

export function ago(unix: number, now: number): string {
  const seconds = now - unix
  if (seconds < 60) return 'Just now'
  if (seconds < 60 * 60) return `${Math.floor(seconds / 60)} min ago`
  return when(unix, now)
}

export interface Place {
  readonly path: string
  readonly count: number
}

export interface Problem {
  readonly key: string
  readonly code: string
  readonly tone: 'info' | 'warning' | 'error'
  readonly title: string
  readonly detail: string | null
  readonly places: readonly Place[]
  readonly more: number
}

type Words = (count: number, message: string) => [title: string, detail: string | null]

const WORDS: Readonly<Record<string, Words>> = {
  'scan.access_denied': (count) => [
    `${many(count, 'item')} can't be read`,
    'They may be missing, or shown without a size and date. Compass tries again every day.',
  ],
  'scan.failed': (count, message) =>
    count > 1
      ? [`${many(count, 'item')} couldn't be read`, 'They may be missing or out of date. Compass tries again within 15 minutes.']
      : ["Something couldn't be read", message],
  'scan.drive_unreadable': () => [
    "Compass can't read this drive",
    'It is locked, or the Compass service is denied access to it. What is on it may be missing or out of date.',
  ],
  'scan.drive_unsupported': () => ['This drive is not indexed', 'Only the account that uses it can open it, and the Compass service runs as another.'],
  'scan.drive_missing': () => ['This drive is not connected', 'It is indexed when it is back.'],
  'scan.journal_created': () => ['Change journal created', 'Compass created it to follow the changes on this drive.'],
  'watch.unavailable': () => ["Changes here can't be followed live", 'They are found by the scan every 15 minutes.'],
  'watch.events_lost': () => ['Some changes may have been missed', 'The next scan finds them.'],
  'journal.unplaceable': (count) => [`${many(count, 'change')} couldn't be placed`, 'The next scan finds them.'],
  'journal.read_failed': () => ["The change journal couldn't be read", 'The drive is scanned again.'],
  'store.write_failed': (_, message) => ["The index can't be saved", message],
  'store.corrupt': () => ['The saved index was damaged', 'Compass is building it again.'],
  'conditions.truncated': (count) => [`${many(count, 'more problem')} not listed`, null],
}

const PROGRESS: ReadonlySet<string> = new Set(['index.loading', 'index.replaying', 'index.metadata_pending'])
const TONES: Readonly<Record<Severity, Problem['tone']>> = { info: 'info', warning: 'warning', error: 'error', fatal: 'error' }
const ORDER: readonly Problem['tone'][] = ['error', 'warning', 'info']

export function volumeProblems(volume: Volume): Problem[] {
  return problems(volume.conditions, volume)
}

export function otherProblems(status: Up): Problem[] {
  const counted = status.volumes.some((volume) => volume.denied > 0)
  return problems(
    status.conditions.filter((condition) => !(counted && condition.code === 'scan.access_denied' && condition.path === undefined)),
    null,
  )
}

function problems(conditions: readonly Condition[], volume: Volume | null): Problem[] {
  const groups = new Map<string, Condition[]>()
  for (const condition of conditions) {
    if (PROGRESS.has(condition.code)) continue
    const known = condition.code in WORDS
    const key = [condition.severity, condition.code, ...(known ? [] : [condition.message])].join(' ')
    groups.set(key, [...(groups.get(key) ?? []), condition])
  }
  return [...groups]
    .map(([key, group]) => problem(key, group, volume))
    .sort((left, right) => ORDER.indexOf(left.tone) - ORDER.indexOf(right.tone))
}

function problem(key: string, group: readonly Condition[], volume: Volume | null): Problem {
  const { code, severity, message } = group[0]
  const told = group.reduce((sum, condition) => sum + condition.count, 0)
  const denied = code === 'scan.access_denied' && severity === 'warning' ? (volume?.denied ?? 0) : 0
  const count = Math.max(told, denied)
  const places = group.flatMap((condition) =>
    condition.path === undefined || samePath(condition.path, volume?.path) ? [] : [{ path: condition.path, count: condition.count }],
  )
  const listed = places.reduce((sum, place) => sum + place.count, 0)
  const [title, detail] = WORDS[code]?.(count, shown(message)) ?? [shown(message), null]
  const more = places.length === 0 ? 0 : Math.max(0, count - listed)
  return { key, code, tone: TONES[severity], title, detail, places, more }
}

function samePath(path: string, other: string | undefined): boolean {
  // A Linux path: a backslash is part of a name there, and so is the case.
  if (path.startsWith('/')) return path === other
  const plain = (text: string) => text.replaceAll('/', '\\').replace(/\\+$/, '').toLowerCase()
  return other !== undefined && plain(path) === plain(other)
}

export function details(status: IndexStatus, last: Up | null, names: Names, version: string | null, now: number): string {
  const { title, detail } = headline(status, names)
  const lines = [`Compass ${version ?? ''}`.trim(), `${dayAndYear.format(new Date(now * 1000))}, ${clock.format(new Date(now * 1000))}`, '', title, detail]
  const known = status.state === 'failed' ? last : status
  if (known === null || known.state !== 'up') return lines.join('\n')
  lines.push(`${formatCount(known.entries)} files and folders`)
  for (const volume of known.volumes) {
    lines.push('', `${volumeName(volume.path, names)}: ${volume.state}${volume.complete ? ', complete' : ''}`)
    lines.push(`  ${many(volume.files, 'file')}, ${many(volume.folders, 'folder')}`)
    lines.push(...facts(volume, names, now).map((fact) => `  ${fact.label}: ${fact.value}`))
    lines.push(...problemLines(volumeProblems(volume)))
  }
  const others = problemLines(otherProblems(known))
  if (others.length > 0) lines.push('', 'Compass', ...others)
  return lines.join('\n')
}

function problemLines(problems: readonly Problem[]): string[] {
  return problems.flatMap((problem) => [
    `  ${problem.tone}: ${problem.title} (${problem.code})`,
    ...problem.places.map(placeLine).map((line) => `    ${line}`),
    ...(problem.more > 0 ? [`    ${moreLine(problem)}`] : []),
  ])
}

export function placeLine(place: Place): string {
  const path = shown(place.path)
  return place.count > 1 ? `${path} (${formatCount(place.count)})` : path
}

export function moreLine(problem: Pick<Problem, 'more'>): string {
  return `and ${formatCount(problem.more)} more`
}
