; Build both products with build-installer.ps1. Keep UTF-8 BOM.
Unicode true
!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "x64.nsh"
!include "WinVer.nsh"
!include "identity.nsh"
!include "base-payload.nsh"
!include "gpu-payload.nsh"

!ifdef WUBI_GPU_ONLY
  !define APP_NAME "牧龙五笔 GPU 加速包"
  !define MUI_WELCOMEPAGE_TEXT "为牧龙五笔添加 NVIDIA GPU 加速。已包含 CUDA 12 运行库，无需安装工具包。请先安装同版本基础包和兼容的 NVIDIA 驱动。$\r$\n$\r$\n加速包随基础包一起卸载。"
  !define MUI_FINISHPAGE_TEXT "加速包已安装。实际加速取决于显卡、驱动和可用显存。"
  SetCompressor zlib
!else
  !define APP_NAME "牧龙五笔"
  !define MUI_WELCOMEPAGE_TEXT "安装牧龙五笔输入法和本地翻译组件。$\r$\n$\r$\n首次安装将使用本机微软五笔词库生成码表。已有的码表、个人词库和设置会保留。$\r$\n$\r$\n翻译模型不随安装包提供。如需翻译，请在设置中选择本机模型文件。"
  !define MUI_FINISHPAGE_TEXT "请在新打开的程序中按 Win + 空格切换到牧龙五笔。$\r$\n$\r$\n以后可以从开始菜单打开牧龙五笔设置。"
  !define MUI_FINISHPAGE_RUN
  !define MUI_FINISHPAGE_RUN_FUNCTION OpenSettings
  !define MUI_FINISHPAGE_RUN_TEXT "打开牧龙五笔设置"
  SetCompressor /SOLID lzma
!endif
Name "${APP_NAME} ${PRODUCT_VERSION}"
OutFile "${OUTFILE}"
InstallDir "$PROGRAMFILES64\${WUBI_INSTALL_DIR}"
RequestExecutionLevel admin
BrandingText "${APP_NAME}"
VIProductVersion "${PRODUCT_VERSION}.0"
VIAddVersionKey "ProductName" "${APP_NAME}"
VIAddVersionKey "FileDescription" "${APP_NAME} 安装程序"
VIAddVersionKey "FileVersion" "${PRODUCT_VERSION}"
VIAddVersionKey "LegalCopyright" "牧龙五笔"
!define MUI_ICON "..\..\assets\mulong.ico"
!define MUI_UNICON "..\..\assets\mulong.ico"
!define MUI_ABORTWARNING
!insertmacro MUI_PAGE_WELCOME
!ifdef WUBI_GPU_ONLY
  !insertmacro MUI_PAGE_LICENSE "${PAYLOAD}\licenses\NVIDIA-CUDA-EULA.txt"
!else
  !insertmacro MUI_PAGE_LICENSE "${PAYLOAD}\licenses\llama.cpp-LICENSE.txt"
!endif
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!ifndef WUBI_GPU_ONLY
  !insertmacro MUI_UNPAGE_CONFIRM
  !insertmacro MUI_UNPAGE_INSTFILES
!endif
!insertmacro MUI_LANGUAGE "SimpChinese"

