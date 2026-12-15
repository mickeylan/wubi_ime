// lexdump.mjs - parser for Microsoft CHS Wubi lexicon files (ChsWubi.lex / ChsWubiNew.lex)
// Reverse-engineered from ChsWubiDS.dll (chswubilexmgr.cpp / chswubidsimpl.cpp), 2026.
//
// File layout (little-endian):
//   0x00  8   magic "imscwubi"
//   0x08  u32 format version (0x00010001)
//   0x0c  u32 offset of bucket table (normally 0x40)
//   0x10  u32 offset of record area base (normally 0xa8)
//   0x14  u32 declared file size (must equal actual size)
//   0x18  u32 checksum / hash (algorithm not yet identified)
//   0x1c..0x40 zero padding
//   bucket table: 26 x u32 = byte offsets (relative to record base) for codes starting a..z
//                 bucket[i+1] - bucket[i] is the byte size of bucket i
//   record area (base = header offset 0x10):
//     u16 size      total record bytes (stride)
//     u16 weight    ordering/priority value (semantics TBD), sorted-ish within a code
//     u16 codeLen   number of wubi keys (1..4)
//     wchar code[4] code letters, zero padded to 4 UTF-16 code units (8 bytes at +6..+0xe)
//     wchar word[]  NUL-terminated UTF-16LE candidate word (single char or phrase)
//
// Usage: node lexdump.mjs <ChsWubi.lex> [--tsv out.tsv] [--limit N]

import fs from 'node:fs';

function parseLex(file) {
  const b = fs.readFileSync(file);
  if (b.length < 0xa8) throw new Error('file too small');
  const magic = b.toString('latin1', 0, 8);
  if (magic !== 'imscwubi') throw new Error('bad magic: ' + JSON.stringify(magic));
  const version = b.readUInt32LE(8);
  const table1 = b.readUInt32LE(0x0c);
  const table2 = b.readUInt32LE(0x10);
  const declaredSize = b.readUInt32LE(0x14);
  const checksum = b.readUInt32LE(0x18);
  if (!(table1 < b.length && table2 <= b.length)) throw new Error('bad table offsets');
  const bucketCount = Math.floor((table2 - table1) / 4);
  const buckets = [];
  for (let i = 0; i < bucketCount; i++) buckets.push(b.readUInt32LE(table1 + i * 4));
  const records = [];
  let firstLetter = 'a';
  for (let bi = 0; bi < bucketCount; bi++) {
    let off = buckets[bi];
    const end = bi + 1 < bucketCount ? buckets[bi + 1] : b.length - table2;
    while (off < end) {
      const p = table2 + off;
      if (p + 0x10 > b.length) throw new Error('record out of bounds @' + off);
      const size = b.readUInt16LE(p);
      if (!size) break;
      const weight = b.readUInt16LE(p + 2);
      const codeLen = b.readUInt16LE(p + 4);
      if (codeLen < 1 || codeLen > 4) throw new Error('bad codeLen ' + codeLen + ' @' + off);
      const code = b.toString('utf16le', p + 6, p + 6 + codeLen * 2);
      let q = p + 0xe;
      let word = '';
      for (;;) {
        if (q + 2 > b.length) throw new Error('unterminated word @' + off);
        const c = b.readUInt16LE(q);
        q += 2;
        if (!c) break;
        word += String.fromCharCode(c);
      }
      records.push({ bucket: firstLetter, code, weight, codeLen, word });
      off += size;
    }
    firstLetter = String.fromCharCode(firstLetter.charCodeAt(0) + 1);
  }
  return { magic, version, table1, table2, declaredSize, checksum, bucketCount, buckets, records };
}

const args = process.argv.slice(2);
if (args.length < 1) {
  console.error('usage: node lexdump.mjs <file.lex> [--tsv out.tsv] [--limit N]');
  process.exit(2);
}
const file = args[0];
const tsvIdx = args.indexOf('--tsv');
const limitIdx = args.indexOf('--limit');
const r = parseLex(file);
const unique = new Set(r.records.map(x => x.code));
console.log(JSON.stringify({
  file, size: fs.statSync(file).size,
  magic: r.magic, version: '0x' + r.version.toString(16),
  table1: '0x' + r.table1.toString(16), table2: '0x' + r.table2.toString(16),
  declaredSize: r.declaredSize, checksum: '0x' + r.checksum.toString(16),
  buckets: r.bucketCount, records: r.records.length, uniqueCodes: unique.size,
  sample: r.records.slice(0, 8),
}, null, 2));
if (tsvIdx >= 0 && args[tsvIdx + 1]) {
  const out = args[tsvIdx + 1];
  const lines = ['code\tweight\tword'];
  for (const x of r.records) lines.push(x.code + '\t' + x.weight + '\t' + x.word);
  fs.writeFileSync(out, lines.join('\n') + '\n');
  console.log('wrote TSV:', out, lines.length - 1, 'rows');
}
if (limitIdx >= 0 && args[limitIdx + 1]) {
  console.log('first', args[limitIdx + 1], 'records:', r.records.slice(0, Number(args[limitIdx + 1])));
}
