# 微软中文输入法（五笔 / 拼音）逆向分析文档

- 目标：`C:\Windows\System32\InputMethod\CHS\ChsWubiDS.dll`（Microsoft 五笔数据源）及同一输入法栈（Windows 10 19041 内置 CHS IME）的整体输入流程
- 分析日期：2026-12-15
- 分析环境：Windows x64，Ghidra 12.1.4 headless（`D:\dev_tools\ghidra`，JDK 23），Node.js v24.22.3
- 工作目录 / 全部产物：`D:\temp\wubi\`
- 文档约定（可信度标记）：
  - ✅ **已核实**：来自二进制字节、反编译代码、注册表查询或可重复执行的脚本结果
  - ◐ **高置信推断**：基于已核实事实的结构推断，尚未逐步对照代码验证
  - ❓ **未确认**：文本中明确保留的未知点

> 说明：本文档只做结构分析，用于理解输入法数据格式与工作流程；不含任何破解/绕过授权或保护措施的步骤。

---

## 1. 结论速览

Windows 10 的“微软五笔”（Microsoft Wubi）不是独立程序，而是与“微软拼音”共用一套 CHS IME 基础设施：

1. **TSF TIP 注册**：两个 TIP CLSID（五笔 `{6a498709-e00b-4c45-a018-8f9e4081ae40}`、拼音 `{81d4e9c9-1d3b-41bc-9e6c-4b40bf79e35e}`）都以 `LocalServer32 = ChsIME.exe` 注册，进程内名称为 `CImeServerChs`。✅
2. **`ChsIME.exe`**：进程中转/宿主，注册上述两个 TIP 类对象（`CoRegisterClassObject`），通过 msctf.dll 的 `TsfServices`（CLSID `{39aedc00-…}`）对接 TSF，并创建编辑引擎 `ChsEM.dll`。并负责语言栏/浮动状态（`TF_GetShowFloatingStatus`/`TF_SetShowFloatingStatus`）、设置界面与部分 UI。✅
3. **`ChsEM.dll`**（“Modern IME CHS Editing Model”）：真正的输入法编辑模型/引擎，导出 `InputMethodHost` 接口（IID `{0ce29bb8-…}`），接收按键与宿主事件；内部有候选窗口客户端（旧 UIManager + 新 CoreUI）、MTF 联想客户端，以及“数据源管理器”按 CLSID 装载各数据源。✅
4. **数据源模块**：`ChsWubiDS.dll`（五笔，`{61b7f4e6-…}`）、`ChsPinyinDS.dll`（拼音主数据源 + 语言工具）、`ChsProxyDS.dll`（代理数据源：云候选、漫游、用户词库下载）、`ChsAdvancedDS.dll`、`ChsRoaming.dll`（设置处理器）、`ChsIFEComp.dll`（旧式语言模型 MSIME.China.7）等。✅
5. **五笔词库 `imscwubi` 格式已完整解析**：`ChsWubi.lex`（87,514 条 / 73,723 个编码）与 `ChsWubiNew.lex`（534,113 条 / 199,405 个编码）；解析器 `D:\temp\wubi\lexdump.mjs` 已在两个文件上验证通过。学习 86 版五笔一级简码（a=工、q=我、w=人、g=一 等）吻合。✅

```
                    +-------------------------------------------------------+
 TSF / MSCTF  <----> | ChsIME.exe  (CImeServerChs, LocalServer32 of TIP)     |
 (msctf.dll)         |  - CoRegisterClassObject: Wubi TIP, Pinyin TIP        |
 TsfServices {39ae…} |  - TF_Get/SetShowFloatingStatus (语言栏)              |
                     |  - CoCreateInstance(TsfServices, IID {b714…})         |
                     |  - CoCreateInstance(ChsEM, IID {0ce29bb8…})           |
                     +---------------------------+---------------------------+
                                                 | COM (同进程)
                     +---------------------------v---------------------------+
                     | ChsEM.dll  "Modern IME CHS Editing Model"            |
                     |  InputMethodHost: OnKeyDown/OnStringKeyV2/OnHotkey… |
                     |  UIManagerCandidateClient / CoreUICandidateClient    |
                     |  MTFClient (mtf.dll: Suggestion Lattice/List/Bag)    |
                     |  DataSourceManager -> CLSID 装载:                    |
                     +----+------------------+-----------------+-------------+
                          |                  |                 |
              +-----------v------+   +-------v--------+  +-----v-------------+
              | ChsWubiDS.dll    |   | ChsPinyinDS.dll|  | ChsProxyDS.dll    |
              | 五笔数据源        |   | 拼音主数据源    |  | 代理 DS: 云/漫游/ |
              | 读 imscwubi 词库  |   | UDL/UDX/IHX等  |  | EUDP 更新 (WinHTTP)|
              +--------+---------+   +----------------+  +-------------------+
                       |
          C:\Windows\InputMethod\CHS\ChsWubi.lex
                                 ChsWubiNew.lex
