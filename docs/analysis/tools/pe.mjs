import fs from 'node:fs';
export function openPE(p){
  const b=fs.readFileSync(p);
  const pe=b.readUInt32LE(0x3c);
  const nsec=b.readUInt16LE(pe+6);
  const optSize=b.readUInt16LE(pe+20);
  const opt=pe+24;
  const magic=b.readUInt16LE(opt);
  const ib=magic===0x20b? Number(b.readBigUInt64LE(opt+24)) : b.readUInt32LE(opt+28);
  const secs=[];
  let so=opt+optSize;
  for(let i=0;i<nsec;i++){ const o=so+i*40; let name=b.slice(o,o+8).toString('latin1').replace(/\0+$/,''); const vs=b.readUInt32LE(o+8), va=b.readUInt32LE(o+12), rs=b.readUInt32LE(o+16), ro=b.readUInt32LE(o+20); secs.push({name,va,vs,ro,rs}); }
  function rva2off(rva){ for(const s of secs){ if(rva>=s.va && rva<s.va+Math.max(s.vs,s.rs)) return rva-s.va+s.ro; } return -1; }
  function va2off(va){ return rva2off(va-ib); }
  function guidAt(va){ const off=va2off(va); if(off<0||off+16>b.length) return null;
    const d1=b.readUInt32LE(off), d2=b.readUInt16LE(off+4), d3=b.readUInt16LE(off+6); const d4=b.slice(off+8,off+16);
    const hex=x=>x.toString(16).padStart(2,'0');
    return `{${d1.toString(16).padStart(8,'0')}-${d2.toString(16).padStart(4,'0')}-${d3.toString(16).padStart(4,'0')}-${d4.slice(0,2).toString('hex')}-${d4.slice(2).toString('hex')}}`;
  }
  return {b, secs, ib, va2off, rva2off, guidAt};
}
if ((process.argv[1]||'').endsWith('pe.mjs')) {
  const pe=openPE(process.argv[2]);
  for (const a of process.argv.slice(3)) { const va=Number('0x'+a.replace(/^0x/,'')) + pe.ib; console.log(a, pe.guidAt(va)); }
}
