# `.mldict` v1（P1 第一小步）

状态：P1 的最小可运行闭环，只包含 TSV → `.mldict` → 校验/中文精确查询/TSV 导出。
不含 P1 其余验收项（Rime/CSV/TXT、只读多词典分层、后台大文件导入、授权人工核验）。
格式与实现都以本文件为准；未测项不写成已通过。

## 1. TSV 输入

UTF-8，可有 BOM；第一非空行必须是固定表头，一行代表一个义项：

```text
zh	en	pos	pinyin	wubi	frequency	ipa	example
词典	dictionary	n	ci dian	ynma	1200	ˈdɪkʃənəri	A dictionary lists words.
词典	lexicon	n	ci dian	ynma	80	ˈleksɪkən	We compiled a bilingual lexicon.
学习	study	v	xue xi	ipnu	900	ˈstʌdi	We study offline.
学习	learn	v	xue xi	ipnu	800	ˈlɜːn	Learn one word a day.
```

| 列 | 必填 | 规则 |
| --- | --- | --- |
| `zh` | 是 | 中文词头，UTF-8，≤ 256 字节 |
| `en` | 是 | 英文义项，UTF-8，≤ 1024 字节 |
| `pos` | 否 | 词性，≤ 64 字节 |
| `pinyin` | 否 | 拼音，≤ 256 字节；是否带声调由数据自己标明 |
| `wubi` | 否 | 五笔编码，1–4 个 ASCII 字母 a–y（大小写均可） |
| `frequency` | 否 | 0–4294967294 的整数；空表示无词频（4294967295 保留） |
| `ipa` | 否 | 音标，≤ 512 字节；英式/美式可在数据中自行标记 |
| `example` | 否 | 例句，≤ 4096 字节 |

- 同一 `zh` 的多行会归为一个词头，义项顺序按输入顺序保留；再次导出时同一词头的行相邻。
- 空行跳过；字段内不允许制表符、换行或其他控制字符，也不允许 U+FFFD 替换字符。
- 整个文件必须是合法 UTF-8；乱码、缺列、多列、非法词频、非法五笔编码都会带行号拒绝。
- 输入上限 64 MiB；词头上限 1,000,000，义项上限 2,000,000。
- 不做引号/转义展开：TSV 字段就是原文字。

## 2. 二进制 v1 布局

全部小端序。文件 = 固定头 160 字节 + 元数据 UTF-8 文本 + 正文。

| 偏移 | 类型 | 内容 |
| --- | --- | --- |
| 0x00 | 8 字节 | magic `MLDICT\0\0` |
| 0x08 | u32 | 主版本，必须为 1 |
| 0x0c | u32 | 次版本，必须为 0 |
| 0x10 | u32 | 头长度，必须为 160 |
| 0x14 | u32 | flags，必须为 0 |
| 0x18 | u64 | 实际文件长度 |
| 0x20 | u64 | 词头数 |
| 0x28 | u64 | 义项总数 |
| 0x30 | u64 | 元数据字节数 |
| 0x38 | u64 | 正文字节数 |
| 0x40 | u64 | 正文偏移（必须等于 160 + 元数据长度） |
| 0x48 | u64 | 元数据 FNV-1a 64 |
| 0x50 | u64 | 正文 FNV-1a 64 |
| 0x58 | u64 | 有 `wubi` 的词头数 |
| 0x60 | u64 | 有 `pinyin` 的词头数 |
| 0x68 | u64 | 有 `frequency` 的词头数 |
| 0x70 | u64 | 有 `pos` 的词头数 |
| 0x78 | u64 | 有 `ipa` 的词头数 |
| 0x80 | u64 | 有 `example` 的词头数 |
| 0x88–0x9f | 24 字节 | 保留，必须为 0 |

元数据是每行 `key=value` 的 UTF-8 文本。必需键：`format=mldict`、`format_version=1`、
`language`、`source`、`license`、`license_version`。可选键：`source_url`、`generated`。
键重复、缺键、未知键、空值或控制字符都会被拒绝。默认不写生成时间，保证相同输入产生相同字节；
需要记录时用 `--generated TEXT` 显式写入。

正文按词头顺序编码：

```text
u32 zh_len, zh UTF-8
u32 sense_count                    (>= 1)
每个义项:
  u32 en_len, en UTF-8
  u32 pos_len, pos UTF-8
  u32 pinyin_len, pinyin UTF-8
  u32 wubi_len, wubi UTF-8
  u32 frequency                    (0xffff_ffff = 无)
  u32 ipa_len, ipa UTF-8
  u32 example_len, example UTF-8
```

所有字符串在解码时重新校验 UTF-8、控制字符和长度；正文末尾多余字节会被拒绝。
哈希算法为 FNV-1a 64，分别覆盖元数据字节和正文字节。

## 3. 校验与限制

加载时依次检查：magic、主/次版本、头长度、flags、保留字节、文件长度、分段长度、
元数据/正文哈希、UTF-8、词头/义项计数、覆盖计数、字段上限。任一失败整份拒绝，不返回部分词典。

| 限制 | 值 |
| --- | --- |
| `.mldict` 文件 | 256 MiB |
| 正文 | 256 MiB |
| 元数据 | 64 KiB |
| 元数据单值 | 2048 字节 |
| 词头 | 1,000,000 |
| 义项 | 2,000,000 |

读取文件前先检查磁盘长度，再最多读取“上限 + 1”字节，避免异常长度直接引发大分配。
`build` 和 `export --out` 都使用 `create_new`，目标已存在时退出码 1，原文件不变。

## 4. 可复现命令

在仓库根目录执行（样例和输出都只放在 `target/`）：

```powershell
cargo build -p wubi-cli --offline
# 将上面的 TSV 示例保存为 target/mldict-doc.tsv，然后：
cargo run -q -p wubi-cli --offline -- mldict build target/mldict-doc.tsv `
  --out target/mldict-doc.mldict `
  --source "hand-written example" --license "CC0-1.0" --license-version "1.0"
cargo run -q -p wubi-cli --offline -- mldict verify target/mldict-doc.mldict
cargo run -q -p wubi-cli --offline -- mldict query target/mldict-doc.mldict 词典
cargo run -q -p wubi-cli --offline -- mldict export target/mldict-doc.mldict `
  --out target/mldict-doc.out.tsv
```

- `verify` 输出条目数、义项数、来源、许可证、两个哈希和覆盖计数；失败时打印原因并以 1 退出。
- `query` 只做中文词头精确匹配，按义项顺序输出固定九列；未命中不输出内容，退出码 0。
- `export` 不写 `--out` 时输出到 stdout；在输入无 BOM、LF 换行且同一词头的行相邻时，写出内容应与输入 TSV 逐字节一致。
- 重复执行 `build`/`export --out` 前需换新路径或删除旧输出，否则会被拒绝覆盖。

测试：

```powershell
cargo test -p wubi-lex -p wubi-cli --offline -- --test-threads=1
```

单元测试覆盖正常往返、义项顺序、覆盖计数、未知版本、截断、正文损坏、超限计数、缺元数据、
乱码、畸形行和拒绝覆盖；CLI 集成测试在 `target/mldict-cli-tests/` 下跑完整往返与反例。

## 5. 明确不在本步内

- 不联网、不抓取词库、不读取相邻仓库或个人词表。
- 不实现 CSV/TXT/Rime 导入导出。
- 不实现只读/个人/行业词典分层、并发导入、原子替换和回滚。
- 元数据只检查字段存在与格式；来源和许可证的真实性仍需人工核验，内容校验不证明授权。
