'use strict';
const LocalizationFguiPreview=(()=>{
const evidence=LocalizationFguiAssets;
const canvas=document.getElementById('loc-fgui-canvas');
const context=canvas.getContext('2d');
const panel=document.getElementById('loc-fgui-panel');
const status=document.getElementById('loc-fgui-status');
const trigger=document.getElementById('loc-fgui-open');
const insertBreak=document.getElementById('loc-fgui-break');
const trimBreak=document.getElementById('loc-fgui-trim');
const trailingBreaks=/(?:(?:\r\n?|\n|\\n)[ \t]*)+$/;
const editable=()=>input?.isConnected&&input instanceof HTMLTextAreaElement&&!input.readOnly&&!input.disabled;
const layoutButtons=panel.querySelectorAll('[data-fgui-layout]');
const artwork={};
const float=Math.fround;
const gutter=2;
const layouts={
  bottom:{label:'底部对话',cropTop:724,height:356},
  top:{label:'顶部提示',cropTop:0,height:300},
  'phone-left':{label:'手机对话',cropTop:150,height:930}
};
const nativeIndexes=Object.fromEntries(Object.entries(evidence.fonts).map(([language,font])=>
  [language,new Map(Array.from(font.metrics.chars,(char,index)=>[char,index]))]));
let assets,input=null,language,mode='bottom';
canvas.width=evidence.bottomMask.designWidth;

function roundEven(value) {
  const floor = Math.floor(value);
  return value - floor === 0.5 ? floor + (floor % 2) : Math.round(value);
}

function hasGlyph(language, char) {
  const code = char.codePointAt(0);
  return evidence.fonts[language].cmap.some(([first, last]) => code >= first && code <= last);
}

function measureGlyph(language, char, size, substitutions) {
  const drawn = char === "\t" ? " " : char;
  const other = language === "en" ? "tc" : "en";
  const usedFont = hasGlyph(language, drawn) ? language : hasGlyph(other, drawn) ? other : "";
  if (usedFont !== language) substitutions.add(drawn);
  const cssFont = usedFont ? `${size}px Mida-${usedFont}` : `${size}px sans-serif`;
  const native = evidence.fonts[language].metrics.advances[size - 1]?.[nativeIndexes[language].get(drawn)];
  context.font = cssFont;
  const width = native ?? Math.round(context.measureText(drawn).width);
  return {char, cssFont, supported: width >= 0, width: Math.max(0, width) * (char === "\t" ? 4 : 1)};
}

function measureText(input, language, scale, profile) {
  const nominal = profile.size;
  const frameWidth = profile.mainW;
  const frameHeight = profile.mainH;
  const wrapWidth = frameWidth - 2 * gutter;
  const glyphSize = Math.max(1, Math.floor(float(nominal * scale)));
  const lineHeight = roundEven(float(1.25 * glyphSize));
  if (!input) {
    const line = {charIndex:0, charCount:0, height:lineHeight, width:0, y:gutter + Math.max(0, Math.trunc((frameHeight - lineHeight) / 2)),
      baseline:0, text:"", glyphs:[]};
    return {input, scale, glyphSize, lines:[line], width:0, height:0, substitutions:[], overflow:false};
  }
  const lineSpacing = float((profile.spacing - 1) * scale);
  const substitutions = new Set();
  const glyphCache = new Map();
  const lines = [];
  let characters = [];
  let x = 0;
  let y = gutter;
  let wordLength = 0;
  let wordPossible = false;
  let charIndex = 0;

  function finishLine(count, includeTrailingSpace = false) {
    const measured = characters.slice(0, count);
    const glyphs = characters.slice(0, count + Number(includeTrailingSpace));
    const hasGlyphs = measured.some(entry => entry.supported);
    const height = hasGlyphs ? lineHeight : (lines.at(-1)?.height ?? nominal);
    const width = measured.reduce((sum, entry) => sum + entry.width, 0);
    const charCount = glyphs.reduce((sum, entry) => sum + entry.char.length, 0);
    lines.push({charIndex, charCount, height, width, y, baseline: hasGlyphs ? glyphSize : 0,
      text: glyphs.map(entry => entry.char).join(""), glyphs});
    y = Math.max(gutter, float(y + float(height + lineSpacing)));
    charIndex += charCount;
    characters = characters.slice(glyphs.length);
    x = characters.reduce((sum, entry) => sum + entry.width, 0);
    wordPossible = false;
  }

  for (const char of input) {
    if (char === "\n" || char === "\0") {
      characters.push({char, width:0, supported:false});
      wordPossible = false;
      if (char === "\n") {
        finishLine(characters.length);
        continue;
      }
    } else {
      if (!glyphCache.has(char)) glyphCache.set(char, measureGlyph(language, char, glyphSize, substitutions));
      const entry = glyphCache.get(char);
      characters.push(entry);
      x += entry.width;
      if (!entry.supported) wordPossible = false;
      else if (/\s/u.test(char)) {
        wordLength = 0;
        wordPossible = true;
      } else if (wordPossible && /^[a-z0-9."' ]$/i.test(char)) wordLength++;
      else wordPossible = false;
    }

    if (x > wrapWidth) {
      if (wordPossible && wordLength < 20 && characters.length > 2) {
        finishLine(characters.length - wordLength - 1, true);
      } else {
        finishLine(Math.max(1, characters.length - 1));
      }
    }
  }

  finishLine(characters.length);
  const innerWidth = lines.reduce((width, line) => Math.max(width, line.width), 0);
  const last = lines.at(-1);
  const width = innerWidth ? roundEven(innerWidth + 2 * gutter) : 0;
  const height = roundEven(float(float(last.y + last.height) + gutter));
  const offsetY = Math.trunc(Math.max(0, frameHeight - height) / 2);
  for (const line of lines) line.y = float(line.y + offsetY);
  return {input, scale, glyphSize, lines, width, height, substitutions: [...substitutions],
    overflow: width > frameWidth || height > frameHeight};
}

function fitText(input, language, profile) {
  const nominal = profile.size;
  const frameWidth = profile.mainW;
  const frameHeight = profile.mainH;
  const normalized = input.replace(/\r\n?/g, "\n").replaceAll("\\n", "\n");
  let layout = measureText(normalized, language, 1, profile);
  if (layout.lines.length > 1 && layout.height > frameHeight) {
    let low = 0;
    let high = nominal;
    let scale = float(Math.sqrt(float(frameHeight / layout.height)));
    let size = Math.floor(float(scale * nominal));
    while (true) {
      layout = measureText(normalized, language, scale, profile);
      if (layout.overflow) high = size;
      else low = size;
      if (!(high - low > 1 || (high !== low && size === high))) break;
      size = low + Math.floor((high - low) / 2);
      scale = float(size / nominal);
    }
  } else if (layout.width > frameWidth) {
    const scale = float(frameWidth / layout.width);
    layout = measureText(normalized, language, scale, profile);
    if (layout.width > frameWidth)
      layout = measureText(normalized, language, float((Math.floor(float(nominal * scale)) - 1) / nominal), profile);
  }
  return layout;
}

function drawSpeaker(cropTop) {
  const profile = evidence.profile;
  context.drawImage(artwork.nameBar, profile.speakerX + profile.barX, profile.speakerY + profile.barY - cropTop,
    profile.barW, profile.barH);
  const nameImage = evidence.sprites.nameFrame;
  const nameScale = profile.nameClipW / nameImage.origX;
  context.drawImage(artwork.nameFrame, profile.speakerX + profile.nameLoaderX + profile.nameLoaderW - profile.nameClipW + nameImage.offX * nameScale,
    profile.speakerY + profile.nameLoaderY - cropTop + profile.nameMovieY + nameImage.offY * nameScale,
    nameImage.regionW * nameScale, nameImage.regionH * nameScale);
  const portraitSize = evidence.sprites.portrait.origX * profile.portraitScale;
  context.drawImage(artwork.portrait, profile.portraitX, profile.portraitY - cropTop, portraitSize, portraitSize);
  context.drawImage(artwork.portraitFrame, profile.portraitX, profile.portraitY - cropTop, portraitSize, portraitSize);
}

function drawPhone(cropTop) {
  for (const art of evidence.phoneArt) {
    const sprite = evidence.sprites[art.key];
    const scaleX = art.width / sprite.origX;
    const scaleY = art.height / sprite.origY;
    context.drawImage(artwork[art.key], art.x + sprite.offX * scaleX, art.y - cropTop + sprite.offY * scaleY,
      sprite.regionW * scaleX, sprite.regionH * scaleY);
  }
}

function drawText(target, layout, left, top, frameWidth) {
  target.fillStyle = "#ccc";
  target.textBaseline = "alphabetic";
  target.fontKerning = "none";
  for (const line of layout.lines) {
    let position = left + gutter + Math.max(0, Math.trunc((frameWidth - 2 * gutter - line.width) / 2));
    for (const glyph of line.glyphs) {
      if (glyph.supported && glyph.char !== "\t") {
        target.font = glyph.cssFont;
        target.fillText(glyph.char, position, top + line.y + line.baseline);
      }
      position += glyph.width;
    }
  }
}

function render(){
  if(panel.hidden||!input?.isConnected)return;
  const profile=evidence.layouts[mode];
  const {cropTop,height,label}=layouts[mode];
  if(canvas.height!==height)canvas.height=height;
  const layout=fitText(input.value??input.textContent,language,profile);
  const trailing=trailingBreaks.test(layout.input);
  insertBreak.hidden=trimBreak.hidden=!editable();
  trimBreak.disabled=!trailing;
  const mask=evidence.bottomMask;
  context.clearRect(0,0,canvas.width,canvas.height);
  if(mode!=='top'){
    context.fillStyle=mask.color;
    context.fillRect(-mask.overscan,mask.top-cropTop,mask.designWidth+2*mask.overscan,mask.barHeight+mask.overscan);
    if(mode==='phone-left')drawPhone(cropTop);
    drawSpeaker(cropTop);
    context.drawImage(artwork.triangle,profile.triangleX,profile.triangleY-cropTop,14,16);
  }
  drawText(context,layout,profile.left,profile.top-cropTop,profile.mainW);
  canvas.setAttribute('aria-label',label+' · '+layout.input);
  status.classList.toggle('overflow',layout.overflow||trailing);
  status.textContent=layout.input===''?'输入译文后查看分行效果':layout.glyphSize+' px · '+layout.lines.length+' 行'+
    (trailing?' · 末尾有空行':'')+
    (layout.glyphSize<profile.size?' · 已缩小字号':'')+
    (layout.overflow?' · 文字超出字幕框，仍会绘制越界字形':'')+
    (layout.substitutions.length?' · 部分字符使用回退字体':'');
  if(mode!=='top'){
    const sample=document.createElement('span');
    sample.className='muted tiny';
    sample.textContent='  ·  头像和姓名为示例';
    status.append(sample);
  }
}

function refresh(){
  if(panel.hidden)return;
  if(!assets){
    assets=Promise.all([
      ...Object.keys(evidence.sprites).map(name=>new Promise((resolve,reject)=>{
        const image=new Image();
        image.onload=()=>{artwork[name]=image;resolve();};
        image.onerror=reject;
        image.src='fgui-assets/'+name+'.png';
      })),
      ...['en','tc'].map(lang=>document.fonts.load('35px Mida-'+lang))
    ]);
  }
  // 窗口被遮挡时 WebKit 会暂停动画帧，首帧和编辑预览直接随素材就绪绘制。
  assets.then(render).catch(()=>{
    status.textContent='无法加载 FGUI 预览素材或字体。';
    assets=null;
  });
}

function close(){
  panel.hidden=true;
  trigger.setAttribute('aria-expanded','false');
}

function select(nextInput,nextLanguage,show=false){
  if(nextLanguage==='zh_tw')nextLanguage='tc';
  if(!Object.hasOwn(evidence.fonts,nextLanguage))nextInput=null;
  if(nextInput===input&&nextLanguage===language){
    if(show&&panel.hidden)open();
    return;
  }
  input?.removeEventListener('input',refresh);
  input?.removeEventListener('compositionend',refresh);
  input=nextInput;
  language=nextLanguage;
  trigger.disabled=!input;
  input?.addEventListener('input',refresh);
  input?.addEventListener('compositionend',refresh);
  if(!input)close();
  else if(show||!panel.hidden)open();
}

function setLayout(next){
  mode=next;
  for(const button of layoutButtons)button.setAttribute('aria-pressed',String(button.dataset.fguiLayout===mode));
}

function open(){
  if(!input?.isConnected)return;
  insertBreak.hidden=trimBreak.hidden=!editable();
  trimBreak.disabled=!editable()||!trailingBreaks.test(input.value);
  canvas.removeAttribute('aria-label');
  context.clearRect(0,0,canvas.width,canvas.height);
  status.classList.remove('overflow');
  status.textContent='正在加载 FGUI 预览素材…';
  panel.hidden=false;
  trigger.setAttribute('aria-expanded','true');
  input.scrollIntoView({block:'nearest',inline:'nearest',behavior:'instant'});
  refresh();
}
trigger.addEventListener('click',()=>panel.hidden?open():close());
insertBreak.addEventListener('click',()=>{
  if(!editable())return;
  input.setRangeText('\n',input.selectionStart,input.selectionEnd,'end');
  input.dispatchEvent(new Event('input',{bubbles:true}));
  input.focus({preventScroll:true});
});
trimBreak.addEventListener('click',()=>{
  if(!editable())return;
  const start=input.value.search(trailingBreaks);
  if(start===-1)return;
  input.setRangeText('',start,input.value.length,'preserve');
  input.dispatchEvent(new Event('input',{bubbles:true}));
  input.focus({preventScroll:true});
});
for(const button of layoutButtons){
  button.addEventListener('click',()=>{
    setLayout(button.dataset.fguiLayout);
    refresh();
  });
}
document.getElementById('loc-fgui-close').addEventListener('click',()=>{
  close();
  trigger.focus();
});

return {select,close,hasTrailingBreak:text=>trailingBreaks.test(text),get input(){return input;},get open(){return !panel.hidden;}};
})();
