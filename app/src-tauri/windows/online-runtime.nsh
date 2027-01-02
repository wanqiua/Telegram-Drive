; Use the same signed, on-demand prerequisites as the portable launcher.
!define RUNTIME_SCRIPT "${__FILEDIR__}\..\..\..\scripts\fork-portable\Start.ps1"
!macro NSIS_HOOK_PREINSTALL
  InitPluginsDir
  File "/oname=$PLUGINSDIR\Start.ps1" "${RUNTIME_SCRIPT}"
  nsExec::ExecToLog '"$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe" -NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$PLUGINSDIR\Start.ps1" -PrepareOnly'
  Pop $0
  StrCmp $0 "0" +3
    MessageBox MB_ICONSTOP|MB_OK "Could not prepare Microsoft VC++ x64 and WebView2. Install the runtimes from Microsoft and retry." /SD IDOK
    Abort
!macroend
