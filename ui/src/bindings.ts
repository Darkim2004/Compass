// Generated from the launcher's Rust payload types by the compass-ui test `bindings`: do not edit.
// To regenerate, on Windows: $env:UPDATE_BINDINGS = "1"; cargo test -p compass-ui bindings; Remove-Item Env:UPDATE_BINDINGS

export type Severity = "info" | "warning" | "error" | "fatal";

export type Condition = { severity: Severity, code: string, message: string, path?: string, count: number, };

export type Entry = { path: string, name: string, is_dir: boolean, attributes: number, modified: number | null, app?: boolean, };

export type SearchReply = { seq: number, } & ({ "status": "ok", entries: Array<Entry>, complete: boolean, warnings: Array<string>, indexing: boolean, conditions: Array<Condition>, } | { "status": "empty" } | { "status": "invalid", message: string, severity: Severity, code: string, } | { "status": "not_running", message: string, severity: Severity, code: string, } | { "status": "not_responding", message: string, severity: Severity, code: string, } | { "status": "failed", message: string, severity: Severity, code: string, });

export type ServiceProbe = { seq: number, } & ({ "state": "ok" } | { "state": "down", severity: Severity, code: string, message: string, });

export type FlagView = { start: number, end: number, chip: string, finished: boolean, draft: boolean, problem: string | null, };

export type ParseView = { flags: Array<FlagView>, notes: Array<Condition>, completion: string | null, } & ({ "status": "search", key: string, } | { "status": "nothing" } | { "status": "no_match" } | { "status": "invalid", message: string, });

export type ForcedTheme = "light" | "dark";

export type Appearance = { theme: ForcedTheme | null, backdrop: boolean, };

export type WindowView = "bar" | "results" | "alert";
