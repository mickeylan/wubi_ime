; Base package payload: the text service, its clients and the CPU AI runtime.
;
; Everything here is code or documentation produced by this project or by
; llama.cpp (MIT). Nothing converted from Microsoft's ChsWubiNew.lex and no
; GGUF model may be listed: the release must be redistributable, and the code
; table is derived from the target machine at install time.
;
; The file list is explicit on purpose. build-installer.ps1 parses these lines,
; fails on any unlisted DLL in the AI staging directory, and the uninstaller
; deletes exactly this set (never a "ggml*.dll" wildcard).

!ifndef WUBI_BASE_PAYLOAD_NSH
!define WUBI_BASE_PAYLOAD_NSH

!macro WUBI_CORE_PAYLOAD
  SetOutPath "$INSTDIR"
  File "${PAYLOAD}\wubi_tsf.dll"
  File "${PAYLOAD}\wubi-settings.exe"
  File "${PAYLOAD}\wubi.exe"
  File "${PAYLOAD}\mulong.ico"
  File "${PAYLOAD}\wubi-roots.jpg"
!macroend

!macro WUBI_AI_PAYLOAD
  SetOutPath "$INSTDIR"
  File "${PAYLOAD}\wubi-ai.exe"
  File "${PAYLOAD}\llama.dll"
  ; Optional across llama.cpp builds; when present it stays beside llama.dll.
  File /nonfatal "${PAYLOAD}\mtmd.dll"
  File "${PAYLOAD}\ggml.dll"
  File "${PAYLOAD}\ggml-base.dll"
  File "${PAYLOAD}\ggml-cpu-x64.dll"
  File "${PAYLOAD}\ggml-cpu-sse42.dll"
  File "${PAYLOAD}\ggml-cpu-sandybridge.dll"
  File "${PAYLOAD}\ggml-cpu-haswell.dll"
  File "${PAYLOAD}\ggml-cpu-skylakex.dll"
  File "${PAYLOAD}\ggml-cpu-alderlake.dll"
  File "${PAYLOAD}\ggml-cpu-cannonlake.dll"
  File "${PAYLOAD}\ggml-cpu-cascadelake.dll"
  File "${PAYLOAD}\ggml-cpu-icelake.dll"
  SetOutPath "$INSTDIR\licenses"
  File "${PAYLOAD}\licenses\llama.cpp-LICENSE.txt"
  SetOutPath "$INSTDIR"
!macroend

!endif