Var DisableOldGpu
Function .onInit
  ${IfNot} ${RunningX64}
  ${OrIfNot} ${AtLeastWin10}
    MessageBox MB_ICONSTOP|MB_OK "需要 64 位 Windows 10 或更高版本。"
    Abort
  ${EndIf}
  SetRegView 64
  ; Only install into the protected program directory, including on upgrade.
  StrCpy $INSTDIR "$PROGRAMFILES64\${WUBI_INSTALL_DIR}"
  !ifdef WUBI_GPU_ONLY
    Call RequireBaseInstall
  !else
    ${IfNot} ${FileExists} "$INSTDIR\${WUBI_TABLE}"
    ${AndIfNot} ${FileExists} "$WINDIR\${WUBI_MS_DIR}\${WUBI_MS_TABLE}"
      MessageBox MB_ICONSTOP|MB_OK "找不到本机五笔词库。请在 Windows 设置 → 语言 → 中文（简体）→ 语言选项中添加微软五笔，再重新安装。"
      Abort
    ${EndIf}
    ${If} ${FileExists} "$INSTDIR\${WUBI_GPU_BACKEND}"
      ReadRegStr $0 HKLM "${WUBI_UNINST_KEY}" "GgmlABI"
      ${If} $0 != "${GGML_ABI}"
        ; Script-based installs have no ABI registry value. Compare the same
        ; ordered SHA256 hashes as build-installer.ps1 before replacing files.
        nsExec::ExecToStack `"$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -Command "$$ErrorActionPreference='Stop'; $$dir=Join-Path $$env:ProgramFiles 'WubiIME'; $$hashes=foreach($$n in 'llama.dll','ggml.dll','ggml-base.dll'){(Get-FileHash -LiteralPath (Join-Path $$dir $$n) -Algorithm SHA256).Hash}; if (($$hashes -join '-') -ne '${GGML_ABI}') {exit 1}; exit 0"`
        Pop $0
        Pop $1
        ${If} $0 != 0
          MessageBox MB_OKCANCEL|MB_ICONEXCLAMATION "无法确认旧版 GPU 组件兼容。继续将停用旧加速组件并使用 CPU，之后可安装配套 GPU 加速包。无需卸载输入法。" IDOK +2
          Abort
          StrCpy $DisableOldGpu 1
        ${EndIf}
      ${EndIf}
    ${EndIf}
  !endif
FunctionEnd

; Stop only the installed AI executable, not arbitrary same-name processes.
!macro StopAI
  ${If} ${FileExists} "$INSTDIR\${WUBI_AI}"
    System::Call 'kernel32::SetEnvironmentVariableW(w "MULONG_AI_EXE", w "$INSTDIR\${WUBI_AI}") i .r0'
    nsExec::ExecToStack `"$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -Command "Get-Process -Name wubi-ai -ErrorAction SilentlyContinue | Where-Object { $$_.Path -eq $$env:MULONG_AI_EXE } | Stop-Process -Force -ErrorAction Stop; exit 0"`
    Pop $0
    Pop $1
    ${If} $0 != 0
      MessageBox MB_ICONSTOP|MB_OK "无法停止本地翻译服务。请关闭 wubi-ai.exe 后重试。"
      Abort
    ${EndIf}
  ${EndIf}
!macroend

!macro StopLex
  ${If} ${FileExists} "$INSTDIR\${WUBI_LEXD}"
    System::Call 'kernel32::SetEnvironmentVariableW(w "MULONG_LEXD_EXE", w "$INSTDIR\${WUBI_LEXD}") i .r0'
    nsExec::ExecToStack `"$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -Command "Get-Process -Name wubi-lexd -ErrorAction SilentlyContinue | Where-Object { $$_.Path -eq $$env:MULONG_LEXD_EXE } | Stop-Process -Force -ErrorAction Stop; exit 0"`
    Pop $0
    Pop $1
    ${If} $0 != 0
      MessageBox MB_ICONSTOP|MB_OK "无法停止本地词库服务。请关闭 wubi-lexd.exe 后重试。"
      Abort
    ${EndIf}
  ${EndIf}
!macroend

Function StartAI
  ReadRegStr $0 HKCU "${WUBI_RUN_KEY}" "${WUBI_RUN_VALUE}"
  ${If} $0 == '"$INSTDIR\${WUBI_AI}"'
    Exec '"$WINDIR\explorer.exe" "$INSTDIR\${WUBI_AI}"'
  ${EndIf}
FunctionEnd

Function StartLex
  ReadRegStr $0 HKCU "${WUBI_RUN_KEY}" "${WUBI_LEX_RUN_VALUE}"
  ${If} $0 == '"$INSTDIR\${WUBI_LEXD}"'
    Exec '"$WINDIR\explorer.exe" "$INSTDIR\${WUBI_LEXD}"'
  ${EndIf}
FunctionEnd

