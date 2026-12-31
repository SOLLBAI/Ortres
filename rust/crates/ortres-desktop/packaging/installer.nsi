; The Windows installer of the native app, compiled by scripts/build-native-installer.ts.
; It puts a version in $INSTDIR\versions\<version> and leaves the rest to the launcher
; (rust/crates/ortres-app/src/app/update), which decides what starts. The updater runs it with /S /UNPACK, which fills that
; folder and names the version in Windows' list of apps. It closes no program: what is in use stops it instead.

Unicode true
ManifestDPIAware true
RequestExecutionLevel user
SetCompressor /SOLID lzma
CRCCheck force
SetOverwrite try

!include "LogicLib.nsh"
!include "FileFunc.nsh"
!include "MUI2.nsh"

!define MARKER "ortres-native.marker"
!define LAUNCHER "${PRODUCT_NAME}.exe"
!define UNINSTALLER "Uninstall ${PRODUCT_NAME}.exe"
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_ID}"

Name "${PRODUCT_NAME}"
OutFile "${OUT_FILE}"
BrandingText "${PRODUCT_NAME} ${VERSION}"
InstallDir "$LOCALAPPDATA\Programs\${PRODUCT_NAME}"
InstallDirRegKey HKCU "${UNINSTALL_KEY}" "InstallLocation"

VIProductVersion "${NUMERIC_VERSION}"
VIAddVersionKey /LANG=1033 "ProductName" "${PRODUCT_NAME}"
VIAddVersionKey /LANG=1033 "FileDescription" "${PRODUCT_NAME} Installer"
VIAddVersionKey /LANG=1033 "CompanyName" "${COMPANY}"
VIAddVersionKey /LANG=1033 "LegalCopyright" "MIT License"
VIAddVersionKey /LANG=1033 "FileVersion" "${VERSION}"
VIAddVersionKey /LANG=1033 "ProductVersion" "${VERSION}"

!define MUI_ICON "${ICON}"
!define MUI_UNICON "${ICON}"
!define MUI_FINISHPAGE_RUN "$INSTDIR\${LAUNCHER}"
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Var UnpackOnly
Var Folder
Var Tries

!macro Fail MESSAGE
  DetailPrint "${MESSAGE}"
  MessageBox MB_OK|MB_ICONSTOP "${MESSAGE}" /SD IDOK
  SetErrorLevel 2
  Abort
!macroend

; Windows lets a folder be moved while a program runs from it, but opens no running program for
; writing.
!macro FailIfInUse FOLDER PROGRAM
  ${If} ${FileExists} "${FOLDER}\${PROGRAM}"
    ClearErrors
    FileOpen $R9 "${FOLDER}\${PROGRAM}" a
    ${If} ${Errors}
      !insertmacro Fail "${PRODUCT_NAME} is running. Quit it from its icon in the notification area, then try again."
    ${EndIf}
    FileClose $R9
  ${EndIf}
!macroend

!macro FailIfVersionInUse FOLDER
  !insertmacro FailIfInUse "${FOLDER}" "ortres-desktop.exe"
  !insertmacro FailIfInUse "${FOLDER}" "ortres-launcher.exe"
  !insertmacro FailIfInUse "${FOLDER}" "ortresd\ortresd.exe"
  !insertmacro FailIfInUse "${FOLDER}" "server\t3.exe"
  !insertmacro FailIfInUse "${FOLDER}" "agent-host\m3-agent-host.exe"
  !insertmacro FailIfInUse "${FOLDER}" "acp-mcp-bridge\t3-acp-mcp-bridge.exe"
  !insertmacro FailIfInUse "${FOLDER}" "resource-monitor\t3-resource-monitor.exe"
!macroend

Function .onInit
  StrCpy $UnpackOnly 0
  ${GetParameters} $R0
  ClearErrors
  ${GetOptions} $R0 "/UNPACK" $R1
  ${IfNot} ${Errors}
    StrCpy $UnpackOnly 1
  ${EndIf}
FunctionEnd

