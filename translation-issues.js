'use strict';
const LocalizationTranslationIssues=(()=>{
 const guid=value=>typeof value==='string'&&/^(?!0{32}$)[0-9a-f]{32}$/.test(value);
 const reason='译文已标为异常，请修订或明确恢复正常';
 const eligible=task=>task.unitKind==='part'&&!/^(全局|场景_|FGUI_)/.test(task.partName)&&task.sourceKind!=='unity-minigame';
 const valid=(task,issue)=>eligible(task)&&issue&&typeof issue==='object'&&!Array.isArray(issue)&&guid(issue.partId)&&guid(issue.markId)&&
  ['pending','resolved'].includes(issue.state)&&(!Object.hasOwn(issue,'previousTranslation')||typeof issue.previousTranslation==='string');
 const isPending=entry=>Boolean(entry.localTranslationIssue||entry.translationIssue?.state==='pending');
 const setPending=entry=>{entry.review={state:'pending',reason};};
 function normalize(task,entry,readyDelivery=false){
  delete entry.localTranslationIssue;
  const issue=entry.translationIssue;
  if(readyDelivery&&valid(task,issue)&&issue.state==='resolved'&&entry.review.state==='confirmed')return;
  if(!valid(task,issue)||issue.state!=='pending'){
   delete entry.translationIssue;
   entry.issuesAtExport=entry.issuesAtExport.filter(value=>value!=='translation_issue');
   return;
  }
  if(!entry.issuesAtExport.includes('translation_issue'))entry.issuesAtExport.push('translation_issue');
  setPending(entry);
 }
 function checkParts(existing,incoming,requireValue){
  const byName=new Map(),byId=new Map();
  for(const task of [...existing,...incoming])for(const entry of task.entries){
   const issue=entry.translationIssue;
   if(!issue)continue;
   requireValue((byName.get(task.partName)??issue.partId)===issue.partId&&
    (byId.get(issue.partId)??task.partName)===task.partName,'异常译文的片段标识冲突，未覆盖工作区。');
   byName.set(task.partName,issue.partId);byId.set(issue.partId,task.partName);
  }
 }
 const isNew=(previous,incoming)=>incoming?.state==='pending'&&
  (!previous||previous.partId!==incoming.partId||previous.markId!==incoming.markId);
 function merge(previous,incoming,result){
  const issue=incoming.translationIssue;
  if(isNew(previous.translationIssue,issue)){
   result.translationIssue=structuredClone(issue);
   result.translation=previous.translation.trim()?previous.translation:incoming.translation;
   if(!result.issuesAtExport.includes('translation_issue'))result.issuesAtExport.push('translation_issue');
  }else if(previous.translationIssue){
   result.translationIssue=structuredClone(previous.translationIssue);
  }
  if(previous.localTranslationIssue)result.localTranslationIssue=structuredClone(previous.localTranslationIssue);
  if(isPending(result))setPending(result);
 }
 function forDelivery(entry){
  if(entry.localTranslationIssue){
   delete entry.localTranslationIssue;
   if(entry.translationIssue?.state==='resolved')delete entry.translationIssue;
  }
  if(entry.translationIssue?.state==='resolved'&&(entry.review.state!=='confirmed'||!entry.translation.trim()))delete entry.translationIssue;
  if(!entry.translationIssue)entry.issuesAtExport=entry.issuesAtExport.filter(value=>value!=='translation_issue');
 }
 return {reason,eligible,valid,normalize,checkParts,isPending,isNew,setPending,merge,forDelivery};
})();
