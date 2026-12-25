import { useEffect, useId, useLayoutEffect, useReducer, useRef } from 'react'
import type { CSSProperties, KeyboardEvent } from 'react'
import { shellIconUrl } from '../icons'
import { canPause, chosenVolume, shownStatus } from '../indexPage.ts'
import type { IndexEvent } from '../indexPage.ts'
import {
  BAR_WIDTH,
  details,
  facts,
  formatCount,
  headline,
  isDrive,
  moreLine,
  otherProblems,
  placeLine,
  segments,
  total,
  volumeName,
  volumeNote,
  volumeProblems,
} from '../indexStatus.ts'
import type { Fact, Headline, Problem, Segment } from '../indexStatus.ts'
import { hasFailed, isLoaded, load, shellIconPixels } from '../nativeIcons'
import { shown } from '../paths'
import { logsFeedback } from '../settings'
import type { Feedback, SettingsEvent, SettingsState } from '../settings'
import type { DriveName, IndexStatus, Volume } from '../types'
import { FOCUS_RING, FeedbackLines, LinkButton } from './controls'
import { Icon } from './icons'
import type { IconName } from './icons'

export const INDEX_HEADLINE = 'index-headline'
const COPY = 'index-copy'
const CHECKING: Headline = { error: false, title: 'Checking the index…', detail: '' }

const shade = (segment: Segment) => ({ '--shade': `var(--index-${segment.shade})` }) as CSSProperties
const tabId = (at: number) => `index-volume-${at}`

export function IndexScreen({ state, send }: { state: SettingsState; send: (event: SettingsEvent) => void }) {
  const page = state.index
  const act = (event: IndexEvent) => send({ type: 'index', event })
  const { answer, names, answeredAt } = page
  const status = shownStatus(page)
  const chosen = chosenVolume(page)
  const told = answer === null ? CHECKING : headline(answer, names)
  const others = status === null ? [] : otherProblems(status)
  const copy = () => {
    if (answer !== null) act({ type: 'copy', text: details(answer, page.last, names, state.view?.version ?? null, answeredAt) })
  }
  return (
    <div className="w-[640px] ml-5 flex flex-col pt-1.5 pb-2">
      <div className="flex min-h-[62px] items-end justify-between gap-6">
        <div className="min-w-0">
          <h2
            id={INDEX_HEADLINE}
            tabIndex={-1}
            className={`font-display text-[22px] leading-7 font-semibold text-balance outline-none ${answer === null ? 'index-checking' : ''} ${told.error ? 'text-error' : 'text-text'}`}
          >
            {told.title}
          </h2>
          <p className="mt-0.5 min-h-5 text-[13px] text-pretty text-muted select-text">{told.detail}</p>
        </div>
        {status !== null && (
          <div className="shrink-0 text-right">
            <div className="index-count font-display text-[40px] leading-11 font-semibold tracking-[-0.02em] text-text tabular-nums">
              {formatCount(status.entries)}
            </div>
            <div className="text-[12px] text-muted">files and folders</div>
          </div>
        )}
      </div>
      <div role="status" className="sr-only">
        {answer === null ? '' : told.title}
      </div>
      {status !== null && chosen !== null && (
        <Volumes volumes={status.volumes} chosen={chosen} names={names} expanded={page.expanded} now={answeredAt} act={act} />
      )}
      {others.length > 0 && (
        <div className="index-panel squircle mt-2.5 border border-edge bg-chip px-3.5 [--r:9px]">
          <Problems problems={others} scope="" expanded={page.expanded} act={act} />
        </div>
      )}
      <Actions
        status={answer}
        paused={page.paused}
        pausable={canPause(page)}
        onCopy={copy}
        onPause={() => act({ type: page.paused ? 'resume' : 'pause' })}
        onLogs={() => send({ type: 'openLogs' })}
      />
      <div className="flex flex-col pt-1">
        <FeedbackLines feedback={[...copyFeedback(page.copy), ...logsFeedback(state)]} />
      </div>
    </div>
  )
}

function copyFeedback(copy: SettingsState['index']['copy']): Feedback[] {
  if (copy === null || copy.pending) return []
  return [copy.error === null ? { tone: 'success', message: 'Details copied.' } : { tone: 'error', message: copy.error }]
}

