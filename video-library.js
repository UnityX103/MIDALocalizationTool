class LocalizationVideoLibrary {
 static missing = '视频缺失，需要重新导入';
 static storageKey = 'mida-localization-video-ranges-v1';
 static identity(record){
  return JSON.stringify([record.projectId,record.partName,record.mode==='video-only'?null:record.recordingId,record.videoSha256]);
 }
 static formatTime(ms){
  const seconds=Math.floor(ms/1000);
  const fraction=ms%1000;
  return Math.floor(seconds/60)+':'+String(seconds%60).padStart(2,'0')+(fraction?'.'+String(fraction).padStart(3,'0'):'');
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
  this.container=container;
  this.records=[];
  this.query=null;
  this.generation=0;
  this.filter.addEventListener('input',()=>this.render());
  window.addEventListener('storage',event=>{
   if(event.key===LocalizationVideoLibrary.storageKey||event.key===null)this.options.onChange();
  });
 }
 refresh(force=false){
  const {projectId,store}=this.options.context();
  const query=JSON.stringify([projectId,store.tutorial,store.spaceId]);
  if(!force&&query===this.query)return this.pending;
  this.query=query;
  this.pending=this.load(projectId,store,++this.generation);
  return this.pending;
 }
 async load(projectId,store,generation){
  this.container.hidden=Boolean(store.tutorial);
  if(store.tutorial){this.loading=false;this.records=[];this.projectId=null;this.render();return;}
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
   this.records=[...byIdentity.values()].sort((a,b)=>a.partName.localeCompare(b.partName,undefined,{numeric:true})
    ||(Date.parse(b.recordedAtUtc)||0)-(Date.parse(a.recordedAtUtc)||0)||a.recordingId.localeCompare(b.recordingId));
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
  return name+duration+date;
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
   fragment.append(button);
  }
  this.list.replaceChildren(fragment);
  this.updatePlaying();
 }
 updatePlaying(){
  const active=this.options.playing();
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
 range(projectId,partName){
  try{
   const range=LocalizationVideoLibrary.readRanges()[JSON.stringify([projectId,partName])];
   return range&&typeof range.video==='string'&&Number.isSafeInteger(range.startMs)&&range.startMs>=0
    &&Number.isSafeInteger(range.endMs)&&range.endMs>range.startMs?range:null;
  }catch(error){MidaDiagnostics.report(error);return null;}
 }
 findVideo(identity){return this.records.find(record=>LocalizationVideoLibrary.identity(record)===identity);}
 saveRange(projectId,partName,range){
  const key=JSON.stringify([projectId,partName]),data=LocalizationVideoLibrary.readRanges();
  if(range)data[key]=range;else delete data[key];
  localStorage.setItem(LocalizationVideoLibrary.storageKey,JSON.stringify(data));
  this.options.onChange();
 }
}
