class LocalizationVideoLibrary {
 static missing = '视频缺失，需要重新导入';
 static storageKey = 'mida-localization-video-ranges-v1';
 static identity(record){
  return JSON.stringify([record.projectId,record.partName,record.mode==='video-only'?null:record.recordingId,record.videoSha256]);
 }
 static link(identity){
  return 'mida-video:'+encodeURIComponent(identity);
 }
 static readLink(link,projectId){
  if(typeof link!=='string'||link.length>4096||!link.startsWith('mida-video:'))throw new Error('请粘贴视频库复制的视频链接。');
  let fields;
  try{fields=JSON.parse(decodeURIComponent(link.slice('mida-video:'.length)));}
  catch{throw new Error('视频链接格式无效。');}
  if(!Array.isArray(fields)||fields.length!==4||typeof fields[0]!=='string'||!fields[0]||
   projectId&&fields[0]!==projectId||typeof fields[1]!=='string'||!fields[1].trim()||
   fields[1].length>=221||/[\\/:*?"<>|%\p{Cc}]|[. ]$/u.test(fields[1])||
   (fields[2]===null?!/^MiniGame\.[0-9a-f]{32}$/.test(fields[1]):
    typeof fields[2]!=='string'||!(/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/).test(fields[2]))||
   typeof fields[3]!=='string'||!(/^[0-9a-f]{64}$/).test(fields[3]))throw new Error('视频链接无效或不属于当前项目。');
  return JSON.stringify(fields);
 }
 static readReferences(task,projectId){
  if(!Object.hasOwn(task,'videoReferences'))return [];
  const refs=task.videoReferences,known=new Set();
  if(!LocalizationWorkspaceStore.isGlobalTask(task)||!Array.isArray(refs)||refs.length>100)
   throw new Error('只有全局表可以携带视频关联，且每张表最多 100 个。');
  return refs.map(ref=>{
   if(!ref||typeof ref!=='object'||Object.keys(ref).some(key=>!['link','startMs','endMs'].includes(key)))
    throw new Error('全局视频关联格式无效。');
   const {startMs,endMs}=ref,video=this.readLink(ref.link,projectId);
   if((Object.hasOwn(ref,'startMs')||Object.hasOwn(ref,'endMs'))&&!this.validTimes(startMs,endMs))
    throw new Error('全局视频关联的起止时间无效。');
   const key=JSON.stringify([video,startMs,endMs]);
   if(known.has(key))throw new Error('全局表有重复的视频关联。');
   known.add(key);
   return {video,startMs,endMs};
  });
 }
 static validTimes(startMs,endMs){
  return Number.isSafeInteger(startMs)&&startMs>=0&&Number.isSafeInteger(endMs)&&endMs>startMs;
 }
 static formatTime(ms){
  const seconds=Math.floor(ms/1000);
  const fraction=ms%1000;
  return Math.floor(seconds/60)+':'+String(seconds%60).padStart(2,'0')+(fraction?'.'+String(fraction).padStart(3,'0'):'');
 }
 static partOrder(name){
  const match=/^C([0-9]+)[_-]P([0-9]+)/i.exec(name);
  const numbers=match?.slice(1).map(Number);
  return numbers?.every(Number.isSafeInteger)?numbers:[Infinity,Infinity];
 }
 // 只读对照当前语言的片段和章级对白。独立录像、小游戏和没有对应文本的录像不推断版本。
 static recordingContext(record,tasks){
  if(!record||record.mode==='video-only')return null;
  const part=tasks.find(task=>task.partName===record.partName&&task.unitKind==='part');
  if(!part)return null;
  if((record.sourceHash&&part.sourceHash!==record.sourceHash)||
     (record.chapterName&&part.chapterName&&part.chapterName!==record.chapterName))return {changed:true};
  const chapter=record.chapterName&&tasks.find(task=>task.unitKind==='chapter'&&task.partName===record.chapterName);
  const names=new Set(part.entries.map(entry=>entry.dialoguePackage));
  if(chapter)for(const entry of chapter.entries)names.add(entry.dialoguePackage);
  return {names};
 }
 static historicalMap(map,tasks){
  const scope=this.recordingContext(map,tasks);
  if(!scope)return false;
  return scope.changed||Boolean(Array.isArray(map.packageNames)&&
   (scope.names.size!==map.packageNames.length||map.packageNames.some(name=>!scope.names.has(name))));
 }
 static async historicalRecord(record,tasks){
  const scope=this.recordingContext(record,tasks);
  if(!scope)return false;
  if(scope.changed)return true;
  if(!record.catalogHash||!globalThis.crypto?.subtle)return false;
  // 与 Unity 及 ZIP 校验端使用相同的 UTF-8 字节序，不需要把整份事件表载入列表。
  const encoder=new TextEncoder();
  const sorted=[...scope.names].map(name=>[name,encoder.encode(name)]).sort(([,a],[,b])=>{
   for(let i=0;i<Math.min(a.length,b.length);i++)if(a[i]!==b[i])return a[i]-b[i];
   return a.length-b.length;
  }).map(([name])=>name);
  const digest=await crypto.subtle.digest('SHA-256',encoder.encode(JSON.stringify(sorted)));
  return [...new Uint8Array(digest)].map(byte=>byte.toString(16).padStart(2,'0')).join('')!==record.catalogHash;
 }
 static parseTime(value){
  const segments=value.trim().split(':');
  if(segments.length>2||!/^\d+(?:\.\d{1,3})?$/.test(segments.at(-1)))return NaN;
  if(segments.length===2&&(!/^\d+$/.test(segments[0])||Number(segments[1])>=60))return NaN;
  const ms=Math.round((Number(segments.at(-1))+(segments.length===2?60*Number(segments[0]):0))*1000);
  return Number.isSafeInteger(ms)?ms:NaN;
 }
 constructor(container,options){
  this.options=options;
  this.filter=container.querySelector('input');
  this.list=container.querySelector('[data-video-list]');
  this.status=container.querySelector('[data-video-status]');
  this.records=[];
  this.query=null;
  this.generation=0;
  this.filter.addEventListener('input',()=>this.render());
  window.addEventListener('storage',event=>{
   if(event.key===LocalizationVideoLibrary.storageKey||event.key===null)this.options.onChange();
  });
 }
 refresh(force=false){
  const {projectId,store,packageId,tasks=[]}=this.options.context();
  const query=JSON.stringify([projectId,store.tutorial,store.spaceId,packageId,tasks.length]);
  if(!force&&query===this.query)return this.pending;
  this.query=query;
  this.pending=this.load(projectId,store,++this.generation,tasks);
  return this.pending;
 }
 async load(projectId,store,generation,tasks){
  if(store.tutorial){this.loading=false;this.error='';this.records=[];this.projectId=null;this.render();return;}
  this.loading=true;this.error='';
  if(projectId!==this.projectId){this.records=[];this.projectId=projectId;}
  this.render();
  try{
   const records=await store.listVideos(projectId);
   if(generation!==this.generation)return;
   const byIdentity=new Map();
   for(const record of records){
    const key=LocalizationVideoLibrary.identity(record),previous=byIdentity.get(key);
    if(!previous||(!previous.shared&&(record.shared||record.spaceId===store.spaceId)))byIdentity.set(key,record);
   }
   const recordsToShow=[...byIdentity.values()];
   await Promise.all(recordsToShow.map(async record=>{
    record.historical=await LocalizationVideoLibrary.historicalRecord(record,tasks);
   }));
   if(generation!==this.generation)return;
   this.records=recordsToShow.map(record=>({record,order:LocalizationVideoLibrary.partOrder(record.partName)}))
    .sort(({record:a,order:[ac,ap]},{record:b,order:[bc,bp]})=>(ac-bc)||(ap-bp)
     ||a.partName.localeCompare(b.partName,undefined,{numeric:true})
     ||(Date.parse(b.recordedAtUtc)||0)-(Date.parse(a.recordedAtUtc)||0)||a.recordingId.localeCompare(b.recordingId))
    .map(item=>item.record);
  }catch(error){
   if(generation!==this.generation)return;
   this.error='视频库读取失败：'+String(error?.message||error);
   this.query=null;
  }finally{
   if(generation===this.generation){this.loading=false;this.render();this.options.onChange();}
  }
 }
 label(record){
  const name=this.options.label(record);
  const duration=Number.isSafeInteger(record.durationMs)?' · '+LocalizationVideoLibrary.formatTime(record.durationMs):'';
  const recorded=Date.parse(record.recordedAtUtc);
  const date=' · '+(Number.isFinite(recorded)?new Date(recorded).toLocaleString():record.recordingId.slice(0,8));
  return (record.historical?'历史参考 · ':'')+name+duration+date;
 }
 render(){
  const search=this.filter.value.trim().toLocaleLowerCase();
  const visible=this.records.filter(record=>!search||this.label(record).toLocaleLowerCase().includes(search));
  this.status.textContent=this.error||(this.loading?'正在读取视频库…'
   :!this.records.length?'导入独立视频 ZIP 或含视频的旧包后，即可在这里查看。'
   :!visible.length?'没有匹配的视频。':'');
  this.status.hidden=!this.status.textContent;
  const fragment=document.createDocumentFragment();
  for(const record of visible){
   const button=document.createElement('button');
   button.type='button';button.textContent=this.label(record);button.title=record.partName+' · '+record.recordingId;
   button.dataset.videoIdentity=LocalizationVideoLibrary.identity(record);
   button.addEventListener('click',()=>this.options.play(record));
   button.addEventListener('contextmenu',event=>{
    event.preventDefault();
    this.options.showMenu(event,record,button);
   });
   fragment.append(button);
  }
  this.list.replaceChildren(fragment);
  this.updatePlaying();
 }
 updatePlaying(){
  const record=this.options.playing();
  const active=record?LocalizationVideoLibrary.identity(record):'';
  for(const button of this.list.children)button.setAttribute('aria-pressed',String(active===button.dataset.videoIdentity));
 }
 referencesFor(task,partName){
  if(!task)return [];
  const chapter=task.unitKind==='chapter';
  const matches=record=>chapter?record.chapterMapped&&record.chapterName===task.partName:
   record.partName===partName&&(task.sourceKind==='unity-minigame')===(record.mode==='video-only');
  const byPart=new Map();
  for(const record of this.records){
   if(!matches(record))continue;
   const current=byPart.get(record.partName);
   if(!current||record.shared&&!current.shared)byPart.set(record.partName,record);
  }
  return [...byPart.values()].map(libraryRecord=>({partName:libraryRecord.partName,reference:{
   mediaId:libraryRecord.mediaId,recordingId:libraryRecord.recordingId,mode:libraryRecord.mode,libraryRecord
  }}));
 }
 static readRanges(){
  const data=JSON.parse(localStorage.getItem(this.storageKey)||'{}');
  if(!data||typeof data!=='object'||Array.isArray(data))throw new Error('本机视频标注格式无效');
  return data;
 }
 ranges(projectId,partName){
  try{
   const saved=LocalizationVideoLibrary.readRanges()[JSON.stringify([projectId,partName])];
   const ranges=Array.isArray(saved)?saved:saved?[saved]:[];
   return ranges.slice(0,100).flatMap(range=>{
    if(!range||typeof range.video!=='string'||
     !(range.startMs===undefined&&range.endMs===undefined||LocalizationVideoLibrary.validTimes(range.startMs,range.endMs)))return [];
    try{return [{...range,video:LocalizationVideoLibrary.readLink(LocalizationVideoLibrary.link(range.video),projectId)}];}
    catch{return [];}
   });
  }catch(error){MidaDiagnostics.report(error);return [];}
 }
 findVideo(identity){return this.records.find(record=>LocalizationVideoLibrary.identity(record)===identity);}
 saveRanges(projectId,partName,ranges){
  const key=JSON.stringify([projectId,partName]),data=LocalizationVideoLibrary.readRanges();
  if(ranges.length)data[key]=ranges;else delete data[key];
  localStorage.setItem(LocalizationVideoLibrary.storageKey,JSON.stringify(data));
  this.options.onChange();
 }
}
