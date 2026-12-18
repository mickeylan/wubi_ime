# Embedded English data

These files are copied unchanged from `qingjian-team/qingjian-dicts`
(commit `cabc206567880290f949da7164de9f09f872a352`) with the project owner's
authorization. They are embedded into `wubi_tsf.dll` by `wubi_lex::english`.

| File | Qingjian source | License |
| --- | --- | --- |
| `english.tsv` | `official/lexicon/en/english.tsv` v1.0.2 | MIT AND CC-BY-SA-4.0 AND GPL-3.0-or-later |
| `glossary-zh.tsv` | `official/glossary/zh/glossary.tsv` v1.0.1 | CC-BY-SA-4.0 (LLM generated, ~170 human edits) |
| `english-ipa.tsv` | `official/lexicon/en/ipa/english-ipa.tsv` v1.0.0 | BSD-2-Clause (derived from CMUdict) |

See `licenses/qingjian-dicts-NOTICE.txt` and the license texts under
`licenses/` for attribution, hashes and full terms. The embedded English data
is separate from the MIT-licensed source code; it is not part of the P2
manually-reviewed dictionary acceptance and P2 remains unchecked.

At runtime `wubi_lex::english` also derives a lazy Chinese-to-English exact
index from the unchanged `glossary-zh.tsv` (no extra source files and no
network access). It only matches the stored Chinese gloss text, ranks the
English words by wordfreq score, and is not a manually reviewed bidirectional
dictionary.
