import fs from 'node:fs';
const b = fs.readFileSync(process.argv[2]);
const NUL = String.fromCharCode(0);
const trim = (s) => s.split(NUL)[0];
const peOff = b.readUInt32LE(0x3C);
const sig = b.toString('latin1', peOff, peOff+4);
const machine = b.readUInt16LE(peOff+4);
const nsec = b.readUInt16LE(peOff+6);
const optSize = b.readUInt16LE(peOff+20);
const optOff = peOff+24;
const magic = b.readUInt16LE(optOff);
const is64 = magic === 0x20b;
console.log('sig', sig, 'machine', '0x'+machine.toString(16), 'nsec', nsec, 'magic', '0x'+magic.toString(16), 'is64', is64);
const imageBase = is64 ? b.readBigUInt64LE(optOff+24) : BigInt(b.readUInt32LE(optOff+28));
console.log('ImageBase 0x'+imageBase.toString(16), 'EntryRVA 0x'+b.readUInt32LE(optOff+16).toString(16), 'Subsystem', b.readUInt16LE(optOff+68));
const ddirOff = optOff + (is64?112:96);
const names = ['Export','Import','Resource','Exception','Security','BaseReloc','Debug','Arch','GlobalPtr','TLS','LoadConfig','BoundImport','IAT','DelayImport','CLR','Reserved'];
const dirs = [];
for (let i=0;i<16;i++){ const rva=b.readUInt32LE(ddirOff+i*8), sz=b.readUInt32LE(ddirOff+i*8+4); if(rva||sz) dirs.push([names[i],rva,sz]); }
console.log('DataDirectories', dirs.map(([n,r,s])=>n+':rva=0x'+r.toString(16)+',size='+s).join(' | '));
const secOff = optOff + optSize;
const secs=[];
for(let i=0;i<nsec;i++){
  const o=secOff+i*40;
  const name=trim(b.toString('latin1',o,o+8));
  secs.push({name, vsize:b.readUInt32LE(o+8), vaddr:b.readUInt32LE(o+12), rsize:b.readUInt32LE(o+16), roff:b.readUInt32LE(o+20), chars:'0x'+b.readUInt32LE(o+36).toString(16)});
}
console.log('sections', JSON.stringify(secs));
const rvaToOff = (rva)=>{ for(const s of secs){ if(rva>=s.vaddr && rva < s.vaddr+Math.max(s.vsize,s.rsize)) return rva - s.vaddr + s.roff; } return -1; };
const cstr=(off)=>{ if(off<0) return '?'; let e=off; while(e<b.length && b[e]!==0) e++; return b.toString('latin1',off,e); };
const expDir = dirs.find(d=>d[0]==='Export');
if (expDir){
  const eo=rvaToOff(expDir[1]);
  const nFuncs=b.readUInt32LE(eo+20), nNames=b.readUInt32LE(eo+24), addrFuncs=b.readUInt32LE(eo+28), addrNames=b.readUInt32LE(eo+32), addrOrds=b.readUInt32LE(eo+36);
  console.log('Exports:', nFuncs, 'names', nNames, 'dllName', cstr(rvaToOff(b.readUInt32LE(eo+12))));
  const fo=rvaToOff(addrFuncs), no=rvaToOff(addrNames), oo=rvaToOff(addrOrds);
  for(let i=0;i<nNames;i++){ const nm=cstr(rvaToOff(b.readUInt32LE(no+i*4))); const ord=b.readUInt16LE(oo+i*2); const frva=b.readUInt32LE(fo+ord*4); console.log('  export', nm, 'ord', ord, 'rva 0x'+frva.toString(16)); }
}
const impDir = dirs.find(d=>d[0]==='Import');
if (impDir){
  let o=rvaToOff(impDir[1]);
  console.log('Imports:');
  while(true){
    const oft=b.readUInt32LE(o), nameRva=b.readUInt32LE(o+12), ft=b.readUInt32LE(o+16);
    if(!oft && !nameRva && !ft) break;
    const lib = cstr(rvaToOff(nameRva));
    console.log(' ', lib);
    let t=rvaToOff(oft||ft);
    for(let i=0;;i++){
      const v = is64 ? b.readBigUInt64LE(t+i*8) : BigInt(b.readUInt32LE(t+i*4));
      if(v===0n) break;
      const hi = is64?0x8000000000000000n:0x80000000n;
      if((v & hi)!==0n) console.log('    ordinal', (v & 0xffffn).toString());
      else { const off=rvaToOff(Number(v & 0x7fffffffn)+2); console.log('    ', lib, cstr(off)); }
    }
    o+=20;
  }
}
