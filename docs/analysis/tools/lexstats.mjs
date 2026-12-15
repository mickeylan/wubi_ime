import fs from 'node:fs';
function parseLex(file) {
  const b = fs.readFileSync(file);
  const table1 = b.readUInt32LE(0x0c), table2 = b.readUInt32LE(0x10);
  const bucketCount = Math.floor((table2 - table1) / 4);
  const buckets = []; for (let i = 0; i < bucketCount; i++) buckets.push(b.readUInt32LE(table1 + i * 4));
  const recs = []; let letter = 0;
  for (let bi = 0; bi < bucketCount; bi++) {
    let off = buckets[bi]; const end = bi + 1 < bucketCount ? buckets[bi + 1] : b.length - table2;
    while (off < end) {
      const p = table2 + off; const size = b.readUInt16LE(p); if (!size) break;
      const weight = b.readUInt16LE(p + 2), codeLen = b.readUInt16LE(p + 4);
      const code = b.toString('utf16le', p + 6, p + 6 + codeLen * 2);
      let q = p + 0xe, word = '';
      for (;;) { const c = b.readUInt16LE(q); q += 2; if (!c) break; word += String.fromCharCode(c); }
      recs.push({ b: String.fromCharCode(97 + bi), code, weight, codeLen, word });
      off += size;
    }
  }
  return recs;
}
const file = process.argv[2];
const recs = parseLex(file);
const groups = new Map();
for (const r of recs) { if (!groups.has(r.code)) groups.set(r.code, []); groups.get(r.code).push(r); }
let multi = 0, desc = 0, asc = 0, unsorted = 0;
for (const [, g] of groups) { if (g.length < 2) continue; multi++;
  let d = true, a = true;
  for (let i = 1; i < g.length; i++) { if (g[i - 1].weight < g[i].weight) d = false; if (g[i - 1].weight > g[i].weight) a = false; }
  if (d) desc++; else if (a) asc++; else unsorted++;
}
console.log({ file, records: recs.length, codes: groups.size, multiCodes: multi, nonIncreasingWeight: desc, nonDecreasingWeight: asc, mixed: unsorted });
const show = ['a','aa','aawt','q','w','g','aaaa','abcd','wq'];
for (const c of show) { const g = groups.get(c); if (g) console.log(c, '=>', g.map(x => x.word + '(' + x.weight + ')').join(' ')); }
// distribution of weights per multi-code: does weight vary?
let sameW = 0, varW = 0; for (const [, g] of groups) if (g.length > 1) { const s = new Set(g.map(x => x.weight)); s.size === 1 ? sameW++ : varW++; }
console.log({ sameWeightWithinCode: sameW, varyingWeightWithinCode: varW });
// top weights examples
const top = [...recs].sort((x, y) => y.weight - x.weight).slice(0, 12);
console.log('highest weights:', top.map(x => x.code + ':' + x.word + '(' + x.weight + ')').join(' '));
const low = [...recs].sort((x, y) => x.weight - y.weight).slice(0, 8);
console.log('lowest weights:', low.map(x => x.code + ':' + x.word + '(' + x.weight + ')').join(' '));
// record size distribution
const sz = {}; for (const r of recs) { const s = 14 + (r.word.length + 1) * 2; sz[s] = (sz[s] || 0) + 1; }
console.log('record size histogram:', sz);