Section "Install"
  ${IfNot} ${FileExists} "$INSTDIR\${MARKER}"
    ${If} $UnpackOnly == 1
      !insertmacro Fail "There is no installed copy to update."
    ${EndIf}
    ${DirState} "$INSTDIR" $R0
    ${If} $R0 == 1
      !insertmacro Fail "The folder $INSTDIR holds other files. Choose an empty one."
    ${EndIf}
  ${EndIf}

  StrCpy $Folder "$INSTDIR\versions\${VERSION}"
  !insertmacro FailIfVersionInUse "$Folder"

  ClearErrors
  SetOutPath "$INSTDIR"
  FileOpen $R0 "$INSTDIR\${MARKER}" w
  FileClose $R0
  RMDir /r "$Folder.partial"
  SetOutPath "$Folder.partial"
  File /r "${PAYLOAD}\*"
  SetOutPath "$INSTDIR"
  ${If} ${Errors}
    RMDir /r "$Folder.partial"
    !insertmacro Fail "Could not write the files of ${PRODUCT_NAME}. Check the free space on the disk, then try again."
  ${EndIf}

  RMDir /r "$Folder"
  ; A virus scanner may still read the new files.
  StrCpy $Tries 0
  ${Do}
    ClearErrors
    Rename "$Folder.partial" "$Folder"
    ${IfNot} ${Errors}
      ${ExitDo}
    ${EndIf}
    IntOp $Tries $Tries + 1
    ${If} $Tries >= 20
      !insertmacro Fail "Could not put the files of ${PRODUCT_NAME} in place. Try again in a moment."
    ${EndIf}
    Sleep 500
  ${Loop}

  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${VERSION}"
  ${If} $UnpackOnly == 0
    ClearErrors
    CopyFiles /SILENT "$Folder\ortres-launcher.exe" "$INSTDIR\${LAUNCHER}"
    File "/oname=$INSTDIR\icon.ico" "${ICON}"
    WriteUninstaller "$INSTDIR\${UNINSTALLER}"
    ${If} ${Errors}
      !insertmacro Fail "Could not write the files of ${PRODUCT_NAME}. Quit it if it is running, then try again."
    ${EndIf}

    WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "${PRODUCT_NAME}"
    WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\icon.ico"
    WriteRegStr HKCU "${UNINSTALL_KEY}" "Publisher" "${COMPANY}"
    WriteRegStr HKCU "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
    WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\${UNINSTALLER}"'
    WriteRegStr HKCU "${UNINSTALL_KEY}" "QuietUninstallString" '"$INSTDIR\${UNINSTALLER}" /S'
    WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoModify" 1
    WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoRepair" 1

    ; It checks every file before it makes this version the next to start.
    ClearErrors
    ExecWait '"$INSTDIR\${LAUNCHER}" --install ${VERSION}' $R0
    ${If} ${Errors}
    ${OrIf} $R0 != 0
      !insertmacro Fail "The files of ${PRODUCT_NAME} are damaged. Download the installer again."
    ${EndIf}
    CreateShortCut "$SMPROGRAMS\${PRODUCT_NAME}.lnk" "$INSTDIR\${LAUNCHER}" "" "$INSTDIR\icon.ico"
  ${EndIf}
SectionEnd

; Settings (%APPDATA%\ortres-native) and every server's data stay.
Section "Uninstall"
  ${IfNot} ${FileExists} "$INSTDIR\${MARKER}"
    !insertmacro Fail "There is no installed copy of ${PRODUCT_NAME} here."
  ${EndIf}
  FindFirst $R0 $R1 "$INSTDIR\versions\*"
  ${DoWhile} $R1 != ""
    ${If} $R1 != "."
    ${AndIf} $R1 != ".."
      !insertmacro FailIfVersionInUse "$INSTDIR\versions\$R1"
    ${EndIf}
    FindNext $R0 $R1
  ${Loop}
  FindClose $R0

  SetOutPath "$TEMP"
  RMDir /r "$INSTDIR\versions"
  RMDir /r "$INSTDIR\downloads"
  Delete "$INSTDIR\${LAUNCHER}"
  Delete "$INSTDIR\${LAUNCHER}.new"
  Delete "$INSTDIR\launcher-error.txt"
  Delete "$INSTDIR\app-error.txt"
  Delete "$INSTDIR\icon.ico"
  Delete "$INSTDIR\state.json"
  Delete "$INSTDIR\state.lock"
  Delete "$INSTDIR\updater.lock"
  Delete "$INSTDIR\started-*"
  Delete "$SMPROGRAMS\${PRODUCT_NAME}.lnk"
  DeleteRegKey HKCU "${UNINSTALL_KEY}"
  ; Windows got it from the app, for its notifications.
  DeleteRegKey HKCU "Software\Classes\AppUserModelId\${APP_ID}"
  Delete "$INSTDIR\${UNINSTALLER}"
  Delete "$INSTDIR\${MARKER}"
  ; Only when nothing else is in it.
  RMDir "$INSTDIR"
SectionEnd
