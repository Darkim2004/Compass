; Compass's additions to Tauri's NSIS template (installerHooks in
; tauri.installer.conf.json). The template copies the files, writes the
; Installed apps entry and the all-users Start menu shortcut (with the
; AppUserModelID dev.compass.launcher) and ends the running launchers; these
; hooks hand the service, the PATH entry and the users' startup entries to
; compass-service.exe, so the installation logic stays in install.rs.
;
; This file is included before the template's own defines, so the functions
; below use literals; the macros expand later, inside the template's sections.

; A file that cannot be replaced (one another program holds open) stops the
; installation instead of being skipped. NSIS's default asks Abort, Retry or
; Ignore and, in a silent setup, ignores: the old file stayed and the template
; then recorded the new version. With this, the question is Retry or Cancel,
; a silent setup cancels (exit code 2), and .onInstFailed below runs before
; the new version is recorded: DisplayVersion keeps the earlier version, and
; CompassVersion the earlier one or what PREINSTALL seeded. It applies to
; every `File` compiled after it, that is all of the template's: each file
; is required.
AllowSkipFiles off

; One location: where the service runs from, the CLI route installs and the
; launcher's autostart check looks (a folder Users can write to would let
; them replace the LocalSystem service before its ACL is set).
!define MUI_DIRECTORYPAGE_TEXT_TOP "Compass is installed in this folder under Program Files, which its service runs from. It cannot be changed."

Function .onVerifyInstDir
  ${If} $INSTDIR != "$PROGRAMFILES64\Compass"
    Abort
  ${EndIf}
FunctionEnd

; When Compass is already installed, the template's reinstall page may run the
; installed uninstaller before installing. This variable, inherited by it,
; tells its PREUNINSTALL hook that it is part of an upgrade, so it keeps the
; service, the data and the users' startup entries.
!define MUI_CUSTOMFUNCTION_GUIINIT CompassGuiInit

Function CompassGuiInit
  System::Call 'kernel32::SetEnvironmentVariable(t "COMPASS_SETUP_UPGRADE", t "1")'
FunctionEnd

; Set once PREINSTALL has stopped the service, for .onInstFailed.
Var CompassServiceStopped
; Set by PREINSTALL in an update started by the launcher (/UPDATE), which
; exited as the setup started, for .onInstFailed.
Var CompassLauncherExited

