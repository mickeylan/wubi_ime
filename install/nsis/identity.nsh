; Shared identity of the Mulong Wubi text service.
;
; The base package and the GPU add-on must never disagree about these values:
; a text service registered under one CLSID cannot be upgraded by an installer
; that uses another. Keep this file the only place that spells them.
;
; ASCII only: this file is included by sources that are also read by build
; tooling, and the PowerShell build script must stay ASCII (Windows PowerShell
; 5.1 reads BOM-less UTF-8 as the ANSI code page).

!ifndef WUBI_IDENTITY_NSH
!define WUBI_IDENTITY_NSH

; Version of the installer; build-installer.ps1 overrides it from Cargo.toml.
!define /ifndef PRODUCT_VERSION "0.1.0"

; Text service identity. Changing any of these breaks upgrades of every
; existing installation, so they are intentionally identical to install.ps1.
!define WUBI_CLSID   "{8e6f4b2c-0d71-4f5a-9b3e-6c2d8a1f5e90}"
!define WUBI_PROFILE "{c3a7e5d1-4b92-4e68-9a1f-7d2c6e8b0f34}"
!define WUBI_LANGID  "0x00000804"

; Install location and payload names.
!define WUBI_INSTALL_DIR "WubiIME"
!define WUBI_DLL         "wubi_tsf.dll"
!define WUBI_SETTINGS    "wubi-settings.exe"
!define WUBI_CLI         "wubi.exe"
!define WUBI_AI          "wubi-ai.exe"
!define WUBI_LEXD        "wubi-lexd.exe"
!define WUBI_ICON        "mulong.ico"
!define WUBI_ROOT_CHART  "wubi-roots.jpg"
!define WUBI_GPU_BACKEND "ggml-cuda.dll"
!define WUBI_CUDA_RUNTIME "cudart64_12.dll"
!define WUBI_UNINSTALLER "uninstall.exe"

; Code table. Never packaged: the installer derives it from this machine's own
; Microsoft table or takes a user-supplied YAML file (see the table page).
!define WUBI_TABLE     "wubi.yaml"
!define WUBI_MS_TABLE  "ChsWubiNew.lex"
!define WUBI_MS_DIR    "InputMethod\CHS"

; Registry locations.
!define WUBI_CLSID_KEY   "SOFTWARE\Classes\CLSID\${WUBI_CLSID}"
!define WUBI_INPROC_KEY  "SOFTWARE\Classes\CLSID\${WUBI_CLSID}\InprocServer32"
!define WUBI_TIP_KEY     "SOFTWARE\Microsoft\CTF\TIP\${WUBI_CLSID}"
!define WUBI_UNINST_KEY  "SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\WubiIME"
!define WUBI_RUN_KEY     "Software\Microsoft\Windows\CurrentVersion\Run"
!define WUBI_RUN_VALUE   "WubiIME.AI"
!define WUBI_LEX_RUN_VALUE "WubiIME.Lex"

; TSF categories of a plain in-process keyboard TIP. Do not copy the Microsoft
; Wubi list: its TIPCAP_LOCALSERVER/DUALMODE/COMLESS entries make TSF activate
; the TIP out of process, so an InprocServer32 DLL is never loaded.
!define WUBI_CAT_KEYBOARD "{34745C63-B2F0-4784-8B67-5E12C8701A31}"
!define WUBI_CAT_IMMERSIVE "{13A016DF-560B-46CD-947A-4C3AF1E0E35D}"
!define WUBI_CAT_SYSTRAY "{25504FB4-7BAB-4BC1-9C69-CF81890F0EF5}"

; The language-profile string input.dll expects: "0804:{CLSID}{PROFILE}".
!define WUBI_PROFILE_STRING "0804:${WUBI_CLSID}${WUBI_PROFILE}"

!endif
