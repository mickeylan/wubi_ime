import fs from 'node:fs';
import path from 'node:path';
function guidLE(g){ const h=g.replace(/[{}]/g,'').split('-'); const b=Buffer.alloc(16); b.writeUInt32LE(parseInt(h[0],16),0); b.writeUInt16LE(parseInt(h[1],16),4); b.writeUInt16LE(parseInt(h[2],16),6); const t=h[3]+h[4]; for(let i=0;i<8;i++) b[8+i]=parseInt(t.slice(i*2,i*2+2),16); return b; }
const guids={
  'TIP_Pinyin':'{81d4e9c9-1d3b-41bc-9e6c-4b40bf79e35e}',
  'TIP_Wubi':'{6a498709-e00b-4c45-a018-8f9e4081ae40}',
  'ChsEM':'{96484065-846E-4C01-8D2A-44253F59B606}',
  'WubiDS':'{61B7F4E6-ECD0-4da8-AB2F-9517CDB4B8F1}',
  'PinyinDS_a':'{32314BC0-BE41-42EA-89B5-2CE53085E22D}',
  'PinyinDS_b':'{32314BC0-BE41-42EA-89B5-2CE53085E22E}',
  'ProxyDS':'{EC8F67F0-A2DE-4868-98E6-EAAD214BCDC6}',
  'AdvancedDS':'{5593941A-F61C-49C3-85F1-D00EBF0D4EB2}',
  'Roaming':'{38018C19-B0ED-489F-A9DC-96EBF886450B}',
  'IFEComp':'{E4288337-873B-11D1-BAA0-00AA00BBB8C0}',
  'TF_ThreadMgr':'{529A9E6B-6587-4F23-AB9E-9C7D683E3C50}',
  'ITfThreadMgr':'{AA80E7F1-2021-11D2-93E0-0060B067B86E}',
  'ITfDocumentMgr':'{AA80E7F0-2021-11D2-93E0-0060B067B86E}',
  'ITfContext':'{AA80E7FD-2021-11D2-93E0-0060B067B86E}',
  'ITfTextInputProcessor':'{AA80E7F7-2021-11D2-93E0-0060B067B86E}',
  'ITfKeyEventSink':'{AA80E7F5-2021-11D2-93E0-0060B067B86E}',
  'ITfThreadMgrEventSink':'{AA80E7F2-2021-11D2-93E0-0060B067B86E}',
  'IUnknown':'{00000000-0000-0000-C000-000000000046}',
  'IStream':'{0000000C-0000-0000-C000-000000000046}',
};
const pats=Object.entries(guids).map(([n,g])=>[n,guidLE(g)]);
const dirs=process.argv.slice(2);
for (const d of dirs) {
  for (const f of fs.readdirSync(d)) {
    const full=path.join(d,f);
    let st; try{ st=fs.statSync(full);}catch{continue;}
    if(!st.isFile()||!/\.(dll|exe)$/i.test(f)) continue;
    let b; try{ b=fs.readFileSync(full);}catch{continue;}
    const found=[];
    for(const [n,p] of pats){ if(b.includes(p)) found.push(n); }
    if(found.length) console.log(f,'=>',found.join(', '));
  }
}
