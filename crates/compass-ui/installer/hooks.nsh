; Included before the template's own defines: the functions use literals.

; Ignoring a locked file in a silent setup would record the new version over the old file.
AllowSkipFiles off

!define MUI_DIRECTORYPAGE_TEXT_TOP "Compass is installed in this folder under Program Files, which its service runs from. It cannot be changed."

Function .onVerifyInstDir
  ${If} $INSTDIR != "$PROGRAMFILES64\Compass"
    Abort
  ${EndIf}
FunctionEnd

!define MUI_CUSTOMFUNCTION_GUIINIT CompassGuiInit

Function CompassGuiInit
  System::Call 'kernel32::SetEnvironmentVariable(t "COMPASS_SETUP_UPGRADE", t "1")'
FunctionEnd

Var CompassServiceStopped
Var CompassLauncherExited

; explorer.exe runs the launcher as the user, not elevated; RunAsUser is not registered yet here.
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
  ; Seeded before any file is copied, so that a setup that fails keeps the update offered.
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
  ${If} ${FileExists} "$INSTDIR\compass-service.exe"
    DetailPrint "Closing the launchers and stopping the Compass service"
    !insertmacro CompassPrepareUpgrade
    StrCpy $CompassServiceStopped "1"
  ${EndIf}
!macroend

; Exit codes: 0 done, 2 no service, 1 an installed copy too old to know the flag, 3 failed.
!macro CompassPrepareUpgrade
  nsExec::ExecToLog '"$INSTDIR\compass-service.exe" --installer-prepare'
  Pop $0
  ${If} $0 == 1
    DetailPrint "An older Compass: stopping its service"
    nsExec::ExecToLog '"$INSTDIR\compass-service.exe" --stop'
    Pop $0
    ${If} $0 != 0
      ; --stop exits 1 both without a service and after a failed stop: 1060 is no service.
      nsExec::ExecToLog '"$SYSDIR\sc.exe" query CompassIndexService'
      Pop $0
      ${If} $0 == 1060
        StrCpy $0 2
      ${Else}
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
  ; The template writes DisplayVersion earlier, so only this one says the setup completed.
  WriteRegStr SHCTX "${UNINSTKEY}" "CompassVersion" "${VERSION}"
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ReadEnvStr $0 COMPASS_SETUP_UPGRADE
  ${If} $UpdateMode = 1
  ${OrIf} $0 == "1"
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
