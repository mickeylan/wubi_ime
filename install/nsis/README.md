# 牧龙五笔中文安装程序

普通用户从 `target\nsis\out` 选择安装包，双击后按向导操作，无需手动执行 PowerShell。

1. 先装 `mulong-wubi-<版本>-setup.exe`。适用于 Windows 10/11 x64，需管理员权限。固定安装到 `%ProgramFiles%\WubiIME`。首次安装自动从本机 `%WINDIR%\InputMethod\CHS\ChsWubiNew.lex` 生成码表；找不到时先在 Windows 中文语言选项中添加微软五笔。升级保留已有码表。
2. 可选：装 `mulong-wubi-gpu-<版本>-setup.exe`。需要配套的 NSIS 基础包和兼容的 NVIDIA 显卡驱动。安装器检查基础包版本和三个核心 DLL 的构建哈希标识，复制 ggml-cuda、CUDA 12 的 cudart、cuBLAS、cuBLASLt 和 NVIDIA 许可，无需另装 CUDA Toolkit。
3. 在新打开的程序中按 Win + 空格切换输入法。需要本地翻译时从开始菜单打开“牧龙五笔设置”，选择自己的 GGUF 模型。AI 组件依赖 Microsoft Visual C++ 2015–2022 x64 运行库。
4. 在 Windows 的“应用和功能”卸载牧龙五笔，GPU 包一并移除。保留个人设置、用户词库、学习记录和模型。正在使用的 DLL 可能因锁定而残留。

## 开发者构建

需预先构建 llama.cpp（动态后端、CPU 多版本，GPU 包另需同构建的 CUDA 后端），默认从 `target\llama-dist\bin\Release` 读取。GPU 构建机需 CUDA 12.2 工具包（默认 `CUDA_PATH_V12_2`，可用 `-CudaRoot` 指定根目录）。

```powershell
cargo build --release -p wubi-tsf -p wubi-cli -p wubi-settings -p wubi-ai --offline
cargo test -p wubi-settings --test nsis_packaging --offline
powershell -NoProfile -ExecutionPolicy Bypass -File install\nsis\build-installer.ps1
```

脚本从工作区 `Cargo.toml` 读取版本，按 `base-payload.nsh`、`gpu-payload.nsh` 暂存文件并编译同一个 `mulong-wubi.nsi`。不运行安装程序。可加 `-Product base` 只编译基础包，`-VerifyOnly` 只检查暂存文件，`-Makensis <完整路径>` 指定 NSIS 3 编译器。基础包与加速包都不分发微软词库、码表或模型。

## 发布前验证

本机 NSIS 3.08 已编译两个产物，并用 7-Zip 核对清单。仍需在测试系统验证安装、切换、普通权限下的 AI 启动、覆盖升级和卸载，尤其是使用另一管理员账号提权时的当前用户注册。安装包尚未签名，公开发布前需复核第三方再分发条款。