```

---

## 2. 被分析文件（大小、SHA-256 前 16 位）

| 文件 | 大小 (B) | SHA-256 前缀 | 说明 |
|---|---:|---|---|
| `ChsIME.exe` | 866,816 | `7641badeb82768af` | TIP 本地服务器（进程中转 + UI） |
| `ChsEM.dll` | 1,147,392 | `ef25baad36f5b2b8` | 编辑模型/引擎 |
| `ChsWubiDS.dll` | 160,256 | `ff219079180e302a` | 五笔数据源（本次重点） |
| `ChsPinyinDS.dll` | 703,488 | `a64f4fa1e3532d42` | 拼音数据源 + 语言工具 |
| `ChsProxyDS.dll` | 244,736 | `ee5c04cfb4d0f4d6` | 代理数据源（网络/漫游/EUDP） |
| `ChsIFEComp.dll` | 289,792 | `72fc856fe34f765f` | 旧式语言模型（MSIME.China.7） |
| `ChsAdvancedDS.dll` | 492,544 | `6d32b467d552e89e` | 高级数据源 |
| `ChsRoaming.dll` | 274,944 | `abfa6a517d246fce` | 设置处理器 |
| `ChsLexiconUpdateDS.dll` | 186,880 | `10bbd810c4cfcf4a` | 词库更新 |
| `ServiceDS.dll` | 348,672 | `e25b3050d707ab6a` | 服务数据源 |
| `SHARED\ChxEM.DLL` | 777,216 | `d4600ea9bac33ff2` | 旧/共享引擎（含相同 TIP/数据源 CLSID 引用） |
| `SHARED\IHDS.DLL` | 294,912 | `efa12aeb24c92017` | 共享输入（宿主）数据源 |
| `mtf.dll` | 284,144 | `782d51806df697ec` | MTF（联想/建议框架）；导出 `CreateInputTypeAttributes` |
| `ChsWubi.lex` | 1,808,326 | `2a6070610897699d` | 五笔词库（旧） |
| `ChsWubiNew.lex` | 11,573,320 | `a37ffc387cdd9b0f` | 五笔词库（新，桌面默认优先） |

`ChsWubiDS.dll` 详细信息：PE32+ x64，ImageBase `0x150480000`，版本 “Microsoft Chs Wubi DS Dll 10.0.19041.4957”，PDB `ChsWubiDS.pdb`，导出仅 `DllGetActivationFactory` / `DllGetClassObject` / `DllCanUnloadNow`（WRL/WinRT 风格组件）。内嵌源码路径：

- `mincore\textinput\dev\mtf\datasources\chx\wubids\lib\chswubidsimpl.cpp`、`chswubilexmgr.cpp`
- `mincore\textinput\dev\sharedlibs\chs\configmanager\configmanager.cpp`、`confighelper.cpp`、`desktopconfigmanager.cpp`、`mobileconfigmanager.cpp`
- `mincore\textinput\dev\sharedlibs\inputlangres\inputlangres.cpp`
- `mincore\TextInput\Dev\inc\chs\ConfigHelper.h`

---

## 3. 注册信息

### 3.1 COM 类（`HKLM\SOFTWARE\Classes\CLSID`）✅

| CLSID | 注册名 | InprocServer32 / LocalServer32 |
|---|---|---|
| `{39aedc00-6b60-46db-8d31-3642be0e4373}` | TsfServices | `msctf.dll` |
| `{96484065-846e-4c01-8d2a-44253f59b606}` | Modern IME CHS Editing Model | `ChsEM.dll` |
| `{61b7f4e6-ecd0-4da8-ab2f-9517cdb4b8f1}` | Chinese Wubi Data Source (One DS cross all platforms) | `ChsWubiDS.dll` |
| `{32314bc0-be41-42ea-89b5-2ce53085e22d}` | Chinese Pinyin Main Data Source (One DS cross all platforms) | `ChsPinyinDS.dll` |
| `{32314bc0-be41-42ea-89b5-2ce53085e22e}` | Chinese Language Utilities (cross all platforms) | `ChsPinyinDS.dll` |
| `{ec8f67f0-a2de-4868-98e6-eaad214bcdc6}` | Chinese Proxy Data Source | `ChsProxyDS.dll` |
| `{5593941a-f61c-49c3-85f1-d00ebf0d4eb2}` | Chinese Advanced Data Source | `ChsAdvancedDS.dll` |
| `{38018c19-b0ed-489f-a9dc-96ebf886450b}` | Modern IME CHS Setting Handler | `ChsRoaming.DLL` |
| `{e4288337-873b-11d1-baa0-00aa00bbb8c0}` | CHS Language model（ProgID `MSIME.China.7`） | `ChsIFEComp.dll` |
| `{6a498709-e00b-4c45-a018-8f9e4081ae40}` | CImeServerChs | LocalServer32=`ChsIME.exe` |
| `{81d4e9c9-1d3b-41bc-9e6c-4b40bf79e35e}` | CImeServerChs（拼音） | LocalServer32=`ChsIME.exe` |
| `{898f8bc2-c6e3-4cd7-b04a-72e5b490b4c6}` | MTF Suggestion Lattice Client | `mtf.dll` |
| `{26445657-50e1-4c9f-8378-ff028fd26816}` | MTF Property Bag | `mtf.dll` |
| `{b8445657-c149-4f95-8cff-49d39b615f27}` | MTF Suggestion List | `mtf.dll` |
| `{0c9281f9-6da1-4006-8729-de6e6b61581c}` | Windows Push Notification Platform | — |
| `{0f87369f-a4e5-4cfc-bd3e-73e6154572dd}` | TaskScheduler class | `taskschd.dll` |

跨模块 CLSID 引用（直接字节扫描结果）✅：

| 二进制 | 引用的 CLSID |
|---|---|
| `ChsIME.exe` | Wubi TIP、Pinyin TIP、ChsEM、CLSID_TF_ThreadMgr `{529a9e6b-6587-4f23-ab9e-9c7d683e3c50}` |
| `ChsEM.dll` | ChsEM(!)、WubiDS、PinyinDS_a/b、ProxyDS、AdvancedDS |
| `ChsWubiDS.dll` | 自身 WubiDS CLSID（DllGetClassObject 分派） |
| `ChsPinyinDS.dll` | PinyinDS_a/b |
| `ChsProxyDS.dll` | ProxyDS |
| `ChsIFEComp.dll` | IFEComp |
| `ChsAdvancedDS.dll` | AdvancedDS |
| `ChsRoaming.DLL` | Roaming |

> 注：`ChsWubiDS.dll` 内 WubiDS CLSID 位于文件偏移 `0x19638`（`e6f4b761 d0eca84d ab2f9517 cdb4b8f1`）。标准 TSF 接口 IID（`ITfTextInputProcessor` 等）在 CHS/SHARED 二进制中均未以原始 16 字节出现，说明该栈对外沿用私有/代理接口（见 §4、§11）。

### 3.2 CTF TIP（`HKLM\SOFTWARE\Microsoft\CTF\TIP`）✅

| 项 | 五笔 | 拼音 |
|---|---|---|
| TIP CLSID | `{6a498709-e00b-4c45-a018-8f9e4081ae40}` | `{81d4e9c9-1d3b-41bc-9e6c-4b40bf79e35e}` |
| `Item\{CLSID}\Description` | `ChsIME.EXE` | `ChsIME.exe` |
| `LanguageProfile\0x00000804\…` | `{82590C13-F4DD-44f4-BA1D-8667246FDF8E}` | `{FA550B04-5AD7-411F-A5AC-CA038EC515D7}` |
| Description | Microsoft Wubi | Microsoft Pinyin |
| Display Description | `@C:\Windows\SYSTEM32\input.dll,-5302` | `@C:\Windows\SYSTEM32\input.dll,-5300` |
| Enable | 0 | 0 |
| IconFile / IconIndex | `…\InputMethod\Shared\ResourceDll.dll` / 1 | 同左 / 0 |

（`Enable = 0` 在本机表示该语言配置文件未启用；“微软五笔”需在设置中启用后才会进入输入法列表。）

---

## 4. 运行架构与进程模型

✅ 已核实：

1. TIP 的 `LocalServer32` 指向 `ChsIME.exe`，且 `ChsIME.exe` 通过 `CoRegisterClassObject(CLSID, …, CLSCTX_LOCAL_SERVER(4), REGCLS_MULTIPLEUSE(5))` + `CoResumeClassObjects`（`FUN_1400188f0`）注册两个 TIP 类对象；注销为 `CoRevokeClassObject`（`FUN_140018890`）。
2. `ChsIME.exe` 用 `CoCreateInstance(CLSID {39aedc00-…} = msctf!TsfServices, IID {b7143315-4f17-4eff-bd8b-99f8d7feece6})` 取到 TSF 服务桥对象（`FUN_14000b2ac` / `FUN_14000b884`）。
3. `ChsIME.exe` 用 `CoCreateInstance(CLSID {96484065-…} = ChsEM.dll, IID {0ce29bb8-9c0f-449e-8dcf-ab2469d3886d})` 创建编辑引擎对象（`FUN_14000f3e4`，调用者 `FUN_140016910`）。
4. `ChsEM.dll` 通过“数据源管理器”对象按 CLSID 懒创建并缓存数据源（`FUN_1505b68ec` 查缓存；“管理器”对象位于 `param_1+0x38`，方法签名形如 `GetOrCreate(REFCLSID, flags, &token)` / `Query(token, …)` / `Release(token)`），已核实的创建点：
   - ProxyDS：`FUN_1505b6380` → `CoCreateInstance` 链 `CLSID {ec8f67f0-…}`
   - PinyinDS 主数据源：`FUN_1505b6270`/`FUN_1505b64f0`/`FUN_1505b6130`/`FUN_1505b5660`（CLSID `{32314bc0-…22d}`，以及 `{0f9fdb2d-1804-4cde-a2f9-9b380cdacf7a}`）
   - PinyinDS 语言工具：`FUN_1505da5fc`/`FUN_150602598` → `CoCreateInstance` 链 `CLSID {32314bc0-…22e}`（IID `{c4445657-6908-45eb-a6b9-2f1ea4b2a03b}`）
   - WubiDS/AdvancedDS：其 CLSID 位于引擎数据区表（`0x15064f558` / `0x15064f568` 起），由通用 CLSID 驱动路径装载（未逐一跟踪到调用点，见 §11）
5. `ChsEM.dll` 另外创建 MTF 对象：`{898f8bc2-…}`（Suggestion Lattice Client，IID `{06445657-fc23-11e3-a6ad-b4b52fe06611}`）、`{26445657-…}`（Property Bag，IID `{47445657-8d68-4b3b-b716-b0debdd9b3f5}`）、`{b8445657-…}`（Suggestion List，IID `{7f445657-d12f-426f-a09d-f8df369d9a50}`），见 `FUN_1505b5410`、`FUN_1505d8620`、`FUN_1505de348`、`FUN_1505dfdb0`、`FUN_1505e1a90`、`FUN_1505f7f90`；另有 `{b8445657…}` 的另一次创建在 `FUN_1505e11dc`（IID `{b8445657-c149-4f95-8cff-49d39b615f27}`）与 `{0c9281f9-…}`（WPN，`FUN_150616c9c`）和 `{0f87369f-…}`（TaskScheduler，`FUN_1506171bc`）。
6. 由于标准 TSF IID 未在二进制中出现，且 TIP 是 `LocalServer32`（独立进程），推断 TSF 与应用侧之间的键/文本事件由 `msctf.dll` 的 `TsfServices` 对象桥接，再把事件以 `ChsEM` 的私有 `InputMethodHost` 接口（`{0ce29bb8-…}`）送入引擎。◐（高置信推断：`ChsIME` 把 TIP CLSID 传给 `TsfServices`，并把 `ChsEM` 对象接入该桥；具体调用序列未逐条命名。）

---

## 5. `ChsIME.exe` 分析

Ghidra：**1,018 个函数，0 失败**（`D:\temp\wubi\ime.decompiled.txt`，34,934 行）。无导出（本地 COM 服务器，靠 `CoRegisterClassObject` 供 COM 激活）。导入：`MSCTF.dll` 仅 `TF_GetShowFloatingStatus`/`TF_SetShowFloatingStatus`；`USER32`（窗口/定时器/`keybd_event`）、`ole32`（`CoCreateInstance`/`CoRegisterClassObject`/`CoResumeClassObjects`/`CoRevokeClassObject`/`CoReleaseServerProcess`）、`ADVAPI32`（注册表）、`ntdll`（`RtlPublishWnfStateData`）、WinRT 字符串/错误、`SHELL32`。

关键函数（✅ 反编译定位）：

| 函数 | 作用 |
|---|---|
| `FUN_1400188f0` | 批量 `CoRegisterClassObject`（两个 TIP 类对象）+ `CoResumeClassObjects` |
| `FUN_140018890` | 批量 `CoRevokeClassObject` |
| `FUN_140008f40` | 检查 `langid==0x804` 且 profile GUID == `{82590c13-…}`（五笔）→ 调用 `FUN_14000b2ac` |
| `FUN_140009280` | 检查 `langid==0x804` 且 profile GUID == `{fa550b04-…}`（拼音）→ 调用 `FUN_14000b884` |
| `FUN_14000b2ac` | 创建 `TsfServices`（`{39aedc00-…}` / IID `{b7143315-…}`），向它传入五笔 TIP CLSID `{6a498709-…}`，并建立回调/宿主对象 |
| `FUN_14000b884` | 同上，传入拼音 TIP CLSID `{81d4e9c9-…}` |
| `FUN_14000f3e4` | `CoCreateInstance(ChsEM {96484065-…}, IID {0ce29bb8-…})` 创建编辑引擎 |
| `FUN_140016910` | `FUN_14000f3e4` 的调用者（引擎初始化入口） |
| `FUN_140017374` | 读 `SOFTWARE\Microsoft\CTF\LangBar` |
| `FUN_14001b908` / `FUN_14001e8a0` | 语言栏浮动状态：`TF_GetShowFloatingStatus` / `TF_SetShowFloatingStatus`，字符串 `LangBar Force On` |
| `FUN_14001db90` / `FUN_14001dcd4` | 输出字符集（`Output CharSet`）设置 |
| `FUN_14001e310` | 全/半角切换键、简繁输出切换、中英标点切换等设置 |
| `FUN_14001e690` | 设置页跳转 `ms-settings:regionlanguage-chsime-pinyin`，数据源标签 `ChsPinyinD` / `ChsWubiD` / `InvalidD` |
| `FUN_14001a520` | 登录界面（LogonUI / OOBE）特殊路径 |

界面相关字符串：`Langbar`、`ms-settings:regionlanguage-chsime-pinyin`、`Enable Double Pinyin`、`Enable Cloud Candidate`、`Enable Dynamic Candidate Ranking`、`Wubi English Switch Key`、`Wubi Single Char Candidate`、`Wubi Candidate Encoding`、`Wubi Beep Enable` 等（与 ChsEM/ProxyDS 中同名配置键一致）。

---

## 6. `ChsEM.dll`（“Modern IME CHS Editing Model”）分析

Ghidra：**4,445 个函数，0 失败**（`D:\temp\wubi\em.decompiled.txt`，约 3.8 MB）。导入 WinRT（`RoGetActivationFactory` 系列）、`CoreMessaging.dll` 的 `CoreUICreate`、`USER32`（`SendInput`、剪贴板、窗口枚举等）、注册表、任务计划/WPN 相关接口。

### 6.1 引擎对外对象与 `InputMethodHost` 接口 ✅

- 类厂接受 CLSID `{96484065-846e-4c01-8d2a-44253f59b606}`（注册名 “Modern IME CHS Editing Model”）。
- 对象 QueryInterface 辅助函数 `FUN_150597840`：接受 IID
  - `{0ce29bb8-9c0f-449e-8dcf-ab2469d3886d}`（`ChsIME.exe` 请求的主接口）
  - `{ff14d3eb-e7f0-4d58-b85f-aebdb3a0096c}`
  - `IID_IUnknown`
  其余返回 `E_NOINTERFACE (0x80004002)`。
- 该对象 vtable 基址 `0x150631b98`（QI 在 `+0x18`，即 VA `0x150631bb0`）。方法表（槽位从 vtable 基址起，含 TraceLogging 事件名——事件名即方法语义的直接证据）：

| 槽 | 函数 VA | 大小 | 事件名（TraceLogging `ChxIME::InputMethodHost::*`） |
|---:|---|---:|---|
| 3 | `0x150597840` | 113 | QueryInterface（非事件） |
| 4 | `0x1505978c0` | 16 | AddRef |
| 5 | `0x1505978e0` | 54 | Release |
| 6 | `0x150597e40` | 42 | Initialize |
| 7 | `0x150597e80` | 114 | Uninitialize |
| 8 | `0x150597f00` | 1239 | NotifyFocusChange |
| 9 | `0x1505983e0` | 803 | SetLocale |
| 10 | `0x150598710` | 257 | OnHotkey（按键表 `0x15064cf90` 映射位 → 虚拟键） |
| 11 | `0x150598920` | 45 | OnTestKeyDown |
| 12 | `0x150598960` | 45 | OnKeyDown |
| 13 | `0x1505989a0` | 45 | OnKeyUp |
| 14 | `0x1505989e0` | 45 | OnStringKey |
| 15 | `0x150598a20` | 45 | NotifyCompositionFinalized |
| 16 | `0x150598c40` | 167 | NotifyImeModeChange |
| 17 | `0x150598cf0` | 45 | NotifySelection |
| 18 | `0x150598ed0` | 42 | NotifyTap |
| 19 | `0x150598f10` | 45 | UpdateContext |
| 20 | `0x1505990f0` | 42 | NotifyAction |
| 21 | `0x150599130` | 42 | RegisterKeyboardControl |
| 22 | `0x150599170` | 42 | NotifyAccentPickerSelection |
| 23 | `0x1505991b0` | 42 | NotifyLayoutChange |
| 24 | `0x1505991f0` | 42 | OnQueuedBinaryDataKey |
| 25 | `0x150599230` | 204 | GetImeMode |
| 26 | `0x150599310` | 167 | SetImeMode |
| 27 | `0x150599450` | 42 | Reconvert |
| 28 | `0x150599490` | 71 | GetConversionCandidates |
| 29 | `0x1505994e0` | 42 | AddSentenceBreak |
| 30 | `0x150599520` | 1343 | OnStringKeyV2 |
| 31 | `0x150599a70` | 109 | OnEndEdit |
| 32 | `0x1505993c0` | 127 | SetDocumentSetting |
| 33 | `0x150599af0` | 135 | SetTestHookAsCandidateWindowClient |
| 34 | `0x150598a60` | 465 | NotifyCompositionTerminated |
| 35 | `0x150598d30` | 404 | NotifySelectionChanged |
| 36 | `0x150598f50` | 396 | NotifyTextChanged |
| 37 | `0x150599b80` | 243 | NotifyTouchKeyboardChanged |
| 38 | `0x15059a550` | 44 | （无事件名） |
| 39 | `0x15059a590` | 258 | （无事件名） |
| 40 | `0x15059a6e0` | 162 | （无事件名） |
| 41 | `0x1505975f0` | 54 | （无事件名） |

> 观察：14 个方法体只有 ETW 事件（约 42–45 字节，如 `OnKeyDown`、`OnKeyUp`、`OnStringKey`、`GetConversionCandidates` 等），真正承载逻辑的是 `NotifyFocusChange`、`SetLocale`、`OnHotkey`、`GetImeMode`/`SetImeMode`、`OnStringKeyV2`、`NotifyCompositionTerminated`、`NotifySelectionChanged`、`NotifyTextChanged`、`NotifyTouchKeyboardChanged` 等。具体事件如何驱动转换（即按键 → 组合串 → 候选）仍需沿这些大函数继续跟踪。❓（部分）

引擎构造（`FUN_1505a5894`）保存：模式名字符串 `L"PINYIN"` / `L"WUBI"`，版本串 `L"1.95.D.20170724"`（拼音）/ `L"1.0.D.20161117"`（五笔）。✅

### 6.2 候选窗口客户端 ✅

引擎内含两套候选窗口实现的事件处理（TraceLogging 名直接可见）：

- `ChxIME::UIManagerCandidateClient::HandleEvent`（函数 `FUN_1505be560`，1372 字节）：旧 UIManager 候选窗口事件分发（按 `int event` 分支处理，0/1/0xB 等）。
- `ChxIME::CoreUICandidateClient::HandleEvent`：新 CoreUI 候选窗口；引擎导入 `CoreMessaging!CoreUICreate`，创建点 `FUN_1506193b0`。

候选窗口配置（字符串已核实）：

- `System\CandidateWindow\%s`
- `Software\Microsoft\InputMethod\CandidateWindow\CHS\1`（值：`MaxCandidates`、`EnableFixedCandidateCountMode`）
- `SOFTWARE\Microsoft\InputMethod\CandidateWindow\`
- `Enable Cloud Candidate`、`Enable Dynamic Candidate Ranking`

### 6.3 MTF 联想/建议客户端 ✅

- `ChxIME::MTFClient::SuggestionLatticeReady`（`FUN_1505b52a0`，348 B）
- `ChxIME::MTFClient::SuggestionReady`
- 使用 `mtf.dll` 的 COM 类（见 §3.1）并调用 `CreateInputTypeAttributes`（mtf.dll 唯一自定义导出）。

### 6.4 数据源装载 ✅/◐

- 数据源管理器接口（引擎字段 `param_1[7]`，另有 `param_1+0x38` 的全局管理器）提供的调用模式：
  `GetOrCreate(REFCLSID, flags, &token)` → `Query(token, …)` → `Release(token)`；`FUN_1505b68ec` 先查令牌缓存。
- 已验证的 CLSID → 模块对应见 §4 第 4 条；`ChsEM.dll` 数据区还存有一组连续 GUID（`0x15064f508` 起）：`{5f80c8ba-9345-4c10-ad72-1361d02e137a}`、`{c3a0b2d3-eb9d-42ff-a7ff-f85ed899f6f5}`、`{79b6cb08-a878-4ddd-bbcd-eba440e8e40b}`、`{b0d2c6e7-bf19-4360-9137-d951c9c7ca42}`、`{aeb2bf55-0b96-456c-a57f-b742acd4775b}`、WubiDS `{61b7f4e6-…}`、AdvancedDS `{5593941a-…}`。❓（这组表的确切语义未逐项确认）

### 6.5 输入模式与“数据源标签” ✅

- `FUN_1505a5ed0`：从某接口查询“数据源类型”整数，然后映射为标签字符串：
  - `0` → `InvalidD`
  - `1` → `ChsPinyinD`（长度 10）
  - `5` → `ChsWubiD`（长度 8）
  - 其它 → `ErrorD`
  （即“五笔模式”在该枚举中为 5。）
- `FUN_1505aba4c`：候选来源/词库类型 → 标签（用于遥测/诊断）：
  - 类型（第二参）：`1 MAIN`、`2 RUNTIME_GENERATED`、`3 IHDS`、`4 UDL_WORD`、`5 UDP_BUILT_IN`、`6 UDP_USER`、`7 CLOUD`、`8 CLOUD_PLACE_HOLDER`、`10 BEST_PATH`、`11 ADV_PREDICTION`、`13 LEXICON_USED`、`14 UDL`、`15 PREDICTION_TABLE`
  - 来源（第三参）：`7 HAP`、`8 UDX`、`10 ENX`、`0xF RUNTIME_GENERATED`、`0x18 UDX_SENTENCEBREAK`、`0x19/0x1A UDX_CONTEXT`
  - 未知值会格式化为 `"Unknown:<n>"`。

### 6.6 五笔相关配置键（注册表值名）✅

引擎/IME 侧出现（`ChsEM.dll`、`ChsIME.exe`、`ChsProxyDS.dll`、`ChsWubiDS.dll` 均有同名键）：

| 键 | 出现位置 | 说明（据名称） |
|---|---|---|
| `Wubi Single Char Candidate` | ChsIME / ChsEM / ProxyDS / WubiDS | 五笔单字候选开关（WubiDS 配置表 id `0x30001`） |
| `Wubi Candidate Encoding` | 同上 | 五笔候选显示编码（WubiDS 配置表 id `0x30002`） |
| `WubiCandidateEncodingForMix` | ChsEM / ProxyDS / WubiDS | 混输模式下的五笔编码显示 |
| `WubiCodingForPinyinCandEnabled` | ChsEM / ProxyDS / WubiDS | 拼音候选中显示五笔编码 |
| `Wubi English Switch Key` | ChsIME / ChsEM / ProxyDS / WubiDS | 中英切换键设置 |
| `Wubi Beep Enable` | 同上 | 提示音开关 |
| `Wubi Auto-finalize Enable` | ChsEM / ProxyDS / WubiDS | 五笔自动上屏（满 4 码自动提交） |
| `WubiAutoFinalizeForMixEnable` | ChsEM / ProxyDS / WubiDS | 混输模式自动上屏 |
| `WubiAutoFinalizeAt5thKeyEnable` | 同上 | 第 5 键时自动上屏 |
| `WubiEnterKeyAction` | 同上 | 回车键行为（英文/上屏等） |
| `WubiEnterKeyActionForMix` | 同上 | 混输回车键行为 |
| `Enable Wubi EUDP` | 同上 | 启用五笔用户词库（EUDP） |
| `WubiEUDPCount` / `WubiEUDPVisibleCount` | 同上 | 五笔 EUDP 候选数量/可见数量 |
| `Enable EUDP` / `EUDPCount` / `EUDPVisibleCount` / `EUDPLastUpdatedTime` | ChsProxyDS | 通用 EUDP（用户词典）设置 |
| `UDLCount` / `UDLVisibleCount` / `UDLLastUpdatedTime` | ChsProxyDS | UDL（用户词典）设置 |
| `EnableHap` / `HapLastDownloadTime` | ChsProxyDS | HAP 词库开关 |
| `Enable Cloud Candidate` / `Enable Dynamic Candidate Ranking` | ChsIME / ChsEM / ProxyDS | 云候选 / 动态候选排序 |

设置读取入口（WubiDS）：`FUN_15048ecc0` / `FUN_15048eb38` / `FUN_15048eba0`（ConfigHelper，对应 `mincore\TextInput\Dev\inc\chs\ConfigHelper.h`）；配置管理器 `FUN_150484890` / `FUN_15048e854`（访问 `HKLM\SOFTWARE\Microsoft\InputMethod\CHS`）；设置根路径 `Software\Microsoft\InputMethod\Settings\CHS`；配置项表位于 WubiDS 文件偏移 `0x22688` 附近（id `0x30001`→“Wubi Single Char Candidate”，`0x30002`→“Wubi Candidate Encoding”）。

其他相关注册表路径（宽字符串证据）：`SOFTWARE\Microsoft\InputMethod\CHS`、`Software\Microsoft\InputMethod\SHARED`、`SOFTWARE\Microsoft\Input\Locales\loc_0804\Settings`、`Software\Microsoft\LexiconUpdate\loc_0804`、`Software\Microsoft\Input\Settings\ContactHarvester`、`Software\Microsoft\InputMethod\Siuf\CandidateSelected`；文件/路径模板：`%s\InputMethod\%s\%s`、`%s\input\%s%s`、`%s\loc_%04x`、`%localappdata%\Microsoft`、`\WPNETWORK`、`\SYSTEM\`、`\DefApps\`。（WubiDS/ProxyDS 同时列出大量 `ChsPinyin*.lex`/`.lm`/`.dat` 文件名，是共享的共享库常量，不等同于五笔使用它们。）

### 6.7 其他证据

- 宽字符串：`TextInput`、`NonImmersivePackage`、`TEXTINPUT_INSTALLTASK_TOAST_CHS`；ChsEM 内还含两个 TIP CLSID 的**宽字符串**（注册表路径拼接用途）。
- 事件/遥测名：`ChxIME::InputMethodHost::*`（见 §6.1 表）、`ChxIME::MTFClient::*`、`ChxIME::UIManagerCandidateClient::HandleEvent`、`ChxIME::CoreUICandidateClient::HandleEvent`。
- 内嵌源码路径示例：`mincore\textinput\dev\inputserver\lib\chsem\src\inputcandidate.cpp`（ChsEM 文件偏移 `0xcf4c0` 附近）。

---

## 7. 数据源模块

### 7.1 `ChsWubiDS.dll`（五笔数据源）✅

**Ghidra：549 个函数，0 失败**（`D:\temp\wubi\decompiled.txt`）。

| 地址 | 函数 | 作用 |
|---|---|---|
| `0x150481be0` | 导出 `DllGetActivationFactory` | WRL 入口（名称查询未发现对应 WinRT 类名） |
| `0x150481dc0` | 导出 `DllGetClassObject` | 对 CLSID `{61b7f4e6-…}` 返回类厂（类厂表/入口指针 `0x150498bf0`） |
| `0x150481eb0` | 导出 `DllCanUnloadNow` | 卸载判断 |
| `0x150481f98` | 模块析构 | 遍历 `0x1504a0940..0x1504a0950` 释放（引用计数 `DAT_1504a7678`、`DAT_1504a7480`） |
| `0x15048b44c` | 词库打开/校验 | 依次尝试资源 id `0x54`=`ChsWubiNew.lex`、`0x53`=`ChsWubi.lex`；`FindFirstFileW` + 映射；校验 `strncmp("imscwubi",8)`、`*(u32*)(base+8)==0x10001`、表偏移 < 文件大小；成功后把两个基地址写回对象 |
| `0x15048b670` | 编码查询 | 按首字符选桶；前缀/简码匹配；`'z'` 作通配符；单字分支候选上限约 200；结果向量元素大小 `0x68` 字节；再调用排序 |
| `0x15048bb7c` | 记录 → 候选结构 | 从 `imscwubi` 记录（`u16 size/weight/codeLen + code[4] + word`）构造 0x68 字节候选对象（携带 word、code 前缀与 weight） |
| `0x15048b358` | 输入规范化 | 转小写；首字符必须在 `a..y`，`z` 不可作首字符；后续的 `z` 视为通配并置标志位（`+0x21`）且记录下标 |
| `0x15048c0b4` | 候选向量扩容 | 每次按 1.5 倍增长（`newCap = cap + cap/2`，上限检查） |
| `0x15048c6ec` | 候选排序 | 类 introsort/pdqsort 模板（元素 0x68 字节），比较器 `FUN_15048bdf8` |
| `0x15048bdf8` | 比较器 | 先按候选内第 1 个 `std::wstring`（字节偏移 0）字典序；相等时比较候选 `+0x30` 处标志与上下文值，再按第 2 个 `std::wstring`（偏移 `0x20`）字典序。**未直接比较 weight** ❓（weight 在最终排序中的角色未确认） |
| `0x150484890`、`0x15048e854` | 配置管理器 | 访问 `HKLM\SOFTWARE\Microsoft\InputMethod\CHS` |
| `0x15048ecc0`、`0x15048eb38`、`0x15048eba0` | ConfigHelper | 配置项 id `0x30001..0x30004` |
| `0x150487a10`、`0x150488708`、`0x150488418`、`0x150488280` | WubiDS 实现 | `chswubidsimpl.cpp` 主体 |
| `0x150494b7c` | GetLanguageResourcePath / ProcessLocale | 语言资源路径处理 |
| `0x150494650` | PostProcessInputFileSourceDynamicPath | 输入文件动态路径后处理 |

**目录与文件选择**：词库位于 `C:\Windows\InputMethod\CHS\`；`FUN_15048b44c` 先查资源 id `0x54`（`ChsWubiNew.lex`），桌面环境（检验对象 vtable 槽 0x48 == `FUN_15048ef70`）才优先尝试，失败回退 `0x53`（`ChsWubi.lex`）；路径模板由 `%s\InputMethod\%s\%s` 等拼接。

**词库格式**：见 §8。

**五笔特性（由代码与词库数据核实）**：
- 编码字母为 `a..y`（25 键，`z` 为通配/查词），最大码长 4；记录中保存完整 `code` 与 `word`（单字或词组）。
- 支持一级/二级简码（`codeLen` 1..4；`a=工`、`aa=式`、`q=我`、`w=人`、`g=一`、`wq=你` 等与 86 版五笔一致）。
- 五笔专有开关：单字候选、候选编码显示、混输编码、自动上屏（4 码/第 5 键）、回车行为、用户词库（EUDP）计数（见 §6.6）。
- 五笔 EUDP 词库文件：`ChsWubiEUDPv1.lex`（由 ProxyDS 管理/下载；WubiDS 一并引用文件名常量）。

### 7.2 `ChsPinyinDS.dll`（703,488 B）✅（仅字符串/PE 级，未反编译）

- CLSID：`{32314bc0-…22d}`（Chinese Pinyin Main Data Source）、`{32314bc0-…22e}`（Chinese Language Utilities）。
- 关键字符串：用户词库 UDX/IHX（`[UDX::Open] - cannot map view of user lexicon`、`[UDX::Open] - unknown version of user lexicon`、`UDX::Open - cannot open lexicon file for read`、`[UDX::Open] - cannot map rw view of user lexicon`、`IHX::Open - cannot map rw view of user lexicon`）、`.\\ChsPinyinUDL.dat(.bak)`、`ChsPinyinPinnedCands.dat`、`ChsPinyinDeletedCands.dat`、`ChsPinyinFamilyName.lex`、`ChsPinyinFirstName.lex`、`ChsPinyinUDL_Setting.dat`、`ChsPinyinIH.dat`、`ChsPinyinContact.dat`。
- 数据源标签：`ChsPinyinD`、`ChsWubiD`、`ChsWubiTD`、`ChsWubiM`。
- 关联词库：`ChsPinyin.lex`（9,164,920 B）、`ChsPinyin.lm`（16,395,512 B）、`ChsPinyinAP.lex`、`ChsPinyinDM01..49.lex`、`ChsDoublePinyinUDP.lex`、`ChsLearningModel.lex`、`ChsExtra.lex` 等（`C:\Windows\InputMethod\CHS\`）。

### 7.3 `ChsProxyDS.dll`（244,736 B，“Chinese Proxy Data Source”）

Ghidra：**843 个函数，0 失败**（`D:\temp\wubi\proxy.decompiled.txt`）。✅

- 角色：代理数据源/资源管理器——网络（导入 WinHTTP：`WinHttp*`）、漫游（`OnlineRoaming\`）、EUDP/UDL/HAP 词库下载与更新、文件枚举。
- 云候选端点（宽字符串）：`https://cn.bing.com`、`qsonhs.aspx?FORM=IPXIME&mkt=zh-cn&ds=kunlunadvance&o=&count=30&q=%s`（走 `http://`/`https://` 前缀）。接受 30 条、`mkt=zh-cn`、`q=%s` 查询。
- 设置键：`Enable EUDP`、`Enable Wubi EUDP`、`EUDPCount`、`EUDPVisibleCount`、`EUDPLastUpdatedTime`、`WubiEUDPCount`、`WubiEUDPVisibleCount`、`UDLCount`、`UDLVisibleCount`、`UDLLastUpdatedTime`、`EnableHap`、`HapLastDownloadTime`、`EnableLiveStickerWhiteListUpdate`、`CloudUID`、`Enable Dynamic Candidate Ranking`、`Wubi Single Char Candidate`、`Wubi Candidate Encoding`、`WubiCandidateEncodingForMix`、`WubiCodingForPinyinCandEnabled`、`Enable Wubi EUDP`。
- 文件清单（全部出现在常量中）：`ChsPinyinUDL.dat(.bak)`、`ChsPinyinUDL_Setting.dat`、`ChsPinyinIH.dat`、`ChsPinyinContact.dat`、`ChsPinyin.lex`、`ChsPinyin.lm`、`ChsPinyinAP.lex`、`ChsPinyinUDP.lex`、`ChsPinyinUDL_RoamUp.dat`、`ChsPinyinUDL_RoamDown.dat`、`ChsPinyinEUDPv1.lex`、`ChsPinyinEUDPv2.lex`、`ChsPinyinEUDP_RoamUp.lex`、`ChsPinyinEUDP_RoamDown.lex`、`ChsWubiEUDPv1.lex`、`ChsPinyinDM01..`（45/49 个）、`ChsPinyinPT.lex`、`ChsPinyinFamilyName.lex`、`ChsPinyinFirstName.lex` 等。
- 路径：`\windows nt\tabletextservice\`（旧版 TableTextService 词库目录）、`OnlineRoaming\`。

### 7.4 `ChsAdvancedDS.dll` / 其他

- `ChsAdvancedDS.dll`（492,544 B）：CLSID `{5593941a-…}`（Chinese Advanced Data Source）；ChsEM 的 CLSID 表中与 WubiDS 相邻；未反编译。❓
- `ChsRoaming.DLL`：CLSID `{38018c19-…}`（Modern IME CHS Setting Handler），导入 `IStream`。
- `ChsLexiconUpdateDS.dll`、`ServiceDS.dll`、`SHARED\IHDS.DLL`、`SHARED\ChxEM.DLL`（含相同的 ChsEM/WubiDS/ProxyDS CLSID 引用，推断为旧版/共享引擎）、`SHARED\ChxAdvancedDS.DLL`、`SHARED\ChxUserDictDS.DLL`、`SHARED\ImeSystrayMenu.dll`、`SHARED\JpnKorRoaming.dll`、`SHARED\MoIME_ps.dll`、`SHARED\ResourceDll.dll`。未反编译。❓

### 7.5 `ChsIFEComp.dll`（289,792 B，“CHS Language model”，ProgID `MSIME.China.7`）

Ghidra：**1,986 个函数，0 失败**（`D:\temp\wubi\ife.decompiled.txt`）。✅（仅反编译完成 + 字符串统计）

- 旧式 IMM32 时代留下的 CHS 语言模型/词库组件（`MSIME.China.7`），常量覆盖 `ChsPinyin.lex`、`ChsPinyin.lm`、`ChsPinyinAP.lex`、`ChsPinyinPT.lex`、`ChsPinyinDM01..49.lex` 等；含 `C/E Mix Lexicon`。
- 与新栈（ChsEM/ChsPinyinDS）关系：CLSID 未出现在 ChsEM 的引用表中；推断为兼容/旧路径保留。❓

---

## 8. 五笔词库格式 `imscwubi`（完整规格）✅

### 8.1 文件布局（小端）

```
偏移 大小 字段
0x00   8  magic = "imscwubi"（ASCII）
0x08   4  u32 格式版本 = 0x00010001
0x0c   4  u32 桶表偏移 table1（通常 0x40）
0x10   4  u32 记录区基址 table2（通常 0xa8）
0x14   4  u32 声明文件大小（必须等于实际文件长度）
0x18   4  u32 校验/哈希（算法❓）
0x1c..0x40 零填充
table1（0x40）: 26 × u32 —— 字母 a..y 的 25 个桶起始偏移（相对 table2），
                第 26 项为哨兵 = 文件长度 − table2（即 z 桶为空）
