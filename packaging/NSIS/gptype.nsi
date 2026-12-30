; NSIS installer skeleton for gptype (Task 13).
; Build (on a machine with NSIS + MSVC-built gptype.exe):
;   makensis packaging\NSIS\gptype.nsi
; TODO(release): code-signing of gptype.exe and this installer
; (signtool sha256 /timestamp) before any public release; SmartScreen
; reputation depends on it. Not wired until signing cert is available.
Unicode True
Name "gptype"
OutFile "gptype-setup.exe"
InstallDir "$LOCALAPPDATA\Programs\gptype"
RequestExecutionLevel user
SetCompressor /SOLID lzma

Section "Install"
  SetOutPath "$INSTDIR"
  ; TODO(release): point at the MSVC release build output path (CI artifact).
  File "..\..\target\release\gptype.exe"

  CreateShortcut "$DESKTOP\gptype.lnk" "$INSTDIR\gptype.exe"
  CreateDirectory "$SMPROGRAMS\gptype"
  CreateShortcut "$SMPROGRAMS\gptype\gptype.lnk" "$INSTDIR\gptype.exe"
  CreateShortcut "$SMPROGRAMS\gptype\Uninstall gptype.lnk" "$INSTDIR\uninstall.exe"

  WriteUninstaller "$INSTDIR\uninstall.exe"
  ; Per-user uninstall registration (no admin rights needed).
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\gptype" \
    "DisplayName" "gptype"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\gptype" \
    "DisplayVersion" "0.1.0"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\gptype" \
    "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\gptype" \
    "NoModify" 1
SectionEnd

Section "Uninstall"
  Delete "$INSTDIR\gptype.exe"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$DESKTOP\gptype.lnk"
  RMDir /r "$SMPROGRAMS\gptype"
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\gptype"
SectionEnd
