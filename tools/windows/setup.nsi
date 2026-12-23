; Installiert Marbles unter Windows mit einem Doppelklick, für den angemeldeten Nutzer und ohne Fragen.
; Legt dasselbe an wie tools/website/install.ps1: Beide Wege und uninstall.ps1 passen zueinander.
; Eine Wallet fasst es nie an. Aufruf durch setup.sh.
Unicode true
ManifestDPIAware true
RequestExecutionLevel user
SetCompressor /SOLID lzma
SetDateSave off
!include LogicLib.nsh
!include x64.nsh
!include WinVer.nsh

Name "Marbles"
OutFile "${OUT}"
Icon "${ICON}"
InstallDir "$LOCALAPPDATA\Programs\Marbles"
BrandingText " "
ShowInstDetails nevershow
AutoCloseWindow true
VIProductVersion "${VERSION}.0"
VIAddVersionKey /LANG=0 "ProductName" "Marbles"
VIAddVersionKey /LANG=0 "FileDescription" "Marbles Setup"
VIAddVersionKey /LANG=0 "FileVersion" "${VERSION}"
VIAddVersionKey /LANG=0 "ProductVersion" "${VERSION}"
VIAddVersionKey /LANG=0 "CompanyName" "The Marbles project"
VIAddVersionKey /LANG=0 "LegalCopyright" "MIT license"

; Windows wählt die Sprache selbst, alles Unbekannte wird Englisch.
LoadLanguageFile "${NSISDIR}\Contrib\Language files\English.nlf"
LoadLanguageFile "${NSISDIR}\Contrib\Language files\German.nlf"
LangString TOO_OLD ${LANG_ENGLISH} "Marbles needs Windows 10 or 11, 64-bit."
LangString TOO_OLD ${LANG_GERMAN} "Marbles braucht Windows 10 oder 11 mit 64 Bit."
LangString OPEN ${LANG_ENGLISH} "Marbles is still open. Close it, then choose Retry."
LangString OPEN ${LANG_GERMAN} "Marbles ist noch offen. Schließ es und wähle dann „Wiederholen“."
LangString FAILED ${LANG_ENGLISH} "Marbles could not be installed. Is the disk full? Nothing was changed."
LangString FAILED ${LANG_GERMAN} "Marbles ließ sich nicht installieren. Ist die Festplatte voll? Es wurde nichts verändert."

LangString HALF ${LANG_ENGLISH} "Windows did not let Marbles.exe be replaced. Restart the computer, then open this file again. Your wallet is safe."
LangString HALF ${LANG_GERMAN} "Windows hat Marbles.exe nicht ersetzt. Starte den Computer neu und öffne diese Datei noch einmal. Deine Wallet ist sicher."

Page instfiles

Function .onInit
  ${IfNot} ${RunningX64}
  ${OrIfNot} ${AtLeastWin10}
    MessageBox MB_OK|MB_ICONSTOP "$(TOO_OLD)" /SD IDOK
    SetErrorLevel 2
    Quit
  ${EndIf}
FunctionEnd

!macro Remove
  Delete "$INSTDIR\Marbles.exe.new"
  Delete "$INSTDIR\README.txt.new"
  Delete "$INSTDIR\LICENSE.txt.new"
  Delete "$INSTDIR\THIRD-PARTY-LICENSES.txt.new"
  Delete "$INSTDIR\uninstall.ps1.new"
!macroend

!macro Replace NAME
  Delete "$INSTDIR\${NAME}"
  Rename "$INSTDIR\${NAME}.new" "$INSTDIR\${NAME}"
!macroend

Section
  ; Läuft Marbles noch, lässt sich die Datei nicht zum Schreiben öffnen.
  ${If} ${FileExists} "$INSTDIR\Marbles.exe"
    try:
    ClearErrors
    FileOpen $0 "$INSTDIR\Marbles.exe" a
    ${If} ${Errors}
      MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "$(OPEN)" /SD IDCANCEL IDRETRY try
      SetErrorLevel 3
      Quit
    ${EndIf}
    FileClose $0
  ${EndIf}

  ; Erst alles daneben, damit eine volle Platte auffällt, bevor sich etwas ändert.
  SetOutPath "$INSTDIR"
  SetOverwrite try
  ClearErrors
  File "/oname=Marbles.exe.new" "${FILES}/Marbles.exe"
  File "/oname=README.txt.new" "${FILES}/README.txt"
  File "/oname=LICENSE.txt.new" "${FILES}/LICENSE.txt"
  File "/oname=THIRD-PARTY-LICENSES.txt.new" "${FILES}/THIRD-PARTY-LICENSES.txt"
  File "/oname=uninstall.ps1.new" "${FILES}/uninstall.ps1"
  ${If} ${Errors}
    !insertmacro Remove
    MessageBox MB_OK|MB_ICONSTOP "$(FAILED)" /SD IDOK
    SetErrorLevel 4
    Quit
  ${EndIf}
  !insertmacro Replace "README.txt"
  !insertmacro Replace "LICENSE.txt"
  !insertmacro Replace "THIRD-PARTY-LICENSES.txt"
  !insertmacro Replace "uninstall.ps1"
  ClearErrors
  !insertmacro Replace "Marbles.exe"
  ${If} ${Errors}
    MessageBox MB_OK|MB_ICONSTOP "$(HALF)" /SD IDOK
    SetErrorLevel 5
    Quit
  ${EndIf}

  CreateShortCut "$SMPROGRAMS\Marbles.lnk" "$INSTDIR\Marbles.exe"
  !define ENTRY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Marbles"
  WriteRegStr HKCU "${ENTRY}" "DisplayName" "Marbles"
  WriteRegStr HKCU "${ENTRY}" "DisplayIcon" "$INSTDIR\Marbles.exe"
  WriteRegStr HKCU "${ENTRY}" "Publisher" "The Marbles project"
  WriteRegStr HKCU "${ENTRY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${ENTRY}" "UninstallString" 'powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$INSTDIR\uninstall.ps1"'
  WriteRegDWORD HKCU "${ENTRY}" "NoModify" 1
  WriteRegDWORD HKCU "${ENTRY}" "NoRepair" 1
SectionEnd

Function .onInstSuccess
  ${IfNot} ${Silent}
    Exec '"$INSTDIR\Marbles.exe"'
  ${EndIf}
FunctionEnd