function Volumes({
  volumes,
  chosen,
  names,
  expanded,
  now,
  act,
}: {
  volumes: readonly Volume[]
  chosen: Volume
  names: readonly DriveName[] | null
  expanded: string | null
  now: number
  act: (event: IndexEvent) => void
}) {
  const panel = useId()
  const parts = segments(volumes)
  const at = volumes.indexOf(chosen)
  const choose = (next: number) => {
    act({ type: 'choose', path: volumes[next].path })
    document.getElementById(tabId(next))?.focus({ preventScroll: true })
  }
  return (
    <>
      <div aria-hidden="true" className="index-uncover mt-4" style={{ width: BAR_WIDTH }}>
        <div className="index-bar relative h-[26px]">
          {parts.map((part, index) => (
            <div
              key={part.path}
              title={`${volumeName(part.path, names)}: ${volumeNote(volumes[index])}`}
              data-mark={part.mark}
              data-indexing={part.indexing || undefined}
              onMouseDown={(event) => event.preventDefault()}
              onClick={() => choose(index)}
              className="index-segment"
              style={{ ...shade(part), left: part.left, width: part.width }}
            />
          ))}
        </div>
        <div className="relative mt-1 h-[3px]">
          <span className="index-marker" style={{ translate: `${parts[at].left}px 0`, width: parts[at].width }} />
        </div>
      </div>
      <Legend volumes={volumes} parts={parts} names={names} chosen={at} panel={panel} onChoose={choose} />
      <div
        id={panel}
        role="tabpanel"
        aria-labelledby={tabId(at)}
        className="index-panel squircle mt-2.5 border border-edge bg-chip px-3.5 [--r:9px]"
      >
        {!isDrive(chosen.path) && (
          <p className="border-b border-edge py-1.5 text-[13px] text-text select-text [overflow-wrap:anywhere]">{shown(chosen.path)}</p>
        )}
        <Facts facts={facts(chosen, names, now)} />
        <Problems problems={volumeProblems(chosen)} scope={chosen.path} expanded={expanded} act={act} ruled />
      </div>
    </>
  )
}

function Legend({
  volumes,
  parts,
  names,
  chosen,
  panel,
  onChoose,
}: {
  volumes: readonly Volume[]
  parts: readonly Segment[]
  names: readonly DriveName[] | null
  chosen: number
  panel: string
  onChoose: (at: number) => void
}) {
  const focused = useRef<string | null>(null)
  useLayoutEffect(() => {
    if (focused.current === null || volumes.some((volume) => volume.path === focused.current)) return
    focused.current = null
    document.getElementById(tabId(chosen))?.focus({ preventScroll: true })
  }, [volumes, chosen])
  useEffect(
    () => () => {
      if (focused.current !== null) document.getElementById(INDEX_HEADLINE)?.focus({ preventScroll: true })
    },
    [],
  )
  const onKeyDown = (event: KeyboardEvent) => {
    const next = { ArrowRight: chosen + 1, ArrowLeft: chosen - 1, Home: 0, End: volumes.length - 1 }[event.key]
    if (next === undefined) return
    event.preventDefault()
    onChoose((next + volumes.length) % volumes.length)
  }
  return (
    <div role="tablist" aria-label="Volumes" onKeyDown={onKeyDown} className="-mx-2 mt-1 flex flex-wrap gap-1">
      {volumes.map((volume, at) => {
        const name = volumeName(volume.path, names)
        const mark = parts[at].mark
        return (
          <button
            key={volume.path}
            id={tabId(at)}
            type="button"
            role="tab"
            aria-selected={at === chosen}
            aria-controls={panel}
            tabIndex={at === chosen ? 0 : -1}
            title={name}
            onClick={() => onChoose(at)}
            onFocus={() => (focused.current = volume.path)}
            onBlur={() => (focused.current = null)}
            className={`index-tab squircle grid min-w-[104px] grid-cols-[12px_auto] items-center gap-x-2 pt-1 pr-3 pb-1.5 pl-2 text-left [--r:8px] ${at === chosen ? 'bg-selection' : 'hover:bg-chip/50'} ${FOCUS_RING}`}
          >
            <span aria-hidden="true" data-mark={mark} className="index-swatch squircle size-3 [--r:4px]" style={shade(parts[at])} />
            <span className="flex max-w-[190px] min-w-0 items-center gap-1.5 text-[13px] font-semibold text-text">
              {volume.state === 'unsupported' && <DriveIcon path={volume.path} />}
              <span className="truncate">{name}</span>
              {(mark === 'part' || mark === 'whole') && (
                <>
                  <Icon name="triangleAlert" size={14} className="shrink-0 text-warning" />
                  <span className="sr-only">, needs attention</span>
                </>
              )}
            </span>
            <span className="col-start-2 text-[12px] text-muted tabular-nums">{volumeNote(volume)}</span>
          </button>
        )
      })}
    </div>
  )
}

