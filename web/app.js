'use strict';
const $=id=>document.getElementById(id), enc=encodeURIComponent;
const xml=s=>new DOMParser().parseFromString(s,'application/xml');
const val=(node,key)=>node.getElementsByTagName(key)[0]?.textContent||'';
const esc=s=>s.replace(/[<>&"']/g,c=>({'<':'&lt;','>':'&gt;','&':'&amp;','"':'&quot;',"'":'&apos;'}[c]));
let bucket='',prefix='',next='',controller=null,items=[],browseVersion=0,loading=false,listingError=false;
let selectedFiles=[],signedIn=false;
const base=(b=bucket,k='')=>'/_ui/s3/'+enc(b)+(k?'/'+k.split('/').map(enc).join('/'):'');
async function api(path,options={},retry=false){
 for(let attempt=0;;attempt++){
  try{
   const r=await fetch(path,{...options,headers:{'X-Pocket-Request':'1',...options.headers}});
   if(r.status===401){showLogin('Your session ended. Sign in to continue.');const error=new Error('Please sign in to continue.');error.retry=false;throw error;}
   if(!r.ok){const message=val(xml(await r.text()),'Message')||r.statusText;const e=new Error(`${r.status}: ${message}`);e.retry=r.status>=500;throw e;}
   return r;
  }catch(e){if(!retry||attempt>=4||e.name==='AbortError'||e.retry===false)throw e;
   if(e.retry===undefined&&!(e instanceof TypeError))throw e;
   setStatus(`Connection interrupted. Retrying (${attempt+1}/4)…`);
   options.signal?.throwIfAborted();
   await new Promise((resolve,reject)=>{
    const signal=options.signal;
    const abort=()=>{clearTimeout(timer);reject(signal.reason);};
    const timer=setTimeout(()=>{signal?.removeEventListener('abort',abort);resolve();},1000*2**attempt);
    signal?.addEventListener('abort',abort,{once:true});
   });
  }
 }
}
function setStatus(message,error=false){$('status').textContent=message;$('status').classList.toggle('error',error);}
function fail(e){setStatus(e.name==='AbortError'?'Paused. Reselect the same file to resume.':e.message,e.name!=='AbortError');}
function link(text,hash){const a=document.createElement('a');a.textContent=text;a.href=hash;return a;}
function icon(name){const svg=document.createElementNS('http://www.w3.org/2000/svg','svg');svg.setAttribute('aria-hidden','true');const use=document.createElementNS(svg.namespaceURI,'use');use.setAttribute('href','#i-'+name);svg.append(use);return svg;}
function locationHash(b,p=''){return '#'+enc(b)+'/'+enc(p);}
function formatSize(bytes){if(bytes===0)return '0 B';const units=['B','KB','MB','GB','TB'];const i=Math.min(4,Math.floor(Math.log(bytes)/Math.log(1024)));return `${Number((bytes/1024**i).toFixed(i?1:0))} ${units[i]}`;}
function formatDate(value){return value?new Date(value).toLocaleDateString(undefined,{month:'short',day:'numeric',year:'numeric'}):'—';}
function savedUploads(b=bucket){return Object.keys(localStorage).filter(k=>k.startsWith('pocket:')).flatMap(k=>{try{const s=JSON.parse(localStorage.getItem(k));return s?.b===b?[{storageKey:k,...s}]:[];}catch{return [];}});}
function updateResume(){const count=savedUploads().length;$('resumeNote').hidden=!count;$('resumeText').textContent=`${count} unfinished upload${count===1?'':'s'} in this bucket. Reselect the original files, set the same destination folder, and choose Upload to resume.`;}
function updateSelection(){
 const count=selectedFiles.length;
 $('selectionTitle').textContent=count===1?selectedFiles[0].name:count?`${count} files ready to upload`:'Drop your files here';
 $('selectionDetail').textContent=count?`${formatSize(selectedFiles.reduce((sum,f)=>sum+f.size,0))} selected · Upload when you’re ready`:'or choose files from your device';
 $('chooseFiles').textContent=count?'Change files':'Choose files';$('upload').disabled=!!controller||!count;
}
function updateView(){
 $('uploadBox').hidden=!bucket;$('newBucket').hidden=!!bucket;
 $('pageTitle').textContent=bucket?(prefix?prefix.split('/').filter(Boolean).pop()||bucket:bucket):'All buckets';
 $('pageDescription').textContent=bucket?'Browse, upload, and manage files.':'Browse and manage your storage buckets.';
 document.title=`${prefix||bucket||'Your files'} · Rill`;
 $('listTitle').textContent=bucket?'Files & folders':'Your buckets';$('sizeHeading').textContent=bucket?'Size':'Type';$('dateHeading').textContent=bucket?'Modified':'Created';
 $('search').placeholder=bucket?'Find in this folder…':'Find a bucket…';$('footerHint').textContent=bucket?'Click a file name to download':'Open a bucket to see its files';
 $('sort').querySelector('[value="size"]').disabled=!bucket;
 const nav=$('path');nav.replaceChildren(link('All buckets','#'));
 const addCrumb=(name,href)=>{const separator=document.createElement('span');separator.className='separator';separator.textContent='/';separator.setAttribute('aria-hidden','true');nav.append(separator,link(name,href));};
 if(bucket){addCrumb(bucket,locationHash(bucket));let path='';const parts=prefix.split('/');parts.forEach((part,i)=>{if(i===parts.length-1&&!part)return;path+=part+'/';addCrumb(part||'(empty folder name)',locationHash(bucket,path));});}
 nav.lastElementChild.setAttribute('aria-current','page');updateResume();
}
async function browse(append=false){
 if(!signedIn)return;
 const version=++browseVersion;
 let b,p;try{[b='',p='']=location.hash.slice(1).split('/');b=decodeURIComponent(b);p=decodeURIComponent(p);}catch{setStatus('This folder address is invalid. Open All buckets to start again.',true);return;}
 const changed=b!==bucket||p!==prefix;bucket=b;prefix=p;
 if(changed){$('prefix').value=prefix;$('search').value='';if(!controller){selectedFiles=[];$('files').value='';updateSelection();$('transfer').hidden=true;setStatus('');}}
 updateView();
 if(!append){items=[];next='';}
 loading=true;listingError=false;$('refresh').disabled=true;render();
 let path=base();if(bucket){const q=new URLSearchParams({'list-type':'2',delimiter:'/',prefix,'max-keys':'200'});if(next)q.set('continuation-token',next);path+='?'+q;}
 try{
  const doc=xml(await (await api(path)).text());if(version!==browseVersion)return;
  next=val(doc,'NextContinuationToken');
  if(!bucket){for(const node of doc.getElementsByTagName('Bucket'))items.push({name:val(node,'Name'),kind:'bucket',date:val(node,'CreationDate'),href:locationHash(val(node,'Name'))});}
  else{
   for(const node of doc.getElementsByTagName('CommonPrefixes')){const k=val(node,'Prefix');items.push({name:k.slice(prefix.length),kind:'folder',href:locationHash(bucket,k)});}
   for(const node of doc.getElementsByTagName('Contents')){const k=val(node,'Key');items.push({name:k.slice(prefix.length)||k,kind:'file',size:Number(val(node,'Size')),date:val(node,'LastModified'),href:base(bucket,k),key:k,b:bucket});}
  }
 }catch(e){if(version!==browseVersion)return;listingError=true;fail(e);}
 finally{if(version===browseVersion){loading=false;$('refresh').disabled=false;render();}}
}
function render(){
 const query=$('search').value.trim().toLocaleLowerCase(),sort=$('sort').value;
 const visible=items.filter(item=>item.name.toLocaleLowerCase().includes(query));
 visible.sort((a,b)=>{
  if(a.kind!==b.kind)return a.kind==='folder'?-1:b.kind==='folder'?1:0;
  if(sort==='newest')return (Date.parse(b.date)||0)-(Date.parse(a.date)||0)||a.name.localeCompare(b.name);
  if(sort==='size')return (b.size||0)-(a.size||0)||a.name.localeCompare(b.name);
  return a.name.localeCompare(b.name)*(sort==='name-desc'?-1:1);
 });
 $('list').replaceChildren();for(const item of visible)row(item);
 $('itemCount').textContent=items.length+(next?'+':'');$('fileTable').hidden=!visible.length;$('empty').hidden=!!visible.length;
 $('more').hidden=!next;$('more').disabled=loading;
 $('listSummary').textContent=loading?'Loading…':listingError?'Could not load this view':query?`${visible.length} matching of ${items.length} loaded`:`${items.length} ${bucket?'item':'bucket'}${items.length===1?'':'s'}${next?' loaded · more available':''}`;
 if(!visible.length){
  $('emptyTitle').textContent=loading?'Getting things ready…':listingError?'Something didn’t load.':query?'No matches here.':bucket?'Room for something good.':'A fresh start.';
  $('emptyDescription').textContent=loading?'Your files will be here in a moment.':listingError?'Try refreshing to load your files again.':query?`Try a different name${next?', or load more items to keep searching':''}.`:bucket?'Choose a few files or drop them above to get started.':'Create your first bucket to give your files a home.';
  $('emptyAction').hidden=loading;$('emptyAction').textContent=listingError?'Try again':query?'Clear search':bucket?'Choose files':'Create a bucket';
 }
}
function row(item){
 const {name,size,href,key,kind,date}=item;
 const tr=document.createElement('tr'),td=document.createElement('td'),a=link(name,href);td.className='name-cell';a.className='file-link';
 const badge=document.createElement('span');badge.className='file-icon '+kind;if(kind==='file')badge.classList.add(/\.(png|jpe?g|gif|webp|svg)$/i.test(name)?'image':'document');badge.append(icon(kind==='file'?'file':kind));a.prepend(badge);td.append(a);tr.append(td);
 const bytes=document.createElement('td');bytes.className='size';bytes.textContent=kind==='file'?formatSize(size):kind==='bucket'?'Bucket':'—';if(kind==='file')bytes.title=`${size.toLocaleString()} bytes`;tr.append(bytes);
 const modified=document.createElement('td');modified.className='modified';modified.textContent=formatDate(date);if(date)modified.title=new Date(date).toLocaleString();tr.append(modified);
 const actions=document.createElement('td');actions.className='row-actions';
 if(kind==='file'){
  a.download=key.split('/').pop();const download=link('',href);download.className='download-link';download.download=a.download;download.setAttribute('aria-label',`Download ${name}`);download.title='Download';download.append(icon('download'));
  const button=document.createElement('button');button.className='quiet danger';button.textContent='Delete';button.title=`Delete ${name}`;
  button.onclick=async()=>{if(confirm(`Delete “${key}”? This cannot be undone.`)){button.disabled=true;try{await api(base(item.b,key),{method:'DELETE'});setStatus(`Deleted “${name}”.`);await browse();}catch(e){fail(e);button.disabled=false;}}};actions.append(download,button);
 }else{const open=link('Open →',href);open.setAttribute('aria-label',`Open ${kind} ${name}`);actions.append(open);}
 tr.append(actions);$('list').append(tr);
}
function openBucketDialog(){$('bucketForm').reset();$('bucketError').textContent='';$('bucketDialog').showModal();$('bucketName').focus();}
$('newBucket').onclick=openBucketDialog;$('cancelBucket').onclick=()=>$('bucketDialog').close();
$('bucketForm').onsubmit=async e=>{e.preventDefault();$('createBucket').disabled=true;$('bucketError').textContent='';try{const b=$('bucketName').value;await api(base(b),{method:'PUT'});$('bucketDialog').close();location.hash=locationHash(b);}catch(e){$('bucketError').textContent=e.message;}finally{$('createBucket').disabled=false;}};
$('more').onclick=()=>browse(true);$('refresh').onclick=()=>{setStatus('');browse();};window.onhashchange=()=>browse();
$('search').oninput=render;$('sort').onchange=render;
$('emptyAction').onclick=()=>{if(listingError){setStatus('');browse();}else if($('search').value){$('search').value='';render();$('search').focus();}else if(bucket){$('files').click();}else openBucketDialog();};
document.querySelector('.skip').onclick=e=>{e.preventDefault();$('main').focus();};
$('chooseFiles').onclick=()=>$('files').click();$('files').onchange=()=>{selectedFiles=Array.from($('files').files);updateSelection();};
let dragDepth=0;
$('dropzone').ondragenter=e=>{e.preventDefault();if(!controller){dragDepth++;$('dropzone').classList.add('dragging');}};
$('dropzone').ondragover=e=>{e.preventDefault();e.dataTransfer.dropEffect=controller?'none':'copy';};
$('dropzone').ondragleave=()=>{if(--dragDepth<=0)$('dropzone').classList.remove('dragging');};
$('dropzone').ondrop=e=>{e.preventDefault();dragDepth=0;$('dropzone').classList.remove('dragging');if(controller)return;const entries=Array.from(e.dataTransfer.items);if(entries.some(i=>i.webkitGetAsEntry?.()?.isDirectory)){setStatus('Choose files inside the folder to upload them. You can set a destination folder below.',true);return;}selectedFiles=Array.from(e.dataTransfer.files);updateSelection();};
// Keep accidental drops outside the upload area from navigating away from Rill.
window.addEventListener('dragover',e=>{if(e.dataTransfer.types.includes('Files'))e.preventDefault();});
window.addEventListener('drop',e=>{if(e.dataTransfer.types.includes('Files'))e.preventDefault();});
window.addEventListener('beforeunload',e=>{if(controller){e.preventDefault();e.returnValue='';}});
// Sampled identity prevents common accidental resume mixups without hashing a huge file first.
async function identity(file){let h=2166136261;for(const start of [0,Math.max(0,Math.floor(file.size/2)-32768),Math.max(0,file.size-65536)]){for(const b of new Uint8Array(await file.slice(start,start+65536).arrayBuffer()))h=Math.imul(h^b,16777619);}return [file.name,file.size,file.lastModified,h>>>0].join(':');}
$('upload').onclick=async()=>{
 const files=[...selectedFiles];if(!files.length||controller)return;
 const b=bucket,startPrefix=prefix,folder=$('prefix').value;controller=new AbortController();const signal=controller.signal;
 $('chooseFiles').disabled=true;$('files').disabled=true;$('prefix').disabled=true;$('discard').disabled=true;$('transfer').hidden=false;setStatus('');
 $('upload').disabled=true;$('pause').disabled=false;let done=0;const total=files.reduce((n,f)=>n+f.size,0);$('progress').max=total||1;$('progress').value=0;
 const report=()=>{$('progress').value=done;$('transferAmount').textContent=`${formatSize(done)} / ${formatSize(total)} · ${total?Math.round(done/total*100):0}%`;};
 report();
 try{for(const file of files){
  signal.throwIfAborted();$('transferTitle').textContent=`Uploading ${file.name} to ${b}`;
  const key=folder+(folder&&!folder.endsWith('/')?'/':'')+file.name,path=base(b,key);
  const savedKey='pocket:'+JSON.stringify([b,key,await identity(file)]);let saved=JSON.parse(localStorage.getItem(savedKey)||'null');
  const partSize=Math.max(8*1024*1024,Math.ceil(file.size/10000));
  if(!file.size){await api(path,{method:'PUT',body:file,signal},true);continue;}
  if(!saved){const doc=xml(await(await api(path+'?uploads',{method:'POST',signal,headers:{'Content-Type':file.type||'application/octet-stream'}})).text());saved={id:val(doc,'UploadId'),b,key,partSize};localStorage.setItem(savedKey,JSON.stringify(saved));}
  if(saved.partSize!==partSize)throw new Error('Saved upload uses a different part size. Discard it before retrying.');
  const parts=new Map();let marker='';
  do{const q=new URLSearchParams({uploadId:saved.id});if(marker)q.set('part-number-marker',marker);
   const doc=xml(await(await api(path+'?'+q,{signal},true)).text());for(const p of doc.getElementsByTagName('Part')){parts.set(Number(val(p,'PartNumber')),val(p,'ETag'));done+=Number(val(p,'Size'));report();}marker=val(doc,'IsTruncated')==='true'?val(doc,'NextPartNumberMarker'):'';
  }while(marker);
  const count=Math.ceil(file.size/partSize);let current=1;
  const worker=async()=>{while(current<=count){const n=current++;if(parts.has(n))continue;signal.throwIfAborted();const chunk=file.slice((n-1)*partSize,n*partSize);
   const r=await api(path+'?'+new URLSearchParams({uploadId:saved.id,partNumber:String(n)}),{method:'PUT',body:chunk,signal},true);
   parts.set(n,r.headers.get('ETag'));done+=chunk.size;report();
  }};
  const workers=[worker(),worker(),worker()];
  try{await Promise.all(workers);}catch(e){controller.abort();await Promise.allSettled(workers);throw e;}
  const body='<CompleteMultipartUpload>'+Array.from(parts).sort((a,b)=>a[0]-b[0]).map(([n,t])=>`<Part><PartNumber>${n}</PartNumber><ETag>${esc(t)}</ETag></Part>`).join('')+'</CompleteMultipartUpload>';
  const result=xml(await(await api(path+'?'+new URLSearchParams({uploadId:saved.id}),{method:'POST',body,signal})).text());if(result.getElementsByTagName('Error').length)throw new Error(val(result,'Message'));
  localStorage.removeItem(savedKey);
 }$('progress').value=total||1;$('transferTitle').textContent='All files uploaded';$('transferAmount').textContent=`${formatSize(total)} · 100%`;setStatus('Upload complete.');selectedFiles=[];$('files').value='';await browse();
 }catch(e){$('transferTitle').textContent=e.name==='AbortError'?'Upload paused':'Upload interrupted';fail(e);}finally{$('pause').disabled=true;controller=null;if(b!==bucket||startPrefix!==prefix){selectedFiles=[];$('files').value='';$('prefix').value=prefix;}else{$('prefix').value=folder;}$('chooseFiles').disabled=false;$('files').disabled=false;$('prefix').disabled=false;$('discard').disabled=false;updateSelection();updateResume();}
};
$('pause').onclick=()=>controller?.abort();
$('discard').onclick=async()=>{if(controller||!confirm('Discard unfinished uploads in this bucket? Uploaded parts will be deleted.'))return;$('discard').disabled=true;try{for(const s of savedUploads()){try{await api(base(s.b,s.key)+'?'+new URLSearchParams({uploadId:s.id}),{method:'DELETE'});}catch(e){if(!e.message.startsWith('404:'))throw e;}localStorage.removeItem(s.storageKey);}setStatus('Saved uploads discarded.');}catch(e){fail(e);}finally{$('discard').disabled=false;updateResume();}};

function showLogin(message=''){
 signedIn=false;++browseVersion;controller?.abort();
 $('bucketDialog').close();$('workspace').hidden=true;document.querySelector('.skip').hidden=true;
 $('loginScreen').hidden=false;$('loginError').textContent=message;$('secretKey').value='';
 $('signIn').disabled=false;$('signIn').textContent='Sign in';
 items=[];$('list').replaceChildren();$('accessKey').focus();
}
function openWorkspace(){
 signedIn=true;$('loginScreen').hidden=true;$('workspace').hidden=false;document.querySelector('.skip').hidden=false;
 $('loginForm').reset();$('secretKey').type='password';$('showSecret').textContent='Show';$('showSecret').setAttribute('aria-pressed','false');$('showSecret').setAttribute('aria-label','Show secret key');
 setStatus('');$('main').focus();browse();
}
$('showSecret').onclick=()=>{
 const show=$('secretKey').type==='password';$('secretKey').type=show?'text':'password';
 $('showSecret').textContent=show?'Hide':'Show';$('showSecret').setAttribute('aria-label',show?'Hide secret key':'Show secret key');$('showSecret').setAttribute('aria-pressed',String(show));
};
$('loginForm').onsubmit=async e=>{
 e.preventDefault();$('signIn').disabled=true;$('signIn').textContent='Signing in…';$('loginError').textContent='';
 try{
  const r=await fetch('/_ui/login',{method:'POST',headers:{'Content-Type':'application/json','X-Pocket-Request':'1'},body:JSON.stringify({access:$('accessKey').value,secret:$('secretKey').value})});
  if(!r.ok){$('loginError').textContent=r.status===401?'The access key or secret is incorrect.':r.status===503?'Rill is busy. Please try again.':'Could not sign in. Please try again.';$('secretKey').focus();return;}
  // Check that the browser accepted the cookie before displaying private content.
  const session=await fetch('/_ui/session');
  if(!session.ok){$('loginError').textContent='Could not start a session. Check that cookies are enabled and use HTTPS if required by your server.';return;}
  openWorkspace();
 }catch{$('loginError').textContent='Could not reach Rill. Check your connection and try again.';}
 finally{$('signIn').disabled=false;$('signIn').textContent='Sign in';}
};
$('signOut').onclick=async()=>{
 $('signOut').disabled=true;controller?.abort();
 try{const r=await fetch('/_ui/logout',{method:'POST',headers:{'X-Pocket-Request':'1'}});if(!r.ok)throw new Error('Could not sign out. Please try again.');showLogin();}
 catch(e){setStatus(e.message,true);}finally{$('signOut').disabled=false;}
};
async function checkSession(){
 try{const r=await fetch('/_ui/session');if(r.ok){if(!signedIn)openWorkspace();}else if(r.status===401)showLogin(signedIn?'Your session ended. Sign in to continue.':'');else throw new Error();}
 catch{if(!signedIn)showLogin('Could not reach Rill. You can try signing in again.');}
}
window.addEventListener('pageshow',e=>{if(e.persisted)checkSession();});
document.addEventListener('visibilitychange',()=>{if(!document.hidden&&signedIn)checkSession();});
checkSession();