table2（0xa8）: 记录区（按桶顺序首尾相接，记录内变长）
```

记录格式（每条记录总长度 = `14 + (len(word)+1)*2` 字节）：

```
+0x00 u16 size     本记录总字节数（作为步长前进）
+0x02 u16 weight   16 位词权重/优先级值（语义见 §8.4）
+0x04 u16 codeLen  编码长度 1..4
+0x06 wchar code[4] 编码字母（UTF-16LE，4 个码元，不足补 0）
+0x0e wchar word[] 候选词，NUL 结尾的 UTF-16LE 字符串（单字或词组）
```

### 8.2 字节级示例（`ChsWubi.lex`）

文件头前 0x50 字节：

```
0x00 696d7363 77756269 01000100 40000000   "imscwubi", ver 0x10001, table1=0x40
0x10 a8000000 c6971b00 57c4be51 00000000   table2=0xa8, size=0x1b97c6(1,808,326), chk=0x51bec457
0x20 .. 0x40 全 0
0x40 00000000 32370100 56de0100 06660200   bucket a=0, b=79666, c=122454, d=157190 …
```

桶表（26 项）：`0, 79666, 122454, 157190, 255750, 290794, 392494, 514652, 546390, 653016, 708830, 772988, 825280, 870412, 932268, 961396, 1024966, 1101996, 1217418, 1284568, 1407230, 1500134, 1543512, 1656864, 1707742, 1808158`
（最后一项 `1808158 = 1808326 − 168 = len − table2`。）

首条记录（文件偏移 `0xa8`，即 a 桶偏移 0）：

```
0xa8 1200 aa42 0100 6100 00000000 0000 e55d 0000   size=0x12, weight=0x42aa=17066, codeLen=1,
                                                   code="a", word=工(U+5DE5)
