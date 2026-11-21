// Payload types of the Rust <-> page contract. No imports: the search state
// module and the Node check script use them without the Tauri API.

export interface Appearance {
  theme: 'light' | 'dark' | null
  backdrop: boolean
}

export interface Entry {
  /** Full path with backslashes (`C:\Users\me\notes.txt`), or a drive root (`C:\`). */
  path: string
  /** Last component; for a drive root, `C:`. */
  name: string
  is_dir: boolean
  /** Windows attribute bits: 0x2 hidden, 0x4 system. */
  attributes: number
  /** Unix seconds. */
  modified: number | null
  /**
   * An application from the Start menu (issue #16): `path` is
   * `shell:AppsFolder\<launch name>`, `name` its display name. Absent for files.
   */
  app?: boolean
}

export type SearchReply = { seq: number } & (
  | {
      status: 'ok'
      entries: Entry[]
      complete: boolean
      warnings: string[]
      /** The service is still indexing: retry at the short pace. Absent means false (issue #5). */
      indexing?: boolean
      /** The service's conditions (issue #20). Not read by the page yet. */
      conditions?: Condition[]
    }
  | { status: 'empty' }
  | ({ status: 'invalid'; message: string } & Failure)
  | ({ status: 'not_running'; message: string } & Failure)
  | ({ status: 'not_responding'; message: string } & Failure)
  | ({ status: 'failed'; message: string } & Failure)
)

/**
 * The answer of a probe of the service (`compass://service`, issue #21):
 * whether it can be reached, and if not, the fatal condition saying why
 * (`service.not_running`, `service.not_responding`, `service.refused`).
 */
export type ServiceProbe = { seq: number } & (
  | { state: 'ok' }
  | { state: 'down'; severity: Severity; code: string; message: string }
)

/** `compass_core::Severity`. */
export type Severity = 'info' | 'warning' | 'error' | 'fatal'

/** `compass_core::Condition`: decide from `severity` and `code`, never `message`. */
export interface Condition {
  severity: Severity
  code: string
  message: string
  path?: string
  count: number
}

/** What a failed search is, as a condition (issue #20): a fatal one is the fatal screen (issue #21). */
interface Failure {
  severity?: Severity
  code?: string
}

export type ReplyStatus = SearchReply['status']

/** A flag read out of the typed text (`query_syntax::FlagView`). Offsets are UTF-16 units, as JS strings count. */
export interface FlagView {
  start: number
  end: number
  /** The flag as a chip keeps it; parsed again it is the same flag. */
  chip: string
  /** White space follows it: the user has typed past it. */
  finished: boolean
  /** Left out of the request: still being typed, or not yet valid. */
  draft: boolean
  /** What is wrong with a draft, shown once it is finished or after a pause. */
  problem: string | null
}

/** The answer of the `parse` command (`query_syntax::View`). */
export type ParseView = (
  | {
      /** `key` is the same for texts that send the same request. */
      status: 'search'
      key: string
    }
  /** Nothing to search for. */
  | { status: 'nothing' }
  /** The filters exclude each other: no rows, `notes` says why. */
  | { status: 'no_match' }
  | { status: 'invalid'; message: string }
) & {
  flags: FlagView[]
  /** Info notes: a repeated flag, types a category left out. */
  notes: Condition[]
  /** The rest of the word being typed, accepted with Tab. */
  completion: string | null
}
