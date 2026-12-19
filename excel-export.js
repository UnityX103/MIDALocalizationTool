'use strict';

globalThis.LocalizationExcel = (() => {
 const mimeType='application/vnd.openxmlformats-officedocument.spreadsheetml.sheet';
 const maxBytes=64*1024*1024;
 const columns=[['状态',16],['片段',20],['对话包',32],['对话下标',14],['词条 key',42],['原文',64],['译文',64]];
 const historicalColor='FFE7E6E6';
 const requireValue=(condition,message)=>{if(!condition)throw new Error('Excel 导出：'+message);};
 const pause=()=>new Promise(resolve=>setTimeout(resolve,0));
 let libraryLoading;
 async function loadLibrary(){
  if(globalThis.ExcelJS?.Workbook)return;
  if(!libraryLoading)libraryLoading=new Promise((resolve,reject)=>{
   const script=document.createElement('script');script.src='vendor/exceljs.min.js';
   script.onload=resolve;script.onerror=()=>{libraryLoading=null;script.remove();reject(new Error('Excel 组件加载失败，请运行 npm ci 并重新生成前端。'));};
   document.head.append(script);
  });
  await libraryLoading;
 }
 function rowHeight(values){
  const lines=values.map((value,index)=>String(value).split(/\r\n|\r|\n/).reduce((count,line)=>{
   // CJK characters occupy roughly two Latin character widths in Excel.
   const width=[...line].reduce((size,character)=>size+(character.codePointAt(0)>255?2:1),0);
   return count+Math.max(1,Math.ceil(width/(columns[index][1]-2)));
  },0));
  return Math.min(409,Math.max(24,Math.max(...lines)*16+8));
 }
 async function collectRows(tasks,history){
  const groups=new Map();let entryCount=0,historicalCount=0,processed=0;
  const countRow=()=>{entryCount++;requireValue(entryCount+tasks.length+1<=1048576,'含历史文本的行数超过 Excel 上限，请减少勾选任务。');};
  const taskKey=task=>JSON.stringify([task.partName,task.language]);
  for(const task of tasks){
   const entries=new Map();
   for(const entry of task.entries){
    entries.set(entry.key,{current:entry,rows:[{entry,status:'使用中'}],seen:new Map([[entry.currentSource,new Set([entry.translation])]])});
    countRow();
   }
   groups.set(taskKey(task),{task,entries,historicalCount:0});
  }
  const add=(task,entry)=>{
   const group=groups.get(taskKey(task));if(!group)return;
   requireValue(typeof entry.key==='string'&&typeof entry.currentSource==='string'&&typeof entry.translation==='string','历史文本缺少原文、译文或词条 key。');
   let item=group.entries.get(entry.key);
   if(!item){item={current:null,rows:[],seen:new Map()};group.entries.set(entry.key,item);}
   let translations=item.seen.get(entry.currentSource);
   if(!translations){translations=new Set();item.seen.set(entry.currentSource,translations);}
   if(translations.has(entry.translation))return;
   translations.add(entry.translation);countRow();historicalCount++;group.historicalCount++;
   if(typeof entry.dialoguePackage!=='string'){
    const separator=entry.key.lastIndexOf('_');
    entry={...entry,dialoguePackage:separator>0?entry.key.slice(0,separator):entry.key};
   }
   item.rows.push({entry,status:item.current?'已被覆盖':'已弃用'});
  };
  const addTask=async task=>{
   if(!groups.has(taskKey(task)))return;
   for(const entry of task.entries){
    add(task,entry);
    // These two fields are a paired source/target snapshot, not a draft translation.
    if(entry.localizationSourceAtExport)add(task,{...entry,currentSource:entry.localizationSourceAtExport,translation:entry.translationAtExport});
    if(++processed%500===0)await pause();
   }
  };
  for(const task of tasks)await addTask(task);
  for await(const batch of history){
   for(const task of batch.tasks||[])await addTask(task);
   for(const record of batch.records||[]){
    if(!groups.has(taskKey(record)))continue;
    const separator=record.key.lastIndexOf('_');
    add(record,{key:record.key,dialoguePackage:separator>0?record.key.slice(0,separator):record.key,currentSource:record.sourceText,translation:record.translation});
    if(++processed%500===0)await pause();
   }
  }
  return {groups,entryCount,historicalCount};
 }
 async function createWorkbook(tasks,history=[]){
  await loadLibrary();
  requireValue(globalThis.ExcelJS?.Workbook,'组件未加载，请安装依赖后重新生成前端。');
  requireValue(tasks.length&&tasks.some(task=>task.entries.length),'请先勾选包含对话的任务。');
  const language=tasks.every(task=>task.language===tasks[0].language)?tasks[0].language:LocalizationWorkspaceStore.languageSpace(tasks[0].language);
  requireValue(tasks.every(task=>LocalizationWorkspaceStore.matchesSpace(task.language,language)),'请选择同一目标语言的任务。');
  const {groups,entryCount,historicalCount}=await collectRows(tasks,history);
  const workbook=new ExcelJS.Workbook();
  workbook.creator='MIDA 本地化编辑器';workbook.created=new Date();
  const sheet=workbook.addWorksheet('对话翻译',{views:[{state:'frozen',ySplit:1}]});
  sheet.columns=columns.map(([,width])=>({width}));
  const header=sheet.addRow(columns.map(([title])=>title==='译文'?`${title}（${language}）`:title));
  header.height=28;
  header.eachCell(cell=>{
   cell.font={name:'Microsoft YaHei',size:11,bold:true,color:{argb:'FFFFFFFF'}};
   cell.fill={type:'pattern',pattern:'solid',fgColor:{argb:'FF244762'}};
   cell.alignment={vertical:'middle',wrapText:true};
  });
  let processed=0;
  for(const {task,entries,historicalCount:oldCount} of groups.values()){
   // Keep the status cell blank so fragment titles do not become filter statuses.
   const separator=sheet.addRow([null,`${task.partName} · ${task.language} · 当前 ${task.entries.length} 句 / 旧版 ${oldCount} 条`]);
   sheet.mergeCells(separator.number,2,separator.number,columns.length);
   separator.height=28;
   for(const index of [1,2]){
    const title=separator.getCell(index);
    title.font={name:'Microsoft YaHei',size:11,bold:true,color:{argb:'FF244762'}};
    title.fill={type:'pattern',pattern:'solid',fgColor:{argb:'FFE3EDF5'}};
    title.border={top:{style:'medium',color:{argb:'FF648BA8'}},bottom:{style:'thin',color:{argb:'FF648BA8'}}};
    title.alignment={vertical:'middle',wrapText:true};
   }
   for(const item of entries.values())for(const {entry,status} of item.rows){
    const suffix=entry.key.startsWith(entry.dialoguePackage+'_')?entry.key.slice(entry.dialoguePackage.length+1):null;
    const values=[status,task.partName,entry.dialoguePackage,suffix??entry.order??'',entry.key,entry.currentSource,entry.translation];
    for(const value of values)requireValue(typeof value!=='string'||value.length<=32767,`${task.partName} / ${entry.key} 的单元格超过 32767 字符上限。`);
    // Strings remain literal text, including keys with leading zeroes and dialogue beginning with '='.
    const row=sheet.addRow(values);row.height=rowHeight(values);
    row.eachCell({includeEmpty:true},cell=>{
     cell.font={name:'Microsoft YaHei',size:11,color:{argb:'FF202C36'}};
     cell.alignment={vertical:'top',wrapText:true};
     cell.border={bottom:{style:'hair',color:{argb:'FFDCE3E9'}}};
     if(status!=='使用中')cell.fill={type:'pattern',pattern:'solid',fgColor:{argb:historicalColor}};
     if(typeof cell.value==='string')cell.numFmt='@';
    });
    if(++processed%500===0)await pause();
   }
  }
  sheet.autoFilter={from:{row:1,column:1},to:{row:sheet.rowCount,column:columns.length}};
  const bytes=new Uint8Array(await workbook.xlsx.writeBuffer());
  requireValue(bytes.byteLength<=maxBytes,'文件超过 64 MiB，请减少勾选任务。');
  return {bytes,entryCount,historicalCount,taskCount:tasks.length};
 }
 async function createArchiveWorkbook(spaceRecords){
  await loadLibrary();
  requireValue(globalThis.ExcelJS?.Workbook,'组件未加载，请安装依赖后重新生成前端。');
  requireValue(Array.isArray(spaceRecords)&&spaceRecords.length,'没有可导出的工作区数据。');
  const workbook=new ExcelJS.Workbook();
  workbook.creator='MIDA 本地化编辑器';workbook.created=new Date();
  const styleHeader=row=>{
   row.height=28;
   row.eachCell(cell=>{
    cell.font={name:'Microsoft YaHei',size:11,bold:true,color:{argb:'FFFFFFFF'}};
    cell.fill={type:'pattern',pattern:'solid',fgColor:{argb:'FF244762'}};
    cell.alignment={vertical:'middle',wrapText:true};
   });
  };
  const taskKind=task=>task.sourceKind==='unity-minigame'?'小游戏':task.partName.startsWith('场景_')?'场景':task.partName.startsWith('FGUI_')?'FGUI':'对话';
  const countUnits=source=>{try{return LocalizationWorkload.count(String(source||''));}catch{return 0;}};
  const formatUnits=units=>{try{return Number((units/LocalizationWorkload.scale).toFixed(2));}catch{return units;}};

  const summarySheet=workbook.addWorksheet('工作量与进度统计',{views:[{state:'frozen',ySplit:1}]});
  const summaryCols=[['语言空间',16],['目标语种',14],['任务数',10],['总词条',10],['已确认',10],['待处理',10],['异常译文',10],['未确认草稿',12],['已确认计量词数',16],['总原文计量词数',16],['台账累计翻译词数',18],['台账有效记录数',14],['历史交付次数',14]];
  summarySheet.columns=summaryCols.map(([,width])=>({width}));
  styleHeader(summarySheet.addRow(summaryCols.map(([title])=>title)));

  const taskSheet=workbook.addWorksheet('分任务统计',{views:[{state:'frozen',ySplit:1}]});
  const taskCols=[['语言空间',14],['目标语种',12],['分类',10],['片段 / 任务名',36],['总词条',10],['已确认',10],['待处理',10],['异常译文',10],['已确认计量词数',16],['总原文计量词数',16],['台账记录数',12]];
  taskSheet.columns=taskCols.map(([,width])=>({width}));
  styleHeader(taskSheet.addRow(taskCols.map(([title])=>title)));

  const totals={tasks:0,entries:0,confirmed:0,pending:0,issues:0,drafts:0,doneUnits:0,totalUnits:0,ledgerUnits:0,ledgerRecords:0,deliveries:0};
  let processed=0;
  for(const record of spaceRecords){
   const snapshot=record.snapshot||{};
   const tasks=snapshot.tasks||[];
   const drafts=new Map((snapshot.drafts||[]).map(item=>[`${item.partName}\0${item.language}\0${item.key}`,String(item.text??'')]));
   const ledgers=new Map();
   if(snapshot.workLedger){
    const baseLang=tasks.find(t=>t.language!=='zh_tw')?.language||record.spaceId||'default';
    ledgers.set(baseLang,snapshot.workLedger);
   }
   if(snapshot.zhTwWorkLedger)ledgers.set('zh_tw',snapshot.zhTwWorkLedger);
   const byLang=new Map();
   for(const task of tasks){
    if(!byLang.has(task.language))byLang.set(task.language,[]);
    byLang.get(task.language).push(task);
   }
   for(const [language,langTasks] of byLang){
    const ledger=ledgers.get(language)||(language==='tc'?snapshot.workLedger:null)||null;
    const ledgerRecords=Array.isArray(ledger?.records)?ledger.records.filter(r=>!r.language||r.language===language):[];
    const ledgerUnits=ledgerRecords.reduce((sum,r)=>sum+(Number(r.chars)||0),0);
    const deliveries=Array.isArray(ledger?.deliveries)?ledger.deliveries.length:0;
    const recCountByPart=new Map();
    for(const r of ledgerRecords)recCountByPart.set(r.partName,(recCountByPart.get(r.partName)||0)+1);

    let lEntries=0,lConfirmed=0,lPending=0,lIssues=0,lDrafts=0,lDoneUnits=0,lTotalUnits=0;
    for(const task of langTasks){
     let tEntries=0,tConfirmed=0,tPending=0,tIssues=0,tDoneUnits=0,tTotalUnits=0;
     for(const entry of task.entries||[]){
      tEntries++;
      const units=countUnits(entry.currentSource);
      tTotalUnits+=units;
      const isIssue=entry.translationIssue?.state==='pending';
      const hasDraft=drafts.has(`${task.partName}\0${task.language}\0${entry.key}`);
      if(isIssue)tIssues++;
      if(hasDraft)lDrafts++;
      if(entry.review?.state==='confirmed'&&!isIssue&&!hasDraft){tConfirmed++;tDoneUnits+=units;}
      else tPending++;
     }
     lEntries+=tEntries;lConfirmed+=tConfirmed;lPending+=tPending;lIssues+=tIssues;lDoneUnits+=tDoneUnits;lTotalUnits+=tTotalUnits;
     const row=taskSheet.addRow([record.spaceLabel||record.spaceId,language,taskKind(task),task.partName,tEntries,tConfirmed,tPending,tIssues,formatUnits(tDoneUnits),formatUnits(tTotalUnits),recCountByPart.get(task.partName)||0]);
     row.height=22;
     row.getCell(4).numFmt='@';
    }
    const sRow=summarySheet.addRow([record.spaceLabel||record.spaceId,language,langTasks.length,lEntries,lConfirmed,lPending,lIssues,lDrafts,formatUnits(lDoneUnits),formatUnits(lTotalUnits),formatUnits(ledgerUnits),ledgerRecords.length,deliveries]);
    sRow.height=24;
    totals.tasks+=langTasks.length;totals.entries+=lEntries;totals.confirmed+=lConfirmed;totals.pending+=lPending;totals.issues+=lIssues;totals.drafts+=lDrafts;
    totals.doneUnits+=lDoneUnits;totals.totalUnits+=lTotalUnits;totals.ledgerUnits+=ledgerUnits;totals.ledgerRecords+=ledgerRecords.length;totals.deliveries+=deliveries;
   }

   const safeSheetName=('译文明细_'+(record.spaceId||'default')).replace(/[\\/*?:[\]]/g,'_').slice(0,31);
   const detailSheet=workbook.addWorksheet(safeSheetName,{views:[{state:'frozen',ySplit:1}]});
   const detailCols=[['状态',14],['语种',10],['片段',26],['对话包',26],['词条 key',34],['原文',52],['当前译文',52],['未确认草稿',36]];
   detailSheet.columns=detailCols.map(([,width])=>({width}));
   styleHeader(detailSheet.addRow(detailCols.map(([title])=>title)));
   for(const task of tasks){
    for(const entry of task.entries||[]){
     const draftText=drafts.get(`${task.partName}\0${task.language}\0${entry.key}`)??'';
     const status=entry.translationIssue?.state==='pending'?'异常译文':entry.review?.state==='confirmed'?'已确认':'待处理';
     const values=[status,task.language,task.partName,entry.dialoguePackage||'',entry.key,String(entry.currentSource??''),String(entry.translation??''),draftText];
     for(const value of values)requireValue(typeof value!=='string'||value.length<=32767,`${task.partName} / ${entry.key} 超过 Excel 单格字符上限。`);
     const row=detailSheet.addRow(values);
     row.height=Math.min(409,Math.max(22,rowHeight(values.slice(0,7))));
     row.eachCell({includeEmpty:true},cell=>{
      cell.font={name:'Microsoft YaHei',size:10.5,color:{argb:'FF202C36'}};
      cell.alignment={vertical:'top',wrapText:true};
      cell.border={bottom:{style:'hair',color:{argb:'FFDCE3E9'}}};
      if(typeof cell.value==='string')cell.numFmt='@';
     });
     if(++processed%500===0)await pause();
    }
   }
   detailSheet.autoFilter={from:{row:1,column:1},to:{row:detailSheet.rowCount,column:detailCols.length}};
  }

  const totalRow=summarySheet.addRow(['总计','全部',totals.tasks,totals.entries,totals.confirmed,totals.pending,totals.issues,totals.drafts,formatUnits(totals.doneUnits),formatUnits(totals.totalUnits),formatUnits(totals.ledgerUnits),totals.ledgerRecords,totals.deliveries]);
  totalRow.height=26;
  totalRow.eachCell(cell=>{
   cell.font={name:'Microsoft YaHei',size:11,bold:true,color:{argb:'FF244762'}};
   cell.fill={type:'pattern',pattern:'solid',fgColor:{argb:'FFE3EDF5'}};
  });
  summarySheet.autoFilter={from:{row:1,column:1},to:{row:summarySheet.rowCount,column:summaryCols.length}};
  taskSheet.autoFilter={from:{row:1,column:1},to:{row:taskSheet.rowCount,column:taskCols.length}};

  const bytes=new Uint8Array(await workbook.xlsx.writeBuffer());
  requireValue(bytes.byteLength<=maxBytes,'统计 Excel 超过 64 MiB 上限。');
  return {bytes,totals};
 }
 function toBase64(bytes){
  const chunks=[];
  for(let index=0;index<bytes.length;index+=32768)chunks.push(String.fromCharCode(...bytes.subarray(index,index+32768)));
  return btoa(chunks.join(''));
 }
 return {mimeType,createWorkbook,createArchiveWorkbook,toBase64};
})();