!ifdef WUBI_GPU_ONLY
Function RequireBaseInstall
  ReadRegStr $0 HKLM "${WUBI_UNINST_KEY}" "DisplayVersion"
  ReadRegStr $1 HKLM "${WUBI_UNINST_KEY}" "GgmlABI"
  ${If} $0 != "${PRODUCT_VERSION}"
  ${OrIf} $1 != "${GGML_ABI}"
  ${OrIfNot} ${FileExists} "$INSTDIR\${WUBI_DLL}"
  ${OrIfNot} ${FileExists} "$INSTDIR\llama.dll"
  ${OrIfNot} ${FileExists} "$INSTDIR\${WUBI_AI}"
  ${OrIfNot} ${FileExists} "$INSTDIR\${WUBI_LEXD}"
    MessageBox MB_ICONSTOP|MB_OK "请先安装配套的牧龙五笔 ${PRODUCT_VERSION} 基础包。"
    Abort
  ${EndIf}
FunctionEnd
Section "GPU 加速包"
  !insertmacro StopAI
  !insertmacro WUBI_GPU_PAYLOAD
  Call StartAI
SectionEnd
!else
Function OpenSettings
  Exec '"$WINDIR\explorer.exe" "$INSTDIR\${WUBI_SETTINGS}"'
FunctionEnd

Function InstallCodeTable
  ${If} ${FileExists} "$INSTDIR\${WUBI_TABLE}"
    Return
  ${EndIf}
  DetailPrint "正在从本机词库生成五笔码表…"
  Delete "$INSTDIR\${WUBI_TABLE}.new"
  nsExec::ExecToStack '"$INSTDIR\${WUBI_CLI}" import-lex "$WINDIR\${WUBI_MS_DIR}\${WUBI_MS_TABLE}" --out "$INSTDIR\${WUBI_TABLE}.new"'
  Pop $0
  Pop $1
  ${If} $0 == 0
    ClearErrors
    Rename "$INSTDIR\${WUBI_TABLE}.new" "$INSTDIR\${WUBI_TABLE}"
    ${IfNot} ${Errors}
      Return
    ${EndIf}
  ${EndIf}
  Delete "$INSTDIR\${WUBI_TABLE}.new"
  MessageBox MB_ICONSTOP|MB_OK "未能生成码表，输入法尚未注册。请检查微软五笔和磁盘空间后重试。$\r$\n$1"
  Abort
FunctionEnd

!macro Category GUID
  WriteRegStr HKLM "${WUBI_TIP_KEY}\Category\Item\${WUBI_CLSID}\${GUID}" "" ""
  WriteRegStr HKLM "${WUBI_TIP_KEY}\Category\Category\${GUID}\${WUBI_CLSID}" "" ""
!macroend
!define PROFILE_KEY "${WUBI_TIP_KEY}\LanguageProfile\${WUBI_LANGID}\${WUBI_PROFILE}"
Function RegisterTextService
  DeleteRegKey HKLM "${WUBI_TIP_KEY}\Category"
  ClearErrors
  WriteRegStr HKLM "${WUBI_CLSID_KEY}" "" "牧龙五笔"
  WriteRegStr HKLM "${WUBI_INPROC_KEY}" "" "$INSTDIR\${WUBI_DLL}"
  WriteRegStr HKLM "${WUBI_INPROC_KEY}" "ThreadingModel" "Apartment"
  WriteRegStr HKLM "${WUBI_TIP_KEY}" "" "牧龙五笔"
  WriteRegStr HKLM "${WUBI_TIP_KEY}\Category\Item\${WUBI_CLSID}" "Description" "${WUBI_DLL}"
  !insertmacro Category "${WUBI_CAT_KEYBOARD}"
  !insertmacro Category "${WUBI_CAT_IMMERSIVE}"
  !insertmacro Category "${WUBI_CAT_SYSTRAY}"
  WriteRegStr HKLM "${PROFILE_KEY}" "Description" "牧龙五笔"
  WriteRegDWORD HKLM "${PROFILE_KEY}" "Enable" 1
  WriteRegStr HKLM "${PROFILE_KEY}" "IconFile" "$INSTDIR\${WUBI_ICON}"
  WriteRegDWORD HKLM "${PROFILE_KEY}" "IconIndex" 0
  ${If} ${Errors}
    MessageBox MB_ICONSTOP|MB_OK "输入法注册失败，请检查管理员权限。"
    Abort
  ${EndIf}
  System::Call 'input.dll::InstallLayoutOrTip(w "${WUBI_PROFILE_STRING}", i 0) i .r0'
  ${If} $0 == 0
    MessageBox MB_ICONEXCLAMATION|MB_OK "请在 Windows 设置 → 语言 → 中文（简体）→ 语言选项中手动添加牧龙五笔。"
  ${EndIf}
