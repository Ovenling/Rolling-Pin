Unicode true
RequestExecutionLevel user
ManifestDPIAware true
SetCompressor /SOLID lzma
!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "x64.nsh"
!define RUN_KEY "Software\Microsoft\Windows\CurrentVersion\Run"
!define BACKGROUND_COMMAND '"$INSTDIR\rolling-pind.exe" --background'
!define RUN_NAME "ing.ovenl.rolling_pin"
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\ing.ovenl.rolling_pin"
!define INSTALL_DIR "$LOCALAPPDATA\Programs\Rolling Pin"
!define SETTINGS_LINK "$SMPROGRAMS\Rolling Pin Settings.lnk"
!define MENU "$SMPROGRAMS\Rolling Pin"

Name "Rolling Pin"
OutFile "${OUTPUT}"
InstallDir "${INSTALL_DIR}"
BrandingText "Ovenling"
!define MUI_ICON "rolling-pin.ico"
!define MUI_UNICON "rolling-pin.ico"
!define MUI_ABORTWARNING
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_TEXT "$(DesktopLabel)"
!define MUI_FINISHPAGE_RUN_FUNCTION AddDesktopShortcut
!insertmacro MUI_PAGE_FINISH
!define MUI_UNCONFIRMPAGE
UninstPage custom un.ConfirmRemoval un.ReadRemoval
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "Russian"
LangString DesktopLabel ${LANG_ENGLISH} "Add a shortcut to the desktop"
LangString DesktopLabel ${LANG_RUSSIAN} "Добавить ярлык на рабочий стол"

LangString DeleteDataWarning ${LANG_ENGLISH} "This deletes settings, logs and other data in Rolling Pin’s app folders. Images saved elsewhere are kept."
LangString DeleteDataWarning ${LANG_RUSSIAN} "Будут удалены настройки, журналы и другие данные из папок Rolling Pin. Изображения в других папках сохранятся."
!macro AppDataFolders
  !insertmacro DeleteAppFolder "$APPDATA" "ing.ovenl.rolling_pin"
  !insertmacro DeleteAppFolder "$LOCALAPPDATA" "ing.ovenl.rolling_pin"
!macroend
!include "uninstall-data.nsh"

VIProductVersion "${VERSION}.0"
VIFileVersion "${VERSION}.0"
VIAddVersionKey /LANG=${LANG_ENGLISH} "ProductName" "Rolling Pin"
VIAddVersionKey /LANG=${LANG_ENGLISH} "CompanyName" "Ovenling"
VIAddVersionKey /LANG=${LANG_ENGLISH} "FileDescription" "Rolling Pin Setup"
VIAddVersionKey /LANG=${LANG_ENGLISH} "LegalCopyright" "Copyright (c) 2026 Yan Li"
VIAddVersionKey /LANG=${LANG_ENGLISH} "FileVersion" "${VERSION}"
VIAddVersionKey /LANG=${LANG_ENGLISH} "ProductVersion" "${VERSION}"

; Never terminate an unrelated daemon or discard ephemeral pins on upgrade.
!macro CheckFile FILE
  ${If} ${FileExists} "$INSTDIR\${FILE}"
    ${Do}
      ClearErrors
      FileOpen $0 "$INSTDIR\${FILE}" a
      ${IfNot} ${Errors}
        FileClose $0
        ${ExitDo}
      ${EndIf}
      MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "Quit Rolling Pin before continuing. Unsaved pins disappear when Rolling Pin exits." /SD IDCANCEL IDRETRY +3
      SetErrorLevel 2
      Abort
    ${Loop}
  ${EndIf}
!macroend

!macro CheckPayload
  !insertmacro CheckFile "rolling-pin.exe"
  !insertmacro CheckFile "rolling-pind.exe"
  !insertmacro CheckFile "rolling_pin_app.dll"
  !insertmacro CheckFile "rolling-pin-browser-host.exe"
!macroend

; Preserve pre-existing shortcuts and ones the user replaces after setup.
!macro Shortcut KEY PATH ARGS
  ${IfNot} ${FileExists} "${PATH}"
    ClearErrors
    CreateShortcut "${PATH}" "$INSTDIR\rolling-pind.exe" "${ARGS}"
    ${IfNot} ${Errors}
      GetFileTime "${PATH}" $0 $1
      WriteRegStr HKCU "${UNINSTALL_KEY}" "${KEY}" "$0.$1"
    ${EndIf}
  ${EndIf}
!macroend

!macro RemoveShortcut KEY PATH
  ${If} ${FileExists} "${PATH}"
    ReadRegStr $2 HKCU "${UNINSTALL_KEY}" "${KEY}"
    GetFileTime "${PATH}" $0 $1
    ${If} $2 == "$0.$1"
      Delete "${PATH}"
    ${EndIf}
  ${EndIf}
!macroend