; The installation failed (a launcher or the service that could not be
; stopped, a file that could not be replaced and was not retried, the
; service's setup step):
; start the service again rather than leave it stopped until the next boot,
; and, in an update started by the launcher, start the launcher again, since
; `/R` restarts it only after a success. The template defines no
; .onInstFailed; it runs after an Abort in the install section, in silent and
; passive mode too.
;
; The launcher is started through explorer.exe, which hands it to the
; desktop's shell, so it runs as the user and not elevated as this setup
; does. The template's RunAsUser cannot be used here: this file is included
; before the template registers its plugins. explorer.exe passes no
; arguments, so the launcher shows its window.
Function .onInstFailed
  ${If} $CompassServiceStopped == "1"
    nsExec::ExecToLog '"$INSTDIR\compass-service.exe" --start'
    Pop $0
  ${EndIf}
  ${If} $CompassLauncherExited == "1"
  ${AndIf} ${FileExists} "$INSTDIR\compass-ui.exe"
    Exec '"$WINDIR\explorer.exe" "$INSTDIR\compass-ui.exe"'
  ${EndIf}
FunctionEnd

!macro NSIS_HOOK_PREINSTALL
  ${If} $UpdateMode = 1
    StrCpy $CompassLauncherExited "1"
  ${EndIf}
  ; A silent install with /D skips the directory page.
  ${If} $INSTDIR != "$PROGRAMFILES64\Compass"
    MessageBox MB_ICONSTOP "Compass can only be installed in $PROGRAMFILES64\Compass." /SD IDOK
    Abort
  ${EndIf}
  ; The completion marker that POSTINSTALL writes, seeded before any file is
  ; copied when an existing installation has none (one made before the
  ; marker, or by `compass service install`): with the version its entry
  ; records, or 0.0.0, nothing completed. A setup that then fails keeps the
  ; update offered by the launcher (`offered` in update.rs). A first
  ; installation writes nothing here, so one that fails leaves no entry.
  ${If} ${FileExists} "$INSTDIR\compass-service.exe"
    ReadRegStr $1 SHCTX "${UNINSTKEY}" "CompassVersion"
    ${If} $1 == ""
      ReadRegStr $1 SHCTX "${UNINSTKEY}" "DisplayVersion"
      ${If} $1 == ""
        StrCpy $1 "0.0.0"
      ${EndIf}
      WriteRegStr SHCTX "${UNINSTKEY}" "CompassVersion" "$1"
    ${EndIf}
  ${EndIf}
  ; The service of an earlier setup, or of `compass service install` (which
  ; this setup adopts), holds its executable, and so does every running
  ; launcher: end and stop them before the files are replaced.
  ${If} ${FileExists} "$INSTDIR\compass-service.exe"
    DetailPrint "Closing the launchers and stopping the Compass service"
    !insertmacro CompassPrepareUpgrade
    StrCpy $CompassServiceStopped "1"
  ${EndIf}
!macroend

; The installed copy's `--installer-prepare` ends the launchers running from
; the install directory in every session (the template's own check, after
; this hook, reaches only the setup's session, and aborts after the service
; was stopped when another user's launcher runs), then stops the service. It
; exits with 0 once both are done, and with 2 (EXIT_NOT_INSTALLED in
; launch.rs) when there is no service, which is fine. Exit code 1 is an
; installed copy older than the flag (built before 1.0.0), which refuses it
; as an unknown argument: its service is stopped with `--stop`, as setups did
; then, and its launchers are left to the template's check. That `--stop`
; exits with 1 both when there is no service and when the stop failed, so a
; failure is settled by the Service Control Manager: `sc.exe query` exits
; with 1060 (ERROR_SERVICE_DOES_NOT_EXIST) when there is no service, which is
; fine, and anything else means a service that may still run. Any other code
; (3, EXIT_PREPARE_FAILED) leaves a launcher or the service running:
; replacing their files would fail partway, so the setup stops here, with
; the old version intact. `error` is the exit code nsExec returns when the
; program cannot be run at all.
!macro CompassPrepareUpgrade
  nsExec::ExecToLog '"$INSTDIR\compass-service.exe" --installer-prepare'
  Pop $0
  ${If} $0 == 1
    DetailPrint "An older Compass: stopping its service"
    nsExec::ExecToLog '"$INSTDIR\compass-service.exe" --stop'
    Pop $0
    ${If} $0 != 0
      nsExec::ExecToLog '"$SYSDIR\sc.exe" query CompassIndexService'
      Pop $0
      ${If} $0 == 1060
        StrCpy $0 2
      ${Else}
        ; The service exists, so the stop failed.
        StrCpy $0 3
      ${EndIf}
    ${EndIf}
  ${EndIf}
  ${If} $0 != 0
  ${AndIf} $0 != 2
    MessageBox MB_ICONSTOP "Compass could not close its launchers or stop its service (exit code $0), so nothing was changed. The details are in the list above." /SD IDOK
    Abort
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTINSTALL
  DetailPrint "Setting up the Compass service"
  nsExec::ExecToLog '"$INSTDIR\compass-service.exe" --installer-setup'
  Pop $0
  ${If} $0 != 0
    MessageBox MB_ICONSTOP "Compass could not set up its service (exit code $0). The details are in the list above." /SD IDOK
    Abort
  ${EndIf}
  ; The version this setup installed completely, which the launcher's
  ; updater compares with (`compass_service::setup_versions`). The template
  ; writes DisplayVersion earlier, before this hook, so a setup that failed
  ; here or while copying files leaves this at the version before it.
  WriteRegStr SHCTX "${UNINSTKEY}" "CompassVersion" "${VERSION}"
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ReadEnvStr $0 COMPASS_SETUP_UPGRADE
  ${If} $UpdateMode = 1
  ${OrIf} $0 == "1"
    ; An upgrade: the new setup replaces the files and updates the service.
    !insertmacro CompassPrepareUpgrade
  ${Else}
    ${If} $DeleteAppDataCheckboxState = 1
      nsExec::ExecToLog '"$INSTDIR\compass-service.exe" --installer-remove --purge'
    ${Else}
      nsExec::ExecToLog '"$INSTDIR\compass-service.exe" --installer-remove'
    ${EndIf}
    Pop $0
    ${If} $0 != 0
      MessageBox MB_ICONSTOP "Compass could not remove its service (exit code $0), so nothing was uninstalled. The details are in the list above." /SD IDOK
      Abort
    ${EndIf}
  ${EndIf}
!macroend
