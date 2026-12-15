; Moodify (Rust port) installer (NSIS 3.x, Modern UI 2)
; Build with packaging\stage.ps1 (stages the app into ..\dist\stage first),
; or manually: makensis Moodify.nsi  from this directory.
; Adapted from setup\Moodify.nsi (C++ build): same running-app guard and
; uninstall hygiene; the VC++ redistributable step is dropped because
; the Rust binary links the CRT statically.

Unicode true

SetCompressor /SOLID lzma
SetCompressorDictSize 64

!include "MUI2.nsh"
!include "LogicLib.nsh"

; Uninstall list: one Delete per staged file and one RMDir per staged folder,
; generated from the same stage folder that "File /r" extracts below.
!tempfile UNINSTALL_LIST
!system 'powershell.exe -NoProfile -ExecutionPolicy Bypass -File "${__FILEDIR__}\..\..\setup\write-uninstall-list.ps1" -Stage "${__FILEDIR__}\..\dist\stage" -Out "${UNINSTALL_LIST}"' = 0

Name "Moodify"
OutFile "..\dist\Moodify-Setup.exe"
InstallDir "$LOCALAPPDATA\Programs\Moodify"
InstallDirRegKey HKCU "Software\Moodify" "InstallLocation"
RequestExecutionLevel user

Icon "..\..\assets\icons\m.ico"
UninstallIcon "..\..\assets\icons\m.ico"

; Keep in sync with the root package version in rust\Cargo.toml.
VIProductVersion "0.1.0.0"
VIAddVersionKey "ProductName" "Moodify"
VIAddVersionKey "FileDescription" "Moodify Setup"
VIAddVersionKey "CompanyName" "Moodify"
VIAddVersionKey "FileVersion" "0.1.0.0"
VIAddVersionKey "LegalCopyright" "Moodify"

!define MUI_ICON "..\..\assets\icons\m.ico"
!define MUI_UNICON "..\..\assets\icons\m.ico"
!define MUI_FINISHPAGE_RUN "$INSTDIR\Moodify.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Launch Moodify"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"

; ---------------------------------------------------------------------------
; Running-app guard (fix for "Error opening file for writing: …\ffmpeg.exe").
;
; Extracting over a still-running Moodify locks every bundled binary the
; app holds open — Moodify.exe itself, the DSP pipeline's ffmpeg.exe
; child, and any in-flight yt-dlp.exe download. Before extracting (and
; before RMDir on uninstall) we therefore:
;   1. Detect Moodify.exe via tasklist; if running, confirm with the
;      user (Retry = close it and continue, Cancel = stop setup).
;   2. Close it gracefully first (taskkill without /F sends WM_CLOSE, so
;      settings/state are saved), polling for exit, then force-kill.
;   3. Stop any remaining ffmpeg.exe/yt-dlp.exe/Moodify.exe processes
;      whose image lives in $INSTDIR (orphaned helpers of a crashed
;      Moodify). Scoped by ExecutablePath via PowerShell so a user's
;      unrelated ffmpeg elsewhere on the system is never touched, and
;      excluding this setup/uninstaller process itself ($PID).
; The logic is identical for installer and uninstaller; the macro is
; expanded twice with a name prefix ("un." for the uninstaller copy).
; ---------------------------------------------------------------------------
Var MoodifyRunning
Var TaskListOutputA
Var TaskListOutputB
Var TaskListFound
Var ClosePolls

!macro IsMoodifyRunning PREFIX
Function ${PREFIX}IsMoodifyRunning
    StrCpy $MoodifyRunning 0
    nsExec::ExecToStack 'tasklist /FI "IMAGENAME eq Moodify.exe" /NH'
    Pop $TaskListOutputA
    Pop $TaskListOutputB
    ; A matching tasklist /NH row starts with the image name; a miss
    ; starts with "INFO: No tasks…". Checking the first 11 chars of
    ; either ExecToStack pop (order-independent) needs no substring
    ; plugin and stays uninstall-safe.
    StrCpy $TaskListFound $TaskListOutputA 11
    ${If} $TaskListFound == "Moodify.exe"
        StrCpy $MoodifyRunning 1
    ${EndIf}
    ${If} $MoodifyRunning == 0
        StrCpy $TaskListFound $TaskListOutputB 11
        ${If} $TaskListFound == "Moodify.exe"
            StrCpy $MoodifyRunning 1
        ${EndIf}
    ${EndIf}
FunctionEnd
!macroend