FunctionEnd

; Loaded TIPs stay mapped in existing applications until the host closes.
!macro Retire FileName
  Delete "$INSTDIR\${FileName}.old-*"
  ${If} ${FileExists} "$INSTDIR\${FileName}"
    System::Call 'kernel32::GetTickCount() i .r0'
    ClearErrors
    Rename "$INSTDIR\${FileName}" "$INSTDIR\${FileName}.old-$0"
    ${If} ${Errors}
      MessageBox MB_ICONSTOP|MB_OK "无法更新 ${FileName}。请关闭正在使用它的程序后重试。"
      Abort
    ${EndIf}
  ${EndIf}
!macroend
Section "牧龙五笔"
  SetShellVarContext all
  SetOutPath "$INSTDIR"
  !insertmacro StopAI
  !insertmacro StopLex
  ${If} $DisableOldGpu == 1
    !insertmacro Retire "${WUBI_GPU_BACKEND}"
  ${EndIf}
  !insertmacro Retire "${WUBI_SETTINGS}"
  !insertmacro Retire "${WUBI_LEXD}"
  !insertmacro Retire "${WUBI_DLL}"
  !insertmacro WUBI_CORE_PAYLOAD
  Call InstallCodeTable
  !insertmacro WUBI_AI_PAYLOAD
  ClearErrors
  WriteUninstaller "$INSTDIR\${WUBI_UNINSTALLER}"
  WriteRegStr HKLM "${WUBI_UNINST_KEY}" "DisplayName" "牧龙五笔"
  WriteRegStr HKLM "${WUBI_UNINST_KEY}" "DisplayVersion" "${PRODUCT_VERSION}"
  WriteRegStr HKLM "${WUBI_UNINST_KEY}" "GgmlABI" "${GGML_ABI}"
  WriteRegStr HKLM "${WUBI_UNINST_KEY}" "DisplayIcon" "$INSTDIR\${WUBI_ICON}"
  WriteRegStr HKLM "${WUBI_UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKLM "${WUBI_UNINST_KEY}" "UninstallString" '"$INSTDIR\${WUBI_UNINSTALLER}"'
  WriteRegDWORD HKLM "${WUBI_UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKLM "${WUBI_UNINST_KEY}" "NoRepair" 1
  ${If} ${Errors}
    MessageBox MB_ICONSTOP|MB_OK "未能创建卸载程序或系统卸载项，请检查安装目录和权限后重试。"
    Abort
  ${EndIf}
  CreateShortcut "$SMPROGRAMS\卸载牧龙五笔.lnk" "$INSTDIR\${WUBI_UNINSTALLER}"
  CreateShortcut "$SMPROGRAMS\牧龙五笔设置.lnk" "$INSTDIR\${WUBI_SETTINGS}" "" "$INSTDIR\${WUBI_ICON}"
  Call RegisterTextService
  WriteRegStr HKCU "${WUBI_RUN_KEY}" "${WUBI_RUN_VALUE}" '"$INSTDIR\${WUBI_AI}"'
  WriteRegStr HKCU "${WUBI_RUN_KEY}" "${WUBI_LEX_RUN_VALUE}" '"$INSTDIR\${WUBI_LEXD}"'
  ${IfNot} ${FileExists} "$WINDIR\Sysnative\msvcp140.dll"
  ${OrIfNot} ${FileExists} "$WINDIR\Sysnative\vcruntime140.dll"
  ${OrIfNot} ${FileExists} "$WINDIR\Sysnative\vcruntime140_1.dll"
  ${OrIfNot} ${FileExists} "$WINDIR\Sysnative\vcomp140.dll"
    MessageBox MB_ICONINFORMATION|MB_OK "五笔输入不受影响。使用翻译前，请安装微软 Visual C++ 2015–2022 运行库（x64）。"
  ${Else}
    Call StartAI
  ${EndIf}
  Call StartLex
