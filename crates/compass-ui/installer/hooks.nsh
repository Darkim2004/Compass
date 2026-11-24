; Compass's additions to Tauri's NSIS template (installerHooks in
; tauri.installer.conf.json). The template copies the files, writes the
; Installed apps entry and the all-users Start menu shortcut (with the
; AppUserModelID dev.compass.launcher) and ends the running launchers; these
; hooks hand the service, the PATH entry and the users' startup entries to
; compass-service.exe, so the installation logic stays in install.rs.
;
; This file is included before the template's own defines, so the functions
; below use literals; the macros expand later, inside the template's sections.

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

; The installation failed after PREINSTALL stopped the service (a file that
; could not be replaced, or the template's own check of running launchers):
; start the service again rather than leave it stopped until the next boot.
; The template defines no .onInstFailed; it runs after an Abort in the
; install section, in silent and passive mode too.
Function .onInstFailed
  ${If} $CompassServiceStopped == "1"
    nsExec::ExecToLog '"$INSTDIR\compass-service.exe" --start'
    Pop $0
  ${EndIf}
FunctionEnd

!macro NSIS_HOOK_PREINSTALL
  ; A silent install with /D skips the directory page.
  ${If} $INSTDIR != "$PROGRAMFILES64\Compass"
    MessageBox MB_ICONSTOP "Compass can only be installed in $PROGRAMFILES64\Compass." /SD IDOK
    Abort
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
; launch.rs) when there is no service, which is fine. Any other code leaves a
; launcher or the service running: replacing their files would fail partway,
; so the setup stops here, with the old version intact. `error` is the exit
; code nsExec returns when the program cannot be run at all.
!macro CompassPrepareUpgrade
  nsExec::ExecToLog '"$INSTDIR\compass-service.exe" --installer-prepare'
  Pop $0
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