function DriveIcon({ path }: { path: string }) {
  const [, rerender] = useReducer((n: number) => n + 1, 0)
  const url = shellIconUrl(path, null, shellIconPixels())
  const ready = isLoaded(url)
  useEffect(() => {
    if (ready || hasFailed(url)) return
    let live = true
    void load(url).then((ok) => {
      if (ok && live) rerender()
    })
    return () => {
      live = false
    }
  }, [url, ready])
  if (!ready) return null
  return <img src={url} alt="" width={16} height={16} draggable={false} className="size-4 shrink-0" />
}

function Facts({ facts }: { facts: readonly Fact[] }) {
  const rows = Array.from({ length: Math.ceil(facts.length / 2) }, (_, at) => facts.slice(at * 2, at * 2 + 2))
  return (
    <dl className="index-facts relative">
      {rows.map((row) => (
        <div key={row[0].label} className="index-row grid min-h-[30px] grid-cols-2 gap-x-7">
          {row.map((fact) => (
            <div key={fact.label} className="flex items-center justify-between gap-3 text-[13px]">
              <dt className="shrink-0 text-muted">{fact.label}</dt>
              <dd className={`text-right select-text ${fact.warning ? 'text-warning' : 'text-text'}`}>{fact.value}</dd>
            </div>
          ))}
        </div>
      ))}
    </dl>
  )
}

const MARKS: Readonly<Record<Problem['tone'], { icon: IconName; color: string }>> = {
  info: { icon: 'info', color: 'text-muted' },
  warning: { icon: 'triangleAlert', color: 'text-warning' },
  error: { icon: 'circleAlert', color: 'text-error' },
}

function Problems({
  problems,
  scope,
  expanded,
  act,
  ruled = false,
}: {
  problems: readonly Problem[]
  scope: string
  expanded: string | null
  act: (event: IndexEvent) => void
  ruled?: boolean
}) {
  return problems.map((problem, at) => {
    const key = `${scope} ${problem.key}`
    const open = expanded === key
    const listed = problem.places.length > 0
    const words = (
      <>
        <Icon name={MARKS[problem.tone].icon} size={14} className={`mt-0.5 shrink-0 ${MARKS[problem.tone].color}`} />
        <span className="flex min-w-0 flex-1 flex-col">
          <span className="text-[13px] text-text">{problem.title}</span>
          {problem.detail !== null && <span className="text-[12px] text-muted [overflow-wrap:anywhere]">{problem.detail}</span>}
        </span>
        {listed && <Icon name="chevronRight" className={`mt-0.5 shrink-0 text-faint ${open ? 'rotate-90' : ''}`} />}
      </>
    )
    return (
      <div key={key} className={ruled || at > 0 ? 'border-t border-edge' : ''}>
        {listed ? (
          <button
            type="button"
            aria-expanded={open}
            onClick={() => act({ type: 'toggle', problem: key })}
            className={`squircle flex w-full gap-2 py-2 text-left [--r:6px] ${FOCUS_RING}`}
          >
            {words}
          </button>
        ) : (
          <div className="flex gap-2 py-2">{words}</div>
        )}
        {open && listed && (
          <ul className="pb-2 pl-[22px] text-[12px] text-muted select-text [overflow-wrap:anywhere]">
            {problem.places.map((place) => (
              <li key={place.path}>{placeLine(place)}</li>
            ))}
            {problem.more > 0 && <li>{moreLine(problem)}</li>}
          </ul>
        )}
      </div>
    )
  })
}

const SERVICE: Readonly<Record<IndexStatus['state'], string>> = {
  up: 'Running',
  down: 'Not reachable',
  failed: 'Running, with an error',
}

function Actions({
  status,
  paused,
  pausable,
  onCopy,
  onPause,
  onLogs,
}: {
  status: IndexStatus | null
  paused: boolean
  pausable: boolean
  onCopy: () => void
  onPause: () => void
  onLogs: () => void
}) {
  const onPauseButton = useRef(false)
  useLayoutEffect(() => {
    if (pausable || !onPauseButton.current) return
    onPauseButton.current = false
    document.getElementById(COPY)?.focus({ preventScroll: true })
  }, [pausable])
  return (
    <div className="flex items-center gap-4 pt-2.5">
      <span className={`flex ${status === null ? 'invisible' : ''}`}>
        <LinkButton id={COPY} onClick={onCopy}>
          Copy details
        </LinkButton>
      </span>
      {pausable && (
        <span className="flex" onFocus={() => (onPauseButton.current = true)} onBlur={() => (onPauseButton.current = false)}>
          <LinkButton onClick={onPause}>{paused ? 'Resume refresh' : 'Pause refresh'}</LinkButton>
        </span>
      )}
      <LinkButton onClick={onLogs}>Open log folder</LinkButton>
      <span className="ml-auto text-[12px] text-muted">
        {`Search service: ${status === null ? 'Checking…' : SERVICE[status.state]}`}
      </span>
    </div>
  )
}