Section "Rolling Pin" Application
  !insertmacro CheckPayload
  SetOutPath "$INSTDIR"
  File "${BIN}/rolling-pin.exe"
  File "${BIN}/rolling-pind.exe"
  File "${BIN}/rolling_pin_app.dll"
  File "${BIN}/rolling-pin-browser-host.exe"
  File "../../LICENSE"
  File "${NOTICES}"
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "Rolling Pin"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "Publisher" "Ovenling"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\rolling-pind.exe"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKCU "${UNINSTALL_KEY}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoRepair" 1
  ; Retire only links whose ownership timestamps still match.
  !insertmacro RemoveShortcut "DesktopShortcut" "$DESKTOP\Rolling Pin.lnk"
  !insertmacro RemoveShortcut "StartShortcut" "${MENU}\Rolling Pin.lnk"
  !insertmacro RemoveShortcut "ClipboardShortcut" "${MENU}\Pin from clipboard.lnk"
  !insertmacro RemoveShortcut "SettingsShortcut" "${MENU}\Rolling Pin Settings.lnk"
  RMDir "${MENU}"
  !insertmacro Shortcut "SettingsLink" "${SETTINGS_LINK}" "--settings"
  nsExec::ExecToLog '"$INSTDIR\rolling-pin-browser-host.exe" install'
  Pop $0
  ${If} $0 != 0
    MessageBox MB_ICONEXCLAMATION "Rolling Pin is installed. Browser registration failed. Check for another installation before running rolling-pin-browser-host.exe install." /SD IDOK
    SetErrorLevel 3
  ${EndIf}
  ClearErrors
  WriteRegStr HKCU "${RUN_KEY}" "${RUN_NAME}" '${BACKGROUND_COMMAND}'
  ${If} ${Errors}
    MessageBox MB_ICONEXCLAMATION "Could not enable automatic startup." /SD IDOK
    SetErrorLevel 3
  ${EndIf}
  ${If} ${Silent}
    Call AddDesktopShortcut
  ${Else}
    ; Run registration only applies at the next sign-in.
    ClearErrors
    Exec '${BACKGROUND_COMMAND}'
    ${If} ${Errors}
      MessageBox MB_ICONEXCLAMATION "Could not start Rolling Pin in the background. Sign out and back in to retry."
      SetErrorLevel 3
    ${EndIf}
  ${EndIf}
SectionEnd

Function AddDesktopShortcut
  !insertmacro Shortcut "DesktopShortcut" "$DESKTOP\Rolling Pin.lnk" "--settings"
FunctionEnd

Function .onInit
  ${IfNot} ${RunningX64}
    MessageBox MB_ICONSTOP "Rolling Pin requires 64-bit Windows." /SD IDOK
    Abort
  ${EndIf}
  SetShellVarContext current
  SetRegView 64
  StrCpy $INSTDIR "${INSTALL_DIR}"
  ReadRegStr $0 HKCU "${UNINSTALL_KEY}" "InstallLocation"
  ${If} $0 == "$INSTDIR"
    Return
  ${EndIf}
  ${If} $0 != ""
  ${OrIf} ${FileExists} "$INSTDIR\*.*"
    MessageBox MB_ICONSTOP "A different installation or folder already exists. Move it before installing Rolling Pin." /SD IDOK
    SetErrorLevel 4
    Abort
  ${EndIf}
FunctionEnd

Section "Uninstall"
  SetShellVarContext current
  SetRegView 64
  ReadRegStr $0 HKCU "${UNINSTALL_KEY}" "InstallLocation"
  ${If} $0 != "$INSTDIR"
  ${OrIf} $0 != "${INSTALL_DIR}"
    MessageBox MB_ICONSTOP "This installation does not belong to the current user." /SD IDOK
    SetErrorLevel 4
    Abort
  ${EndIf}
  !insertmacro CheckPayload
  ${If} ${FileExists} "$INSTDIR\rolling-pin-browser-host.exe"
    nsExec::ExecToLog '"$INSTDIR\rolling-pin-browser-host.exe" uninstall'
    Pop $0
    ${If} $0 != 0
      MessageBox MB_ICONSTOP "Could not remove browser registration. Close the browser and retry." /SD IDOK
      SetErrorLevel 3
      Abort
    ${EndIf}
  ${EndIf}
  Call un.RemoveAppData
  !insertmacro RemoveShortcut "DesktopShortcut" "$DESKTOP\Rolling Pin.lnk"
  !insertmacro RemoveShortcut "SettingsLink" "${SETTINGS_LINK}"
  ReadRegStr $1 HKCU "${RUN_KEY}" "${RUN_NAME}"
  ${If} $1 == '${BACKGROUND_COMMAND}'
    DeleteRegValue HKCU "${RUN_KEY}" "${RUN_NAME}"
  ${EndIf}
  DeleteRegKey HKCU "${UNINSTALL_KEY}"
  Delete "$INSTDIR\THIRD-PARTY-NOTICES.txt"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\rolling-pin.exe"
  Delete "$INSTDIR\rolling-pind.exe"
  Delete "$INSTDIR\rolling_pin_app.dll"
  Delete "$INSTDIR\rolling-pin-browser-host.exe"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
SectionEnd