!macro CloseRunningMoodify PREFIX
Function ${PREFIX}CloseRunningMoodify
    Call ${PREFIX}IsMoodifyRunning
    ${While} $MoodifyRunning == 1
        MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION|MB_TOPMOST "Moodify is currently running, so its files cannot be replaced while it is open.$\r$\n$\r$\nClick Retry to close Moodify and continue, or Cancel to stop setup/uninstall." /SD IDRETRY IDRETRY ${PREFIX}crm_close IDCANCEL ${PREFIX}crm_abort
        ${PREFIX}crm_close:
        DetailPrint "Closing the running Moodify…"
        ; Graceful first: WM_CLOSE lets Moodify save its settings/state.
        ExecWait 'taskkill /IM Moodify.exe'
        StrCpy $ClosePolls 0
        ${While} $ClosePolls < 10
            Sleep 500
            Call ${PREFIX}IsMoodifyRunning
            ${If} $MoodifyRunning == 0
                ${Break}
            ${EndIf}
            IntOp $ClosePolls $ClosePolls + 1
        ${EndWhile}
        ${If} $MoodifyRunning == 1
            DetailPrint "Moodify did not exit, forcing it closed…"
            ExecWait 'taskkill /F /IM Moodify.exe'
            Sleep 800
        ${EndIf}
        Call ${PREFIX}IsMoodifyRunning
    ${EndWhile}
    Goto ${PREFIX}crm_done
    ${PREFIX}crm_abort:
    MessageBox MB_OK|MB_ICONSTOP|MB_TOPMOST "Setup was cancelled because Moodify is still running.$\r$\n$\r$\nClose Moodify (including from the system tray) and try again."
    Abort
    ${PREFIX}crm_done:
    ; Orphaned helpers (e.g. ffmpeg.exe left by a crashed Moodify) whose
    ; image is in $INSTDIR would still lock files; stop only those.
    DetailPrint "Checking for leftover Moodify helper processes in $INSTDIR..."
    ExecWait 'powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$PLUGINSDIR\kill-moodify-helpers.ps1" -InstDir "$INSTDIR"'
    Sleep 300
FunctionEnd
!macroend

!insertmacro IsMoodifyRunning ""
!insertmacro CloseRunningMoodify ""
!insertmacro IsMoodifyRunning "un."
!insertmacro CloseRunningMoodify "un."

Function .onInit
    InitPluginsDir
FunctionEnd

Function un.onInit
    InitPluginsDir
FunctionEnd

Section "Moodify" SecMain
    SetOutPath "$PLUGINSDIR"
    File "/oname=$PLUGINSDIR\kill-moodify-helpers.ps1" "kill-moodify-helpers.ps1"
    Call CloseRunningMoodify
    SetOutPath "$INSTDIR"
    File /r "..\dist\stage\*.*"

    ; No VC++ redistributable: the Rust binary is statically linked
    ; against the MSVC CRT (unlike the Qt build this was adapted from).

    WriteUninstaller "$INSTDIR\Uninstall.exe"

    CreateDirectory "$SMPROGRAMS\Moodify"
    CreateShortCut "$SMPROGRAMS\Moodify\Moodify.lnk" "$INSTDIR\Moodify.exe" "" "$INSTDIR\Moodify.exe" 0
    CreateShortCut "$SMPROGRAMS\Moodify\Uninstall Moodify.lnk" "$INSTDIR\Uninstall.exe" "" "$INSTDIR\Uninstall.exe" 0
    CreateShortCut "$DESKTOP\Moodify.lnk" "$INSTDIR\Moodify.exe" "" "$INSTDIR\Moodify.exe" 0

    WriteRegStr HKCU "Software\Moodify" "InstallLocation" "$INSTDIR"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Moodify" "DisplayName" "Moodify"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Moodify" "DisplayVersion" "0.1.0"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Moodify" "Publisher" "Moodify"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Moodify" "DisplayIcon" "$INSTDIR\Moodify.exe"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Moodify" "UninstallString" '"$INSTDIR\Uninstall.exe"'
    WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Moodify" "NoModify" 1
    WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Moodify" "NoRepair" 1

    ; No protocol handlers at install time: the discord-<id> handler is
    ; registered at runtime by Moodify itself (Discord sign-in), and
    ; moodify:// playlist links are pasted/imported in-app. The
    ; uninstall section deletes those keys for older installs.
SectionEnd

Section Uninstall
    SetOutPath "$PLUGINSDIR"
    File "/oname=$PLUGINSDIR\kill-moodify-helpers.ps1" "kill-moodify-helpers.ps1"
    Call un.CloseRunningMoodify
    Delete "$SMPROGRAMS\Moodify\Moodify.lnk"
    Delete "$SMPROGRAMS\Moodify\Uninstall Moodify.lnk"
    RMDir "$SMPROGRAMS\Moodify"
    Delete "$DESKTOP\Moodify.lnk"
    ; Remove only what this installer laid down. $INSTDIR may be a folder the
    ; user already had, so it is never deleted recursively: the list names every
    ; staged file, each folder is removed only when empty, and the install
    ; folder itself goes only if nothing else is left in it.
    !include "${UNINSTALL_LIST}"
    Delete "$INSTDIR\Uninstall.exe"
    RMDir "$INSTDIR"
    DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Moodify"
    DeleteRegKey HKCU "Software\Moodify"
    DeleteRegKey HKCU "Software\Classes\discord-1471077862894207160"
    DeleteRegKey HKCU "Software\Classes\moodify"
SectionEnd

; The uninstall list is only needed while compiling.
!delfile "${UNINSTALL_LIST}"