SectionEnd

Section "Uninstall"
  SetRegView 64
  SetShellVarContext all
  StrCpy $INSTDIR "$PROGRAMFILES64\${WUBI_INSTALL_DIR}"
  !insertmacro StopAI
  !insertmacro StopLex
  System::Call 'input.dll::InstallLayoutOrTip(w "${WUBI_PROFILE_STRING}", i 1) i .r0'
  DeleteRegValue HKCU "${WUBI_RUN_KEY}" "${WUBI_RUN_VALUE}"
  DeleteRegValue HKCU "${WUBI_RUN_KEY}" "${WUBI_LEX_RUN_VALUE}"
  DeleteRegKey HKLM "${WUBI_TIP_KEY}"
  DeleteRegKey HKLM "${WUBI_CLSID_KEY}"
  DeleteRegKey HKLM "${WUBI_UNINST_KEY}"
  Delete "$SMPROGRAMS\卸载牧龙五笔.lnk"
  Delete "$SMPROGRAMS\牧龙五笔设置.lnk"
  Delete "$INSTDIR\ggml-cuda.dll.old-*"
  Delete "$INSTDIR\wubi_tsf.dll"
  Delete "$INSTDIR\wubi_tsf.dll.old-*"
  Delete "$INSTDIR\wubi-settings.exe"
  Delete "$INSTDIR\wubi-settings.exe.old-*"
  Delete "$INSTDIR\wubi.exe"
  Delete "$INSTDIR\wubi-ai.exe"
  Delete "$INSTDIR\wubi-lexd.exe"
  Delete "$INSTDIR\wubi-lexd.exe.old-*"
  Delete "$INSTDIR\mulong.ico"
  Delete "$INSTDIR\wubi-roots.jpg"
  Delete "$INSTDIR\wubi.yaml"
  Delete "$INSTDIR\ggml-cuda.dll"
  Delete "$INSTDIR\cudart64_12.dll"
  Delete "$INSTDIR\cublas64_12.dll"
  Delete "$INSTDIR\cublasLt64_12.dll"
  Delete "$INSTDIR\licenses\NVIDIA-CUDA-EULA.txt"
  Delete "$INSTDIR\llama.dll"
  Delete "$INSTDIR\mtmd.dll"
  Delete "$INSTDIR\ggml.dll"
  Delete "$INSTDIR\ggml-base.dll"
  Delete "$INSTDIR\ggml-cpu-x64.dll"
  Delete "$INSTDIR\ggml-cpu-sse42.dll"
  Delete "$INSTDIR\ggml-cpu-sandybridge.dll"
  Delete "$INSTDIR\ggml-cpu-haswell.dll"
  Delete "$INSTDIR\ggml-cpu-skylakex.dll"
  Delete "$INSTDIR\ggml-cpu-alderlake.dll"
  Delete "$INSTDIR\ggml-cpu-cannonlake.dll"
  Delete "$INSTDIR\ggml-cpu-cascadelake.dll"
  Delete "$INSTDIR\ggml-cpu-icelake.dll"
  Delete "$INSTDIR\licenses\llama.cpp-LICENSE.txt"
  Delete "$INSTDIR\licenses\qingjian-dicts-NOTICE.txt"
  Delete "$INSTDIR\licenses\CC-BY-SA-4.0.txt"
  Delete "$INSTDIR\licenses\GPL-3.0-or-later.txt"
  Delete "$INSTDIR\licenses\CMUdict-LICENSE.txt"
  Delete "$INSTDIR\licenses\ESDB-Copyright.txt"
  Delete "$INSTDIR\licenses\CSpell-LICENSE.txt"
  Delete "$INSTDIR\licenses\typos-LICENSE.txt"
  RMDir "$INSTDIR\licenses"
  Delete "$INSTDIR\${WUBI_UNINSTALLER}"
  RMDir "$INSTDIR"
SectionEnd
!endif