0xba 1800 aa6c 0400 6100 6100 6100 6100 6d60 6d60 6c65 6c65 0000
     size=0x18, weight=0x6caa=27818, codeLen=4, code="aaaa", word=恭恭敬敬
```

### 8.3 统计（解析器实测）

| 项 | `ChsWubi.lex` | `ChsWubiNew.lex` |
|---|---:|---:|
| 文件大小 | 1,808,326 B | 11,573,320 B |
| 记录数 | 87,514 | 534,113 |
| 唯一编码数 | 73,723 | 199,405 |
| 多候选编码组数 | 9,946 | 108,621 |
| 记录平均长度 | 20.66 B | 21.67 B |
| 记录长度分布（B:条数） | 18:11079, 20:50787, 22:12946, 24:11607, 26:705, 28:242, 30:121, 32:19, 34:8 | 同类分布（更长的词组更多） |
| checksum | `0x51bec457` | ❓（未单独记录） |

样本（`code => 候选(weight)`，括号内为 weight）：

- `ChsWubi.lex`：`a => 工(17066)`；`aa => 式(14023)`；`aawt => 工作(8951) 工伤(23964) 芸芸众生(25587)`；`q => 我(1850)`；`w => 人(7936)`；`g => 一(8545)`；`wq => 你(2661)`；`aaaa => 恭恭敬敬(27818) 工(17066)`
- `ChsWubiNew.lex`：`a => 工(19829)`；`aa => 式(18385)`；`aawt => 工作(14247) 工伤(27873) 芸芸众生(29512) 工余(37776)`；`q => 我(8206)`；`w => 人(13284)`；`g => 一(12470)`；`aaaa => 14 条（蔚蓝蔚蓝、莎蔓莉莎、茉莉花茶、…、工、㠭 等）`

### 8.4 `weight` 的已核实性质与未确认部分

已核实（脚本 `lexstats.mjs`）✅：
- `weight` 是 **词条级**（同一词在不同编码下取相同值）：如 `ChsWubi.lex` 的 `的` 在 `r`/`rqy`/`rqyy` 都是 62315；`我` 在 `q`/`trn`/`trnt` 都是 1850；`在` 都是 2256；`了` 都是 1038；`和` 都是 7474；`工` 在 `a`/`aaaa` 都是 17066。
- 同一编码内的记录在文件里基本按 `weight` **升序**存放：`ChsWubi.lex` 的 9,946 个多候选编码中 9,770 个非递减（≈98.2%）、161 个非递增（多为等值）、15 个混合；`ChsWubiNew.lex` 108,621 个中 107,888 个非递减（≈99.3%）、709 个非递增、24 个混合。
- 分布不是“常用度直观序”：旧文件最高 62315（`的`）而最低 1038（`了`）；新文件中 `的`=3916 反而最低，最高 50646（如 `agfy:世事云千变`）。因此 `weight` 更像文件内的某种**排序/索引/哈希分值**，而非跨文件统一的词频。❓
- 比较器 `FUN_15048bdf8` 没有直接读取 weight 字段，而是比较候选结构里的两个 `std::wstring`（偏移 0 与 0x20）以及 `+0x30` 的标志字段与上下文值；因此 **最终候选展示顺序 ≠ 文件内 weight 顺序**，`weight` 很可能由引擎（ChsEM）用于二次排序或作为并列打破键。❓（待验证：`FUN_15048b670` 输出后 ChsEM 的候选合并/排序路径）

### 8.5 解析器

`D:\temp\wubi\lexdump.mjs`（Node.js，无依赖）：

```bash
node D:\temp\wubi\lexdump.mjs "C:\Windows\InputMethod\CHS\ChsWubi.lex"
node D:\temp\wubi\lexdump.mjs "C:\Windows\InputMethod\CHS\ChsWubi.lex" --tsv out.tsv
node D:\temp\wubi\lexstats.mjs "C:\Windows\InputMethod\CHS\ChsWubi.lex"
```

已验证：两个文件都能解析，记录数与头字段自洽（`declaredSize == 实际文件长度`，所有桶偏移 < 记录区长度，记录边界严格对齐到文件尾）。

---

## 9. 中文输入法端到端流程（截至当前核实程度）

> 步骤后的标记：✅=代码/数据已核实；◐=高置信推断；❓=未逐段确认。

1. **启用与激活** ✅
   用户在“设置 → 时间和语言 → 语言”中启用“微软五笔”（对应 TIP `{6a498709-…}` 下 `LanguageProfile\0x00000804\{82590C13-…}` 的 `Enable` 置 1）。输入法切换时，TSF 按 TIP CLSID 激活文本服务：COM 启动 `LocalServer32` = `ChsIME.exe`。
2. **类对象注册与 TIP 创建** ✅
   `ChsIME.exe` 启动后 `CoRegisterClassObject` 注册两个 TIP CLSID（`FUN_1400188f0`），`CoResumeClassObjects` 后 COM 可创建 TIP 对象。
3. **按语言配置文件分派初始化** ✅
   `FUN_140008f40`（五笔）与 `FUN_140009280`（拼音）在 `langid==0x804` 时分别把传入的 GUID 与注册表 LanguageProfile GUID 比较；命中则调用 `FUN_14000b2ac`（五笔）或 `FUN_14000b884`（拼音）。
4. **连接 TSF 桥并创建引擎** ✅/◐
   上述两个函数 `CoCreateInstance` 取得 msctf `TsfServices` 对象（CLSID `{39aedc00-…}`、IID `{b7143315-…}`），并把相应 TIP CLSID（`{6a498709-…}` / `{81d4e9c9-…}`）传入；随后 `FUN_14000f3e4`（调用者 `FUN_140016910`）`CoCreateInstance` 创建 `ChsEM.dll` 的“Modern IME CHS Editing Model”对象（CLSID `{96484065-…}`，IID `{0ce29bb8-…}`）。◐（桥接接口的具体方法名未定）
5. **引擎初始化（`Initialize` / `SetLocale` / `SetDocumentSetting`）** ✅
   引擎进入 `FUN_1505a5894` 构造 → `InputMethodHost::Initialize` → `SetLocale`（同时决定数据源标签：类型 1→`ChsPinyinD`，5→`ChsWubiD`，见 `FUN_1505a5ed0`）。
6. **按键进入引擎** ✅/◐
   TSF/宿主把按键事件交给 `InputMethodHost::OnKeyDown` / `OnKeyUp` / `OnStringKey` / `OnStringKeyV2` / `OnHotkey` / `OnQueuedBinaryDataKey` 等（见 §6.1）。这些方法多为 ETW 壳，真正的处理路径经 `OnStringKeyV2`（1343 B）、`OnHotkey`（257 B）等大函数及引擎内部对象完成。◐（按键分发到“编辑模型”的具体对象未完全展开）
7. **五笔编码规范化与查词** ✅（WubiDS 侧）
   引擎调用 WubiDS：`FUN_15048b358` 规范化输入（小写、首键 `a..y`、`z` 通配），`FUN_15048b670` 按首字符查桶并做前缀/简码匹配（`z` 通配；单字分支上限约 200），`FUN_15048bb7c` 把 `imscwubi` 记录转 0x68 字节候选对象，`FUN_15048c6ec`/`FUN_15048bdf8` 排序后返回候选向量。词库文件由 `FUN_15048b44c` 打开校验（优先 `ChsWubiNew.lex`，回退 `ChsWubi.lex`）。
8. **候选窗口与 MTF 联想** ✅/◐
   引擎通过 `CoreUICreate`（CoreUICandidateClient）或旧 UIManager（UIManagerCandidateClient）推候选；`MTFClient::SuggestionLatticeReady`/`SuggestionReady` 接收 `mtf.dll` 的联想/建议格（Suggestion Lattice/List/Property Bag）。候选数量与模式由 `Software\Microsoft\InputMethod\CandidateWindow\CHS\1`（`MaxCandidates`、`EnableFixedCandidateCountMode`）及 `Enable Cloud Candidate` / `Enable Dynamic Candidate Ranking` 控制；云候选由 `ChsProxyDS.dll` 调 `https://cn.bing.com/qsonhs.aspx?...&ds=kunlunadvance&count=30&q=%s` 产生（候选来源标签 `CLOUD`）。
