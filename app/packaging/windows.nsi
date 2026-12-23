Unicode true
RequestExecutionLevel user

!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "Sections.nsh"
!include "x64.nsh"

!define APP "Nearby Support"
!define APP_KEY "Software\Nearby Support\Installer"
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\NearbySupport"

Name "${APP}"
OutFile "${INSTALLER}"
InstallDir "$LOCALAPPDATA\Programs\Nearby Support"
InstallDirRegKey HKCU "${APP_KEY}" "InstallLocation"
SetCompressor /SOLID lzma
VIProductVersion "${APP_VERSION}.0"
VIAddVersionKey "ProductName" "${APP}"
VIAddVersionKey "FileDescription" "Nearby Support Setup"
VIAddVersionKey "FileVersion" "${APP_VERSION}"
VIAddVersionKey "LegalCopyright" "Nearby Support"

!define MUI_ICON "${ASSETS}/nearby-support.ico"
!define MUI_UNICON "${ASSETS}/nearby-support.ico"
!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_RUN "$INSTDIR\nearby-support.exe"
!define MUI_FINISHPAGE_RUN_PARAMETERS "--installed"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Section "Nearby Support (required)" SecCore
    SectionIn RO
    SetOutPath "$INSTDIR"
    SetOverwrite try
    ClearErrors
    File /oname=nearby-support.exe "${PAYLOAD}"
    IfErrors 0 +3
        MessageBox MB_OK|MB_ICONEXCLAMATION "Quit Nearby Support from the system tray, then run setup again." /SD IDOK
        Abort "Unable to replace Nearby Support."
    SetOverwrite on
    File "${ASSETS}/LiberationSans-LICENSE.txt"
    FileOpen $0 "$INSTDIR\installed.txt" w
    FileClose $0
    WriteUninstaller "$INSTDIR\Uninstall.exe"
    WriteRegStr HKCU "${APP_KEY}" "InstallLocation" "$INSTDIR"
    WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "${APP}"
    WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${APP_VERSION}"
    WriteRegStr HKCU "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
    WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\nearby-support.exe"
    WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
    WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoModify" 1
    WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoRepair" 1
SectionEnd

Section "Start menu shortcut" SecStartMenu
    CreateDirectory "$SMPROGRAMS\${APP}"
    CreateShortCut "$SMPROGRAMS\${APP}\${APP}.lnk" "$INSTDIR\nearby-support.exe" "--installed"
    WriteRegDWORD HKCU "${APP_KEY}" "StartMenuShortcut" 1
SectionEnd

Section /o "Desktop shortcut" SecDesktop
    CreateShortCut "$DESKTOP\${APP}.lnk" "$INSTDIR\nearby-support.exe" "--installed"
    WriteRegDWORD HKCU "${APP_KEY}" "DesktopShortcut" 1
SectionEnd

Section /o "Show how to pin to the taskbar" SecTaskbar
    IfSilent +2
    MessageBox MB_OK "Open Nearby Support, right-click its icon on the Windows taskbar, and choose Pin to taskbar. If it opens in the tray, select the Nearby Support tray icon to show its window first."
SectionEnd

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
    !insertmacro MUI_DESCRIPTION_TEXT ${SecCore} "Install or update the app. An update keeps the existing connection password and device ID."
    !insertmacro MUI_DESCRIPTION_TEXT ${SecStartMenu} "Add Nearby Support to the Windows Start menu."
    !insertmacro MUI_DESCRIPTION_TEXT ${SecDesktop} "Add Nearby Support to the desktop."
    !insertmacro MUI_DESCRIPTION_TEXT ${SecTaskbar} "Windows lets you pin the app from its taskbar icon after launch."
!insertmacro MUI_FUNCTION_DESCRIPTION_END

Function .onInit
    SetShellVarContext current
    SetRegView 64
    ${IfNot} ${RunningX64}
        MessageBox MB_OK|MB_ICONSTOP "Nearby Support requires 64-bit Windows." /SD IDOK
        Abort
    ${EndIf}
    ReadRegStr $0 HKCU "${APP_KEY}" "InstallLocation"
    ${If} $0 != ""
        ReadRegDWORD $0 HKCU "${APP_KEY}" "StartMenuShortcut"
        ${If} $0 != 1
            !insertmacro UnselectSection ${SecStartMenu}
        ${EndIf}
    ${EndIf}
    ReadRegDWORD $0 HKCU "${APP_KEY}" "DesktopShortcut"
    ${If} $0 == 1
        !insertmacro SelectSection ${SecDesktop}
    ${EndIf}
FunctionEnd

Section "Uninstall"
    SetShellVarContext current
    SetRegView 64
    ClearErrors
    Delete "$INSTDIR\nearby-support.exe"
    IfErrors 0 +3
        MessageBox MB_OK|MB_ICONEXCLAMATION "Quit Nearby Support from the system tray, then run uninstall again." /SD IDOK
        Abort
    ReadRegDWORD $0 HKCU "${APP_KEY}" "StartMenuShortcut"
    ${If} $0 == 1
        Delete "$SMPROGRAMS\${APP}\${APP}.lnk"
        RMDir "$SMPROGRAMS\${APP}"
    ${EndIf}
    ReadRegDWORD $0 HKCU "${APP_KEY}" "DesktopShortcut"
    ${If} $0 == 1
        Delete "$DESKTOP\${APP}.lnk"
    ${EndIf}
    Delete "$INSTDIR\installed.txt"
    Delete "$INSTDIR\LiberationSans-LICENSE.txt"
    Delete "$INSTDIR\Uninstall.exe"
    RMDir "$INSTDIR"
    DeleteRegKey HKCU "${UNINSTALL_KEY}"
    DeleteRegKey HKCU "${APP_KEY}"
SectionEnd
