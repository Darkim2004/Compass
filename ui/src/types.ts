export interface Appearance {
  theme: 'light' | 'dark' | null
  backdrop: boolean
}

export interface Entry {
  path: string
  name: string
  is_dir: boolean
  attributes: number
  modified: number | null
  app?: boolean
}

export type SearchReply = { seq: number } & (
  | {
      status: 'ok'
      entries: Entry[]
      complete: boolean
      warnings: string[]
      indexing?: boolean
      conditions?: Condition[]
    }
  | { status: 'empty' }
  | ({ status: 'invalid'; message: string } & Failure)
  | ({ status: 'not_running'; message: string } & Failure)
  | ({ status: 'not_responding'; message: string } & Failure)
  | ({ status: 'failed'; message: string } & Failure)
)

export type ServiceProbe = { seq: number } & (
  | { state: 'ok' }
  | { state: 'down'; severity: Severity; code: string; message: string }
)

export type Severity = 'info' | 'warning' | 'error' | 'fatal'

export interface Condition {
  severity: Severity
  code: string
  message: string
  path?: string
  count: number
}

interface Failure {
  severity?: Severity
  code?: string
}

export type ReplyStatus = SearchReply['status']

export interface FlagView {
  start: number
  end: number
  chip: string
  finished: boolean
  draft: boolean
  problem: string | null
}

export type ParseView = (
  | {
      status: 'search'
      key: string
    }
  | { status: 'nothing' }
  | { status: 'no_match' }
  | { status: 'invalid'; message: string }
) & {
  flags: FlagView[]
  notes: Condition[]
  completion: string | null
}