9. **上屏（提交/组合结束）** ✅/◐
   选中/自动上屏后，引擎经 `InputMethodHost::NotifyCompositionFinalized`（及 `NotifyTextChanged`/`NotifySelectionChanged`/`NotifyCompositionTerminated`）通知宿主，由 TSF/桥完成文本提交与组合结束。
10. **配置与用户词库更新** ✅
    配置键（§6.6）多为 `REG_DWORD`/开关：如五笔自动上屏 `Wubi Auto-finalize Enable`、`WubiAutoFinalizeForMixEnable`、`WubiAutoFinalizeAt5thKeyEnable`，回车行为 `WubiEnterKeyAction(ForMix)`，单字候选/编码显示等。`ChsProxyDS.dll` 负责在线漫游与 `ChsWubiEUDPv1.lex` 等下载更新（WinHTTP + `OnlineRoaming\`）；也有通过 TaskScheduler `{0f87369f-…}` 与 WPN `{0c9281f9-…}` 的后台更新。

---

## 10. 复刻建议（工程路线）

1. **词库层（最确定、可立即落地）**
   - 按 §8 格式实现 `imscwubi` 读取器（校验 magic/版本/长度/桶表边界）；可直接移植 `lexdump.mjs` 的解析逻辑。
   - 数据结构：桶表 → 记录（code、word、weight、codeLen）；按编码建索引（最大码长 4，25 键）。
   - 查询：首键定桶；支持前缀匹配、简码（1–4 码）、`z` 通配（`FUN_15048b358` 语义）；每码候选数上限 200（WubiDS 单字分支）。
   - 排序：先实现“文件内 weight 升序”作为保守顺序，并注意 §8.4 的未确认点；后续可按 ChsEM 侧候选合并规则对齐。
2. **TSF TIP 层（按标准 TSF 实现，不必照搬私有接口）**
   - 注册：按 §3 建立 TIP CLSID + LanguageProfile（`0x00000804`）、`Category` 归类、`InprocServer32` 或 `LocalServer32`（自研可用标准进程内 TIP：实现 `ITfTextInputProcessor`、`ITfThreadMgrEventSink`、`ITfKeyEventSink`、`ITfTextEditSink`、`ITfCompositionSink` 等，并以 `ITfThreadMgr::ActivateEx`/`RegisterThreadMgrEventSink` 接入）。
   - 说明：微软自身栈用 `LocalServer32=ChsIME.exe` + msctf `TsfServices`（`{39aedc00-…}`/`{b7143315-…}`）完成跨进程桥接，并定义了私有 `InputMethodHost` 接口（`{0ce29bb8-…}`）与私有数据源加载器（`{ec8f67f0-…}` 等）。这些私有 CLSID/接口没有公开文档，**不适合作为复刻实现接口**；只可作为行为参照。✅（事实）◐（建议）
3. **编辑模型层**
   - 组合串（composition）维护 + 候选计算 + 上屏/取消/回退；与词库层解耦。
   - 候选来源可先实现 `MAIN`（词库）、`UDL`/`UDL_WORD`（用户词）、`UDP_USER`（五笔 EUDP）、预留 `CLOUD`。
   - 配置项按 §6.6 使用同名注册表值（`HKCU\Software\Microsoft\InputMethod\Settings\CHS` 等），便于行为对齐；配置读取失败要有默认值。
4. **候选 UI**
   - CoreUI（`CoreMessaging!CoreUICreate`）与 `UIManager` 是系统内部候选窗口实现；自研可直接用普通窗口（分层/无焦点窗口），但需保持 `MaxCandidates`/固定候选数等配置语义。
   - 五笔特有交互：四码/第五键自动上屏、回车行为、单字/词组候选、编码显示开关。
5. **数据与测试**
   - 用真实词库做回归：`a→工`、`aa→式`、`q→我`、`w→人`、`g→一`、`wq→你`、`aawt→工作/工伤/…`；`z` 通配用例；简码与全码切换；超过 4 码输入；非法首字符（`z` 首位）处理。
   - 对 `weight` 与最终顺序做差异观测（见 §11），用真实系统做对照测试（同编码下系统显示顺序 vs 本地顺序）。
6. **合规/法律提示**
   - 词库文件与系统二进制为微软组件，复刻实现应使用自研词库数据或获得授权后再分发数据文件；本文档仅做互操作分析记录。

---

## 11. 未确认与后续工作

| 编号 | 未确认项 | 现状 |
|---|---|---|
| U1 | `ChsIME.exe` 与 `TsfServices`/`ChsEM` 之间每个 vtable 调用的确切方法名与顺序 | 已定位 `CoCreateInstance` 与关键 GUID；未逐调用命名（`FUN_14000b2ac` 后半段的 vtable 调用语义待解） |
| U2 | `ChsEM` 的 `InputMethodHost` 中 42–45 字节的“壳方法”为何只记 ETW 事件 | 可能为事件钩子/占位；实际按键处理在 `OnStringKeyV2` 等大函数及内部对象（未展开） |
| U3 | 词库 `weight` 的确切算法与用途；最终候选顺序（WubiDS 比较器 vs ChsEM 合并排序） | §8.4 已核实存储升序与词条级一致性；比较器未直接使用 weight |
| U4 | `imscwubi` 头 `0x18` checksum 算法 | 未识别（可能为 CRC/哈希/覆盖区间的校验）；解析器目前不校验该值 |
| U5 | 引擎 CLSID 表 `0x15064f508` 一组 GUID（`{5f80c8ba-…}`、`{c3a0b2d3-…}`、`{79b6cb08-…}`、`{b0d2c6e7-…}`、`{aeb2bf55-…}`）用途 | 未在 ChsIME 中全部找到对应 |
| U6 | `ChsPinyinDS.dll`/`ChsAdvancedDS.dll`/`ChsRoaming.dll`/`ChxEM.DLL`/`IHDS.DLL` 内部流程 | 仅做字符串/PE 级与部分 CLSID 扫描；未反编译（ChsProxyDS、ChsIFEComp 已反编译但未逐函数分析） |
| U7 | 五笔 EUDP（`ChsWubiEUDPv1.lex`）文件格式 | 未取到实际文件、未解析 |
| U8 | 云候选（`kunlunadvance`）请求/响应格式与启用条件 | 仅确认端点和参数模板；未分析响应解析函数 |
| U9 | 输入法“候选窗口” CoreUI 的完整事件码表 | 仅确认 `CoreUICandidateClient::HandleEvent`/`UIManagerCandidateClient::HandleEvent` 存在与部分事件分支 |
| U10 | `ChsEM` 的 DataSourceManager 对象由谁创建（宿主传入或引擎自建） | `param_1[7]`/`param_1+0x38` 模式已定位；创建来源未确认 |

---

## 12. 附录

### A. 关键 GUID 清单（全部为二进制/注册表核实）

| 名称/含义 | GUID |
|---|---|
| Wubi TIP CLSID（CImeServerChs） | `{6a498709-e00b-4c45-a018-8f9e4081ae40}` |
| Pinyin TIP CLSID（CImeServerChs） | `{81d4e9c9-1d3b-41bc-9e6c-4b40bf79e35e}` |
| Wubi LanguageProfile GUID | `{82590c13-f4dd-44f4-ba1d-8667246fdf8e}` |
| Pinyin LanguageProfile GUID | `{fa550b04-5ad7-411f-a5ac-ca038ec515d7}` |
| TsfServices CLSID（msctf.dll） | `{39aedc00-6b60-46db-8d31-3642be0e4373}` |
| TsfServices 请求 IID（ChsIME） | `{b7143315-4f17-4eff-bd8b-99f8d7feece6}` |
| ChsEM CLSID（Modern IME CHS Editing Model） | `{96484065-846e-4c01-8d2a-44253f59b606}` |
| ChsEM 主接口 IID（InputMethodHost，ChsIME 请求） | `{0ce29bb8-9c0f-449e-8dcf-ab2469d3886d}` |
| ChsEM 第二接口 IID（QI 接受） | `{ff14d3eb-e7f0-4d58-b85f-aebdb3a0096c}` |
| ChsWubiDS CLSID | `{61b7f4e6-ecd0-4da8-ab2f-9517cdb4b8f1}` |
| ChsPinyinDS 主数据源 CLSID | `{32314bc0-be41-42ea-89b5-2ce53085e22d}` |
| ChsPinyinDS 语言工具 CLSID | `{32314bc0-be41-42ea-89b5-2ce53085e22e}` |
| ChsProxyDS CLSID | `{ec8f67f0-a2de-4868-98e6-eaad214bcdc6}` |
| ChsAdvancedDS CLSID | `{5593941a-f61c-49c3-85f1-d00ebf0d4eb2}` |
| ChsRoaming CLSID | `{38018c19-b0ed-489f-a9dc-96ebf886450b}` |
| ChsIFEComp CLSID（MSIME.China.7） | `{e4288337-873b-11d1-baa0-00aa00bbb8c0}` |
| CLSID_TF_ThreadMgr（ChsIME 引用） | `{529a9e6b-6587-4f23-ab9e-9c7d683e3c50}` |
| MTF Suggestion Lattice Client | `{898f8bc2-c6e3-4cd7-b04a-72e5b490b4c6}` |
| MTF Property Bag | `{26445657-50e1-4c9f-8378-ff028fd26816}` |
| MTF Suggestion List | `{b8445657-c149-4f95-8cff-49d39b615f27}` |
| ChsEM IID（MTF 相关） | `{06445657-fc23-11e3-a6ad-b4b52fe06611}`、`{47445657-8d68-4b3b-b716-b0debdd9b3f5}`、`{c4445657-6908-45eb-a6b9-2f1ea4b2a03b}`、`{7f445657-d12f-426f-a09d-f8df369d9a50}` |
| 其他 ChsEM 常量 GUID | `{0f9fdb2d-1804-4cde-a2f9-9b380cdacf7a}`、`{c3a0b2d3-eb9d-42ff-a7ff-f85ed899f6f5}`、`{c291dd0f-bdd2-4610-920d-54f0518fd9ba}` |
| WPN Platform | `{0c9281f9-6da1-4006-8729-de6e6b61581c}` |
| TaskScheduler | `{0f87369f-a4e5-4cfc-bd3e-73e6154572dd}` |

### B. 关键地址速查

- **ChsIME.exe**（ImageBase `0x140000000`）：`FUN_1400188f0`（注册类对象）、`FUN_140018890`（注销）、`FUN_140008f40`/`FUN_140009280`（按 profile 分派）、`FUN_14000b2ac`/`FUN_14000b884`（TsfServices 桥 + TIP 初始化）、`FUN_14000f3e4`（创建 ChsEM）、`FUN_140016910`（引擎初始化调用者）；常量：`0x14002cf10`（五笔 profile GUID）、`0x14002cf20`（拼音 profile GUID）、`0x14002ced0`/`0x14002cee0`（TIP CLSID）、`0x14002c7d8`（ChsEM CLSID）、`0x14002cfa0`（InputMethodHost IID）。
- **ChsEM.dll**（ImageBase `0x150580000`）：QI 辅助 `0x150597840`；InputMethodHost vtable 基址 `0x150631b98`（§6.1 表）；`FUN_1505a5894`（引擎构造）、`FUN_1505a5ed0`（模式→数据源标签）、`FUN_1505aba4c`（候选来源标签）、`FUN_1505b68ec`（数据源令牌缓存）、`FUN_1505b6380`（ProxyDS 创建）、`FUN_1505b6270`/`FUN_1505b64f0`/`FUN_1505b6130`/`FUN_1505b5660`（PinyinDS 创建/批量创建）、`FUN_1505da5fc`/`FUN_150602598`（语言工具）、`FUN_1505b5410`/`FUN_1505d8620`/`FUN_1505de348`/`FUN_1505dfdb0`/`FUN_1505e1a90`/`FUN_1505f7f90`/`FUN_1505e11dc`（MTF/WPN/TaskScheduler 等 CLSID 创建）、`FUN_1506193b0`（CoreUICreate）、`FUN_1505be560`（UIManagerCandidateClient::HandleEvent）、`FUN_1505b52a0`（MTFClient::SuggestionLatticeReady）。
- **ChsWubiDS.dll**（ImageBase `0x150480000`）：见 §7.1 表。

### C. 复现命令（Git Bash / cmd）

```bash
# 反编译（Ghidra 12.1.4 headless，可复用脚本 DumpWubi.java；runany.bat 必须 CRLF）
cmd //c 'D:\temp\wubi\runany.bat ChsWubiDS.dll wubi D:\temp\wubi\decompiled.txt'
cmd //c 'D:\temp\wubi\runany.bat ChsIME.exe  ime  D:\temp\wubi\ime.decompiled.txt'
cmd //c 'D:\temp\wubi\runany.bat ChsEM.dll   em   D:\temp\wubi\em.decompiled.txt'
cmd //c 'D:\temp\wubi\runany.bat ChsProxyDS.dll proxy D:\temp\wubi\proxy.decompiled.txt'
cmd //c 'D:\temp\wubi\runany.bat ChsIFEComp.dll ife D:\temp\wubi\ife.decompiled.txt'
# 输出中应有 "FUNCTIONS <n> FAILED 0"

