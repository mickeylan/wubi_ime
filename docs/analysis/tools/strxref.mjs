import fs from 'node:fs';
import {openPE} from './pe.mjs';
const [,, bin, decFile, ...needles] = process.argv;
const pe=openPE(bin); const b=pe.b; const dec=fs.readFileSync(decFile,'utf8');
const b64=Buffer.alloc(8);
function vaOf(off){ for(const s of pe.secs) if(off>=s.ro && off<s.ro+s.rs) return pe.ib+s.va+(off-s.ro); return -1; }
for (const needle of needles) {
  const w=Buffer.from(needle,'utf16le');
  const hits=[]; let i=-1; while((i=b.indexOf(w,i+1))>=0) hits.push(i);
  console.log('=== '+JSON.stringify(needle)+' occurrences: '+hits.length);
  for (const off of hits) {
    const va=vaOf(off);
    // count pointers
    b64.writeBigUInt64LE(BigInt(va));
    const ptrs=[]; let j=-1; while((j=b.indexOf(b64,j+1))>=0) ptrs.push(vaOf(j));
    console.log('  str @file 0x'+off.toString(16)+' va 0x'+va.toString(16)+' ptr slots: '+ptrs.map(p=>'0x'+p.toString(16)).join(', '));
    for (const p of ptrs) {
      const hx=p.toString(16);
      const re=new RegExp('0x'+hx.replace(/^1506/,'1506'),'i');
      const lines=dec.split('\n').filter(l=>/0x1506[0-9a-f]{5}/i.test(l) && l.toLowerCase().includes(hx));
      console.log('    refs to slot 0x'+hx+': '+lines.slice(0,6).map(l=>l.trim().slice(0,140)).join(' || '));
    }
  }
}
