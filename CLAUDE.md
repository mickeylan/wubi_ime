# 五笔输入法复刻 — 项目说明与 agent 记忆

本文件在 `J:\mickeylan\ai\wubi` 下开发时作为项目指令加载。进度细节见 `docs/STATUS.md`，分析资料见 `docs/analysis/ANALYSIS.md`。

## 目标

用 Rust 独立复刻 Windows 10 自带微软五笔：码表库、CLI、最小 TSF 输入法（按键捕获、组字、候选窗）。仅使用标准 TSF 接口，不使用微软私有 CLSID/接口。

## 用户已定的决定（必须遵守）

- 项目目录：`J:\mickeylan\ai\wubi`（在 REA 仓库之外）。
- 语言：Rust，`windows` crate 0.61.3。
- 里程碑：M1（码表库 + CLI + 测试）和 M2（最小 TSF）一起做。
- **码表维护格式是 YAML**（`code: 候选…`）。不要再用 `.lex`（`imscwubi`）保存码表，理由是维护太费劲；`.lex` 只做只读导入和对照测试。
- 不要回到 TSV/纯文本中间格式。
- 用户关心 DLL 体积：release 配置下 `wubi_tsf.dll` 实测 165,888 B（约 162 KB）。
- 未经用户明确确认，不要执行 `install\install.ps1`（会改注册表并写 `%ProgramFiles%`）。
- 不要擅自 commit / push。本目录目前不是 git 仓库。

## 待用户确认的措辞偏好（未确认，来自旧会话 probation 记忆）

旧会话里有一条“README 里不要提逆向工程”的记忆，状态为 probation（未确认），当时属于 REA 项目，不能确定是否适用于本项目。
当前 `README.md` 第一段写了“基于对 Windows 10 自带五笔的逆向分析”，`docs/analysis/` 也是分析资料。**动 README 措辞前先问用户。**

## 环境事实

- Rust 1.99.1，默认 `x86_64-pc-windows-msvc`，VS 2022；Windows 10 22H2（19045.5371），会话为管理员。
- Cargo home：`C:\Users\Administrator\.cargo`。**一律加 `--offline` 构建**；网络对 index.crates.io 不稳定。缓存里有 `windows-0.61.3`、`windows-core-0.61.2`、`windows-implement-0.60.2`，没有 serde_yaml，所以 YAML 解析器是零依赖自写子集。
- 在 Bash 里访问 J:/D: 盘（REA 工作区之外）需要 `dangerouslyDisableSandbox: true`；Write/Edit 工具可直接写。
- `#[implement]` 要求 `wubi-tsf` 直接依赖 `windows-core`（已加）。
- windows-rs 源码可读：`C:\Users\Administrator\.cargo\registry\src\index.crates.io-1949cf8c6b5b557f\windows-0.61.3\`。

## 常用命令

```powershell
cargo test -p wubi-lex -p wubi-ime-core -p wubi-tsf --offline
cargo build --release -p wubi-tsf -p wubi-cli --offline
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\smoke.ps1 -DllPath target\release\wubi_tsf.dll
.\target\release\wubi.exe import-lex "C:\Windows\InputMethod\CHS\ChsWubiNew.lex" --out data\wubi.yaml
.\target\release\wubi.exe sim --yaml data\wubi.yaml a a w t
```

## 代码结构

- `crates/wubi-lex`：`imscwubi` 解析校验（`format.rs`）、候选查询排序（`lookup.rs`）、YAML 解析/导出（`yaml.rs`）。`tests/real_lexicon.rs` 针对本机真实码表，文件不存在时自动跳过。
- `crates/wubi-ime-core`：平台无关输入会话 `Session`/`Settings`/`Outcome`。
- `crates/wubi-cli`：二进制名 `wubi`。
- `crates/wubi-tsf`：cdylib。`engine.rs`（TextService / EventSink / EditSession / ClassFactory）、`candidate_window.rs`、`state.rs`、`lexicon.rs`（进程级码表加载）、`guids.rs`、`lib.rs`（`DllGetClassObject` / `DllCanUnloadNow`）。
- 自有 GUID：CLSID `{8e6f4b2c-0d71-4f5a-9b3e-6c2d8a1f5e90}`，profile `{c3a7e5d1-4b92-4e68-9a1f-7d2c6e8b0f34}`，语言 `0x00000804`。

## 已踩过的坑

- `ITfKeystrokeMgr::AdviseKeyEventSink` 在之前的会话里对任何 sink 都返回 `E_INVALIDARG (0x80070057)`：ThreadMgr `Activate` 成功（tid=32）、`TestKeyDown` 正常；Rust sink、原始 vtable 调用、C# CCW sink 都一样。没找到原因。**不要在这个问题上继续盲目试变体**，应在安装后的真实桌面会话（记事本等）里验证，或换思路（例如检查 ctfmon、线程是否有窗口/消息循环、是否必须先 `SetFocus` 文档管理器）。
- YAML 往返后，通配（`wz`）查询的跨码顺序会变，因为权重按文档顺序赋值；只能比较集合，不能比较顺序。
- 首字母 `z` 不拦截，直接交给应用；`z` 只在组字之后作为通配符。
- `DllCanUnloadNow` 恒返回 `S_FALSE`（窗口类和进程级码表需要常驻）。
- `data/wubi.yaml` 由微软码表转换而来，已在 `.gitignore` 中排除，不要提交或分发。

## 工作规则

- 改一个文件就先测它，再改下一个；报告结果要给出信号（命令、退出码、测试数）。
- 区分“已验证”和“未验证”；TSF 真实运行行为目前未验证，不要宣称可用。
- 同一个错误失败两次就停下来汇报，不要再试第三种变体。
- 只做被要求的事，不顺手重构。

## 与本项目无关、但同一用户的其他工作线（仅供参考，不在此目录处理）

- 调焦器项目 `F:\test\野草电调焦开源\rea\`：评审修复待做。
- REA 仓库 `J:\mickeylan\ai\rea`：第二次上游合并由用户手动处理，别碰。
