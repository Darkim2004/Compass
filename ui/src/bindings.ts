// Generated from the launcher's Rust payload types by the compass-ui test `bindings`: do not edit.
// To regenerate, on Windows: $env:UPDATE_BINDINGS = "1"; cargo test -p compass-ui bindings; Remove-Item Env:UPDATE_BINDINGS

export type Severity = "info" | "warning" | "error" | "fatal";

export type Condition = { severity: Severity, code: string, message: string, path?: string, count: number, };

export type SettingRow = { page: string | null, symbol: string | null, own_font: boolean, };

export type Entry = { path: string, name: string, is_dir: boolean, attributes: number, modified: number | null, app?: boolean, setting?: SettingRow, };

export type SearchReply = { seq: number, generation: number, } & ({ "status": "ok", entries: Array<Entry>, complete: boolean, warnings: Array<string>, indexing: boolean, conditions: Array<Condition>, } | { "status": "empty" } | { "status": "invalid", message: string, severity: Severity, code: string, } | { "status": "not_running", message: string, severity: Severity, code: string, } | { "status": "not_responding", message: string, severity: Severity, code: string, } | { "status": "failed", message: string, severity: Severity, code: string, });

export type ServiceProbe = { seq: number, } & ({ "state": "ok" } | { "state": "down", severity: Severity, code: string, message: string, });

export type FlagView = { start: number, end: number, chip: string, finished: boolean, draft: boolean, problem: string | null, };

export type Answer = { value: string, ghost: string, };

export type ParseView = { flags: Array<FlagView>, notes: Array<Condition>, completion: string | null, answer: Answer | null, } & ({ "status": "search", key: string, } | { "status": "nothing" } | { "status": "no_match" } | { "status": "invalid", message: string, });

export type ForcedTheme = "light" | "dark";

export type Season = "christmas";

export type Appearance = { seq: number, theme: ForcedTheme | null, backdrop: boolean, season: Season | null, };

export type WindowView = "bar" | "results" | "settings" | "alert";

export type Surface = { tall: boolean, side: number, top: number, height: number, animate: boolean, serial: number, };

export type Theme = "system" | "light" | "dark";

export type Settings = { hotkey: string, theme: Theme, seasonal: boolean, limit: number, autostart: boolean, fuzzy: boolean, multi_word: boolean, currency: boolean, windows_settings: boolean, history: boolean, updates: boolean, open_key: string, open_folder_key: string, copy_path_key: string, };

export type Field = "hotkey" | "theme" | "seasonal" | "limit" | "autostart" | "fuzzy" | "multi_word" | "currency" | "windows_settings" | "history" | "updates" | "open_key" | "open_folder_key" | "copy_path_key";

export type Edit = { "field": "theme", "value": Theme } | { "field": "seasonal", "value": boolean } | { "field": "limit", "value": number } | { "field": "autostart", "value": boolean } | { "field": "fuzzy", "value": boolean } | { "field": "multi_word", "value": boolean } | { "field": "currency", "value": boolean } | { "field": "windows_settings", "value": boolean } | { "field": "history", "value": boolean } | { "field": "updates", "value": boolean } | { "field": "open_key", "value": string } | { "field": "open_folder_key", "value": string } | { "field": "copy_path_key", "value": string };

export type FieldNote = { field: Field, message: string, };

export type DesktopHotkey = { "kind": "keys", "keys": string } | { "kind": "no_keys" } | { "kind": "unsupported" };

export type SettingsView = { session: number, revision: number, settings: Settings, active_hotkey: string | null, desktop_hotkey: DesktopHotkey | null, hotkey_error: string | null, refused: FieldNote | null, unsaved: Array<Field>, errors: Array<FieldNote>, warnings: Array<FieldNote>, problem: string | null, installed: boolean, tray: boolean, version: string, };

export type RecordedHotkey = { session: number, attempt: number, hotkey: string, };

export type RecordAnswer = { recording: boolean, view: SettingsView | null, };

export type WindowKey = { field: Field, text: string, virtual_key: number, ctrl: boolean, alt: boolean, shift: boolean, taken: string | null, };

export type WindowKeys = { seq: number, keys: Array<WindowKey>, };

export type VolumeState = "ready" | "indexing" | "unreadable" | "unsupported" | "missing" | "unknown";

export type Followed = "journal" | "watch" | "unknown";

export type Volume = { conditions: Array<Condition>, path: string, state: VolumeState, complete: boolean, files: number, folders: number, metadata_pending: boolean, followed: Followed, denied: number, last_caught_up_unix: number | null, last_update_unix: number | null, last_scan_unix: number | null, };

export type IndexStatus = { "state": "up", entries: number, complete: boolean, indexing: boolean, volumes: Array<Volume>, conditions: Array<Condition>, } | { "state": "down", severity: Severity, code: string, message: string, } | { "state": "failed", message: string, };

export type DriveName = { path: string, label: string | null, file_system: string | null, };

export type UpdateStatus = { "state": "idle" } | { "state": "checking" } | { "state": "downloading", version: string, progress: number | null, } | { "state": "ready", version: string, } | { "state": "available", version: string, } | { "state": "installing", version: string, };

export type UpdateSnapshot = { seq: number, status: UpdateStatus, };

export type CheckOutcome = { "outcome": "latest", version: string, } | { "outcome": "found", version: string, } | { "outcome": "failed", message: string, } | { "outcome": "busy" };
