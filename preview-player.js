class LocalizationPreviewPlayer {
 constructor(panel,options){
  this.panel=panel;this.options=options;this.video=panel.querySelector('video');this.body=panel.querySelector('.preview-body');this.message=panel.querySelector('[data-preview-message]');this.title=panel.querySelector('[data-preview-title]');
  this.targetSelect=document.createElement('select');this.targetSelect.setAttribute('aria-label','片段与录制出现位置');this.targetSelect.hidden=true;panel.querySelector('.preview-header').append(this.targetSelect);
  this.targetSelect.addEventListener('change',()=>{const target=this.targets[Number(this.targetSelect.value)];if(this.targetSelect.value!==''&&target)this.selectTarget(target);});
  this.targetSelect.addEventListener('dblclick',()=>{const target=this.targets[Number(this.targetSelect.value)];if(this.targetSelect.value!==''&&target)this.selectTarget(target,{play:true});});
  this.targetList=document.createElement('div');this.targetList.className='preview-targets';this.targetList.setAttribute('aria-label','录制目标：单击定位，双击播放');this.targetList.hidden=true;this.body.before(this.targetList);
  this.state={expanded:false,positions:{}};this.generation=0;this.identity=null;this.reference=null;this.desiredTime=null;this.pendingLoad=null;this.loading=false;this.available=false;this.lastSavedSecond=-1;this.locatedEvent=null;this.sources=[];this.targets=[];this.libraryPlayback=null;
  this.video.addEventListener('loadedmetadata',()=>this.applyTime());
  this.video.addEventListener('play',()=>{
   const range=this.libraryPlayback?.range;
   if(range&&this.desiredTime===null&&(this.video.currentTime<range.startMs/1000||this.video.currentTime>=range.endMs/1000))
    this.video.currentTime=range.startMs/1000;
  });
  this.video.addEventListener('timeupdate',()=>{
   const range=this.libraryPlayback?.range;
   if(range&&this.video.currentTime>=range.endMs/1000){
    this.video.pause();
    if(this.video.currentTime>range.endMs/1000+.005)this.video.currentTime=range.endMs/1000;
   }
  });
  this.video.addEventListener('error',()=>{this.available=false;for(const source of this.sources)if(source.reference===this.reference)delete source.media;this.options.onAvailabilityChange?.();});
  this.video.addEventListener('timeupdate',()=>{if(this.reference&&Number.isFinite(this.video.currentTime)){this.state.positions[this.reference.mediaId]=this.video.currentTime;const second=Math.floor(this.video.currentTime);if(second!==this.lastSavedSecond){this.lastSavedSecond=second;this.options.onChange();}}});
  this.video.addEventListener('error',()=>{if(this.video.getAttribute('src')){this.available=false;this.setMessage(this.libraryPlayback?LocalizationVideoLibrary.missing:'预览视频不可用：文件可能已清理或格式不受支持。请重新导入带视频的 ZIP。');}});
  this.renderExpansion();
 }
 setMessage(text){this.message.textContent=text;this.message.hidden=!text;}
 snapshot(){return structuredClone({...this.state,expanded:false});}
 restore(value){this.state={expanded:false,positions:{}};if(value?.positions&&typeof value.positions==='object')for(const [key,time] of Object.entries(value.positions).slice(-100)){if(Number.isFinite(time)&&time>=0)this.state.positions[key]=time;}this.reset();this.renderExpansion();}
 expand(expanded){this.state.expanded=expanded;if(!expanded){this.video.pause();this.locatedEvent=null;}this.renderExpansion();this.options.onChange();}
 renderExpansion(){this.panel.hidden=!this.state.expanded;this.body.hidden=!this.state.expanded;}
 references(context){
  if(context.activeRecording){
   const libraryRecord=context.activeRecording;
   return [{partName:libraryRecord.partName,reference:{
    mediaId:libraryRecord.mediaId,recordingId:libraryRecord.recordingId,libraryRecord
   }}];
  }
  if(context.awaitingRecordingIndex||context.recordingIndexError)return [];
  const direct=context.task?.unitKind!=='chapter'
   ?(context.preview?[{partName:context.partName,reference:context.preview}]:[])
   :Object.entries(context.previews||{}).flatMap(([partName,reference])=>{
    const map=reference?.map;
    return map?.projectId===context.projectId&&map.chapterName===context.task.partName&&map.events.some(event=>event.sourceUnit===context.task.partName)
     ?[{partName,reference}]:[];
   });
  const media=new Set(direct.map(source=>source.reference.mediaId));
  return [...direct,...(context.library||[]).filter(source=>!media.has(source.reference.mediaId))];
 }
 packageTargets(packageName){
  const context=this.options.context();if(this.contextTask!==context.task)return [];
  return this.sources.flatMap(source=>source.media?(source.eventsByPackage.get(packageName)||[]).map(event=>({source,event})):[]);
 }
 canSeekPackage(packageName){return this.contextTask===this.options.context().task&&this.sources.some(source=>source.media&&source.eventsByPackage.has(packageName));}
 reset(){this.generation++;this.video.pause();this.video.removeAttribute('src');this.video.load();this.video.hidden=true;this.identity=null;this.reference=null;this.contextTask=null;this.libraryPlayback=null;this.sources=[];this.targets=[];this.targetSelect.replaceChildren();this.targetSelect.hidden=true;this.targetList.replaceChildren();this.targetList.hidden=true;this.desiredTime=null;this.pendingLoad=null;this.loading=false;this.available=false;this.locatedEvent=null;this.state.expanded=false;this.renderExpansion();this.setMessage('');this.options.onAvailabilityChange?.();}
 refresh(){
  const context=this.options.context(),sources=this.references(context),chapter=context.task?.unitKind==='chapter';
  const wholeVideo=sources.some(source=>source.reference.mode==='video-only');
  const identity=JSON.stringify([context.projectId,context.task?.partName,context.task?.language,context.task?.sourceHash,context.task?.unitKind,sources.map(source=>[source.partName,source.reference.recordingId,source.reference.mediaId,source.reference.mode])]);
  if(this.libraryPlayback&&this.contextTask===context.task&&this.libraryPlayback.project===context.projectId)return this.pendingLoad||Promise.resolve();
  if(identity===this.identity&&this.contextTask===context.task&&(this.sources.some(source=>source.media)||this.loading))return this.pendingLoad||Promise.resolve();
  const keepOpen=this.state.expanded;
  this.reset();this.identity=identity;this.contextTask=context.task;this.sources=sources;const generation=this.generation;
  if(keepOpen){this.state.expanded=true;this.renderExpansion();this.options.onAvailabilityChange?.();}
  for(const source of sources)source.eventsByPackage=new Map();
  this.title.textContent=wholeVideo?'小游戏预览 · '+this.options.taskLabel(context.task):(chapter?'章节预览 · ':'片段预览 · ')+(context.task?.partName||'未选择片段');this.video.hidden=true;
  if(!sources.length){
   this.setMessage(context.recordingIndexError?'无法核对共享录制，请重新打开视频库。':
    context.awaitingRecordingIndex?'正在读取本项目的共享录制…':
    chapter?'此章节没有明确来源的录制事件。':'此片段未附预览视频；导入带视频的 ZIP 后可按对话包定位。');
   return Promise.resolve();
  }
  this.setMessage('正在读取本机预览视频…');this.loading=true;
  this.pendingLoad=(async()=>{
   let next=0;
   const resolveNext=async()=>{
    while(next<sources.length&&generation===this.generation){
     const source=sources[next++];
     try{
      const media=await this.options.resolve(context.projectId,source.partName,source.reference);
      if(generation!==this.generation)return;
      if(!media||typeof media.url!=='string')continue;
      source.media=media;source.map=source.reference.map??media.map;
      for(const event of source.map?.events||[]){
       if(chapter?event.sourceUnit!==context.task.partName:event.sourceUnit?.trim()&&event.sourceUnit!==context.task.partName)continue;
       if(!source.eventsByPackage.has(event.packageName))source.eventsByPackage.set(event.packageName,[]);
       source.eventsByPackage.get(event.packageName).push(event);
      }
     }catch(error){this.options.onError?.(error);}
    }
   };
   await Promise.all(Array.from({length:Math.min(4,sources.length)},resolveNext));
   if(generation!==this.generation)return;
   this.loading=false;
   const resolvedParts=new Set();
   for(const source of sources){
    if(!source.media)continue;
    if(resolvedParts.has(source.partName))delete source.media;
    else resolvedParts.add(source.partName);
   }
   if(!sources.some(source=>source.media))this.setMessage('此版本的视频已清理或不可用。恢复旧备份不会恢复已删除的视频，请重新导入预览视频。');
   else if(!chapter)this.loadSource(sources.find(source=>source.media));
   else this.setMessage('');
   this.options.onAvailabilityChange?.();
  })();return this.pendingLoad;
 }
 loadSource(source){
  const task=this.options.context().task,reference=source.reference;if(!source.media||this.contextTask!==task||!this.sources.includes(source))return false;
  this.available=true;this.video.hidden=false;
  const wholeVideo=reference.mode==='video-only';
  this.stale=false;
  if(!wholeVideo&&source.map){
   const names=new Set(task.entries.map(entry=>entry.dialoguePackage)),catalog=new Set(source.map.packageNames||[]);
   this.stale=[...names].some(name=>!catalog.has(name))||(!source.map.chapterName&&task.unitKind!=='chapter'&&names.size!==catalog.size);
  }
  if(this.reference!==reference){
   this.video.pause();this.reference=reference;this.available=true;this.video.hidden=false;this.locatedEvent=null;this.video.src=source.media.url;this.lastSavedSecond=-1;
   this.desiredTime=this.state.positions[reference.mediaId]||0;
  }
  this.title.textContent=wholeVideo?'小游戏预览 · '+this.options.taskLabel(task):'片段预览 · '+source.partName+(task.unitKind==='chapter'?' · 章节 '+task.partName:'');
  this.setMessage(this.stale?'录制版本已落后，旧画面仅供参考，请在 Unity 更新录制。':'');this.applyTime();return true;
 }
 toggleWholeVideo(){
  if(!this.references(this.options.context()).some(source=>source.reference.mode==='video-only'))return;
  if(this.libraryPlayback)this.reset();
  const expanded=!this.state.expanded;
  if(expanded)this.refresh();
  this.expand(expanded);
 }
 async seekPackage(packageName,{play=false}={}){
  if(this.libraryPlayback)this.reset();
  const pending=this.refresh();const generation=this.generation;await pending;if(generation!==this.generation)return;
  const targets=this.packageTargets(packageName);if(!targets.length)return;
  this.expand(true);
  this.targets=targets;this.targetSelect.replaceChildren();this.targetSelect.hidden=true;this.targetList.replaceChildren();this.targetList.hidden=true;
  if(this.options.context().task.unitKind==='chapter'&&targets.length>1){
   this.video.pause();this.locatedEvent=null;this.desiredTime=null;this.video.hidden=true;
   this.title.textContent='章节预览 · '+this.options.context().task.partName+' · '+packageName;
   const placeholder=document.createElement('option');placeholder.value='';placeholder.textContent='选择录制位置';placeholder.disabled=true;placeholder.selected=true;this.targetSelect.append(placeholder);
   targets.forEach((target,index)=>{
    const option=document.createElement('option');option.value=String(index);
    const time=target.event.timeMs,minutes=Math.floor(time/60000),seconds=Math.floor(time/1000)%60,milliseconds=time%1000;
    const label=(this.options.partLabel?.(target.source.partName)||target.source.partName)+' · 第 '+target.event.occurrence+' 次 · '+minutes+':'+String(seconds).padStart(2,'0')+'.'+String(milliseconds).padStart(3,'0');
    option.textContent=label;
    this.targetSelect.append(option);
    const button=document.createElement('button');button.type='button';button.textContent=label;button.title='单击定位并暂停，双击打开并播放';button.setAttribute('aria-pressed','false');button.addEventListener('click',()=>{this.targetSelect.value=String(index);this.selectTarget(target);});button.addEventListener('dblclick',()=>{this.targetSelect.value=String(index);this.selectTarget(target,{play:true});});this.targetList.append(button);
   });
   this.targetSelect.hidden=false;this.targetList.hidden=false;this.setMessage('单击录制目标定位，双击目标直接打开并播放。');this.targetSelect.focus();return;
  }
  const {source,event}=targets[0];this.loadSource(source);
  if(this.locatedEvent===event&&this.desiredTime===null&&this.video.readyState>=1&&!this.video.ended&&Math.abs(this.video.currentTime-event.timeMs/1000)<0.15){
   if(play){this.playLocated();return;}
   try{await this.video.play();}catch(error){if(generation===this.generation&&error.name!=='AbortError')this.setMessage('视频未能开始播放，请点击视频自带的播放按钮重试。');}
   return;
  }
  this.seekEvent(event);
  if(play)this.playLocated();
 }
 selectTarget({source,event},{play=false}={}){if(this.loadSource(source)){this.seekEvent(event);for(const [index,button] of [...this.targetList.children].entries())button.setAttribute('aria-pressed',String(this.targets[index]?.event===event));if(play)this.playLocated();}else this.setMessage('所选录像已不可用，请重新导入预览视频。');}
 playLocated(){const generation=this.generation;this.video.play().catch(error=>{if(generation===this.generation&&error.name!=='AbortError')this.setMessage('视频未能开始播放，请点击视频自带的播放按钮重试。');});}
 seekEvent(event){this.video.pause();this.locatedEvent=event;this.desiredTime=event.timeMs/1000;this.setMessage(this.stale?'录制版本已落后，旧画面仅供参考，请在 Unity 更新录制。':'');this.applyTime();}
 async playRecording(record,range=null){
  const {projectId,task}=this.options.context();
  this.reset();this.contextTask=task;this.libraryPlayback={project:projectId,record,range};
  const generation=this.generation;
  this.expand(true);
  if(!record){
   this.title.textContent='视频预览';
   this.setMessage(LocalizationVideoLibrary.missing);
   return;
  }
  const reference={mediaId:record.mediaId,recordingId:record.recordingId,mode:record.mode,libraryRecord:record};
  this.title.textContent='视频预览 · '+this.options.partLabel(record.partName);
  this.setMessage('正在读取本机预览视频…');
  try{
   const media=await this.options.resolve(record.projectId,record.partName,reference);
   if(generation!==this.generation)return;
   if(!media||typeof media.url!=='string')throw new Error(LocalizationVideoLibrary.missing);
   this.reference=reference;this.available=true;this.video.hidden=false;
   this.desiredTime=range?range.startMs/1000:0;
   this.libraryPlayback.playWhenReady=true;
   this.video.src=media.url;
   this.setMessage('');
   this.applyTime();
  }catch(error){
   if(generation!==this.generation)return;
   this.options.onError?.(error);
   this.setMessage(LocalizationVideoLibrary.missing);
  }
 }
 applyTime(){if(!this.available||this.video.readyState<1||this.desiredTime===null)return;const duration=this.video.duration;const playback=this.libraryPlayback;
  if(playback?.range&&(!Number.isFinite(duration)||playback.range.endMs/1000>duration+.05)){
   this.setMessage('标注时间段超出视频时长');this.video.pause();this.video.hidden=true;this.desiredTime=null;return;
  }
  if(!Number.isFinite(duration)||this.desiredTime>duration+.1){this.setMessage(this.reference?.mode==='video-only'?'该视频的保存位置超出时长。':'映射时间超出视频长度，请重新录制此片段。');this.desiredTime=null;return;}this.video.currentTime=Math.min(duration,Math.max(0,this.desiredTime));this.desiredTime=null;
  if(playback?.playWhenReady){playback.playWhenReady=false;this.playLocated();}
 }
}
