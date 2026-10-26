'use strict';
const $=id=>document.getElementById(id), enc=encodeURIComponent;
const xml=s=>new DOMParser().parseFromString(s,'application/xml');
const val=(node,key)=>node.getElementsByTagName(key)[0]?.textContent||'';
const esc=s=>s.replace(/[<>&"']/g,c=>({'<':'&lt;','>':'&gt;','&':'&amp;','"':'&quot;',"'":'&apos;'}[c]));
let bucket='',prefix='',next='',controller=null;
const base=(b=bucket,k='')=>'/_ui/s3/'+enc(b)+(k?'/'+k.split('/').map(enc).join('/'):'');
async function api(path,options={},retry=false){
 for(let attempt=0;;attempt++){
  try{
   const r=await fetch(path,{...options,headers:{'X-Pocket-Request':'1',...options.headers}});
   if(!r.ok){const message=val(xml(await r.text()),'Message')||r.statusText;const e=new Error(`${r.status}: ${message}`);e.retry=r.status>=500;throw e;}
   return r;
  }catch(e){if(!retry||attempt>=4||e.name==='AbortError'||e.retry===false)throw e;
   if(e.retry===undefined&&!(e instanceof TypeError))throw e;
   $('status').textContent=`Connection interrupted; retry ${attempt+1}/4…`;
   await new Promise(r=>setTimeout(r,1000*2**attempt));
  }
 }
}
function fail(e){$('status').textContent=e.name==='AbortError'?'Paused. Reselect the same file to resume.':e.message;}
function link(text,hash){const a=document.createElement('a');a.textContent=text;a.href=hash;return a;}
function locationHash(b,p=''){return '#'+enc(b)+'/'+enc(p);}
async function browse(append=false){
 const [b='',p='']=location.hash.slice(1).split('/');bucket=decodeURIComponent(b);prefix=decodeURIComponent(p);
 $('prefix').value=prefix;$('uploadBox').hidden=!bucket;$('bucketForm').hidden=!!bucket;
 const nav=$('path');nav.replaceChildren(link('Buckets','#'));if(bucket){nav.append(' / ',link(bucket,locationHash(bucket)));let path='';for(const part of prefix.split('/').filter(Boolean)){path+=part+'/';nav.append(' / ',link(part,locationHash(bucket,path)));}}
 if(!append){$('list').replaceChildren();next='';}
 let path=base();if(bucket){const q=new URLSearchParams({'list-type':'2',delimiter:'/',prefix,'max-keys':'200'});if(next)q.set('continuation-token',next);path+='?'+q;}
 const doc=xml(await (await api(path)).text());next=val(doc,'NextContinuationToken');$('more').hidden=!next;
 if(!bucket){for(const node of doc.getElementsByTagName('Bucket'))row(val(node,'Name'),'',locationHash(val(node,'Name')));}
 else{
  for(const node of doc.getElementsByTagName('CommonPrefixes')){const k=val(node,'Prefix');row(k.slice(prefix.length),'',locationHash(bucket,k));}
  for(const node of doc.getElementsByTagName('Contents')){const k=val(node,'Key');row(k.slice(prefix.length)||k,val(node,'Size'),base(bucket,k),k);}
 }
}
function row(name,size,href,key){
 const tr=document.createElement('tr'),td=document.createElement('td'),a=link(name,href);td.append(a);tr.append(td);
 const bytes=document.createElement('td');bytes.className='size';bytes.textContent=size?Number(size).toLocaleString():'';tr.append(bytes);
 const actions=document.createElement('td');if(key!==undefined){a.download=key.split('/').pop();const button=document.createElement('button');button.textContent='Delete';button.onclick=async()=>{if(confirm(`Delete ${key}?`)){try{await api(base(bucket,key),{method:'DELETE'});await browse();}catch(e){fail(e);}}};actions.append(button);}tr.append(actions);$('list').append(tr);
}
$('bucketForm').onsubmit=async e=>{e.preventDefault();try{const b=$('bucketName').value;await api(base(b),{method:'PUT'});location.hash=locationHash(b);}catch(e){fail(e);}};
$('more').onclick=()=>browse(true).catch(fail);window.onhashchange=()=>browse().catch(fail);
// Sampled identity prevents common accidental resume mixups without hashing a huge file first.
async function identity(file){let h=2166136261;for(const start of [0,Math.max(0,Math.floor(file.size/2)-32768),Math.max(0,file.size-65536)]){for(const b of new Uint8Array(await file.slice(start,start+65536).arrayBuffer()))h=Math.imul(h^b,16777619);}return [file.name,file.size,file.lastModified,h>>>0].join(':');}
$('upload').onclick=async()=>{
 const files=Array.from($('files').files);if(!files.length)return;
 const b=bucket,folder=$('prefix').value;controller=new AbortController();const signal=controller.signal;
 $('upload').disabled=true;$('pause').disabled=false;let done=0;const total=files.reduce((n,f)=>n+f.size,0);$('progress').max=total||1;$('progress').value=0;
 try{for(const file of files){
  const key=folder+(folder&&!folder.endsWith('/')?'/':'')+file.name,path=base(b,key);
  const savedKey='pocket:'+JSON.stringify([b,key,await identity(file)]);let saved=JSON.parse(localStorage.getItem(savedKey)||'null');
  const partSize=Math.max(8*1024*1024,Math.ceil(file.size/10000));
  if(!file.size){await api(path,{method:'PUT',body:file,signal},true);continue;}
  if(!saved){const doc=xml(await(await api(path+'?uploads',{method:'POST',signal,headers:{'Content-Type':file.type||'application/octet-stream'}})).text());saved={id:val(doc,'UploadId'),b,key,partSize};localStorage.setItem(savedKey,JSON.stringify(saved));}
  if(saved.partSize!==partSize)throw new Error('Saved upload uses a different part size. Discard it before retrying.');
  const parts=new Map();let marker='';
  do{const q=new URLSearchParams({uploadId:saved.id});if(marker)q.set('part-number-marker',marker);
   const doc=xml(await(await api(path+'?'+q,{signal},true)).text());for(const p of doc.getElementsByTagName('Part')){parts.set(Number(val(p,'PartNumber')),val(p,'ETag'));done+=Number(val(p,'Size'));}marker=val(doc,'IsTruncated')==='true'?val(doc,'NextPartNumberMarker'):'';
  }while(marker);
  const count=Math.ceil(file.size/partSize);let current=1;
  const worker=async()=>{while(current<=count){const n=current++;if(parts.has(n))continue;signal.throwIfAborted();const chunk=file.slice((n-1)*partSize,n*partSize);
   const r=await api(path+'?'+new URLSearchParams({uploadId:saved.id,partNumber:String(n)}),{method:'PUT',body:chunk,signal},true);
   parts.set(n,r.headers.get('ETag'));done+=chunk.size;$('progress').value=done;$('status').textContent=`${file.name}: ${done.toLocaleString()} / ${total.toLocaleString()} bytes`;
  }};
  try{await Promise.all([worker(),worker(),worker()]);}catch(e){controller.abort();throw e;}
  const body='<CompleteMultipartUpload>'+Array.from(parts).sort((a,b)=>a[0]-b[0]).map(([n,t])=>`<Part><PartNumber>${n}</PartNumber><ETag>${esc(t)}</ETag></Part>`).join('')+'</CompleteMultipartUpload>';
  const result=xml(await(await api(path+'?'+new URLSearchParams({uploadId:saved.id}),{method:'POST',body,signal})).text());if(result.getElementsByTagName('Error').length)throw new Error(val(result,'Message'));
  localStorage.removeItem(savedKey);
 }$('progress').value=total||1;$('status').textContent='Upload complete.';await browse();
 }catch(e){fail(e);}finally{$('upload').disabled=false;$('pause').disabled=true;controller=null;}
};
$('pause').onclick=()=>controller?.abort();
$('discard').onclick=async()=>{if(controller||!confirm('Discard unfinished uploads in this bucket? Uploaded parts will be deleted.'))return;try{for(const k of Object.keys(localStorage)){if(!k.startsWith('pocket:'))continue;const s=JSON.parse(localStorage.getItem(k));if(s.b!==bucket)continue;try{await api(base(s.b,s.key)+'?'+new URLSearchParams({uploadId:s.id}),{method:'DELETE'});}catch(e){if(!e.message.startsWith('404:'))throw e;}localStorage.removeItem(k);}$('status').textContent='Saved uploads discarded.';}catch(e){fail(e);}};
browse().catch(fail);