# 词库解析/统计
node D:\temp\wubi\lexdump.mjs "C:\Windows\InputMethod\CHS\ChsWubi.lex"
node D:\temp\wubi\lexstats.mjs "C:\Windows\InputMethod\CHS\ChsWubi.lex"

# CLSID 交叉引用扫描（修正后的 GUID 小端编码）
node D:\temp\wubi\guidscan.mjs C:/Windows/System32/InputMethod/CHS C:/Windows/System32/InputMethod/SHARED

# 注册表
powershell -NoProfile -Command "Get-ChildItem 'HKLM:\SOFTWARE\Microsoft\CTF\TIP\{6a498709-e00b-4c45-a018-8f9e4081ae40}' -Recurse | ForEach-Object { $_.Name; Get-ItemProperty $_.PSPath }"
```

### D. 本次产物清单（`D:\temp\wubi\`）

| 文件 | 内容 |
|---|---|
| `ANALYSIS.md` | 本文档 |
| `decompiled.txt` | ChsWubiDS.dll 反编译（549 函数 / 0 失败） |
| `ime.decompiled.txt` | ChsIME.exe 反编译（1018 函数 / 0 失败，34,934 行） |
| `em.decompiled.txt` | ChsEM.dll 反编译（4445 函数 / 0 失败，≈3.8 MB） |
| `proxy.decompiled.txt` | ChsProxyDS.dll 反编译（843 函数 / 0 失败） |
| `ife.decompiled.txt` | ChsIFEComp.dll 反编译（1986 函数 / 0 失败） |
| `lexdump.mjs` / `lexstats.mjs` | `imscwubi` 解析器与统计脚本（已对 ChsWubi.lex / ChsWubiNew.lex 实测） |
| `pe.mjs` / `strxref.mjs` / `guidscan.mjs` | PE/GUID/字符串交叉引用辅助脚本 |
| `scripts/DumpWubi.java` | Ghidra 导出脚本（输出路径作为脚本参数） |
| `runany.bat` | Ghidra headless 启动包装（参数：二进制、工程名、输出文件） |
| `ChsIME.exe`、`ChsEM.dll`、`ChsWubiDS.dll`、`ChsProxyDS.dll`、`ChsIFEComp.dll` | 用于分析的二进制副本（只读分析，未修改） |
| `em.log`、`ime.log`、`proxy.log`、`headless.log` | Ghidra 运行日志（含 `FUNCTIONS/FAILED` 统计行） |

---

*文档依据截至 2026-12-15 的二进制与注册表状态整理；标注 ❓ 的条目建议在继续跟踪 §11 的 U1–U10 后补充。*
