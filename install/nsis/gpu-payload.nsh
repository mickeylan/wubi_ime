; CUDA 12 add-on, matched to the base package's ggml build.
!macro WUBI_GPU_PAYLOAD
  SetOutPath "$INSTDIR"
  File "${PAYLOAD}\ggml-cuda.dll"
  File "${PAYLOAD}\cudart64_12.dll"
  File "${PAYLOAD}\cublas64_12.dll"
  File "${PAYLOAD}\cublasLt64_12.dll"
  SetOutPath "$INSTDIR\licenses"
  File "${PAYLOAD}\licenses\NVIDIA-CUDA-EULA.txt"
  SetOutPath "$INSTDIR"
!macroend
