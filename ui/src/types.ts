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
      /**
       * The service is still indexing, or cannot be reached and only apps
       * answer: retry at the short pace. Absent means false (issue #5).
       */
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

/** What a failed search is, as a condition (issue #20). Not read by the page yet. */
interface Failure {
  severity?: Severity
  code?: string
}

export type ReplyStatus = SearchReply['status']
