// Local UI preferences only. No command execution during view restoration.
(() => {
  const settings = (op, data={}) => api('workspace', {op,...data});
  const read = (key, fallback) => {
    try { return JSON.parse(localStorage.getItem('bt.layout.'+key)) ?? fallback; }
    catch { return fallback; }
  };
  const save = (key,value) => {
    try { localStorage.setItem('bt.layout.'+key, JSON.stringify(value)); } catch {}
  };
  requestedSessionId ||= read('active','');
  const main=document.querySelector('main');
  function savePanels(){
    save('right',main.classList.contains('history-open'));
    save('left',['files','hosts','transfers'].find(id=>$(id+'-toggle')?.ariaExpanded==='true')||'');
  }
  const restoreLeft=read('left','');
  if(['files','hosts','transfers'].includes(restoreLeft)) $(restoreLeft+'-toggle')?.click();
  if(read('right',false)) $('history-toggle').click();
  new MutationObserver(savePanels).observe(main,{attributes:true,attributeFilter:['class']});
  for(const id of ['files','hosts','transfers'])$(id+'-toggle')?.addEventListener('click',savePanels);
  const defaults={fontFamily:terminalOptions.fontFamily,fontSize:13,lineHeight:1.3,cursorStyle:'bar'};
  function applyFont(v){
    const f=String(v.fontFamily||defaults.fontFamily).trim()||defaults.fontFamily;
    const font={fontFamily:f.slice(0,200),fontSize:Math.min(28,Math.max(9,+v.fontSize||13)),
      lineHeight:Math.min(2,Math.max(1,+v.lineHeight||1.3)),cursorStyle:['bar','block','underline'].includes(v.cursorStyle)?v.cursorStyle:'bar'};
    Object.assign(terminalOptions,font);save('font',font);
    for(const k in font)terminal.options[k]=font[k];
    requestAnimationFrame(resize);
  }
  applyFont(read('font',defaults));

  let dragged='';
  window.dragTab=(row,session)=>{
    row.draggable=true;
    row.ondragstart=e=>{window.draggingTab=true;dragged=session.session_id;e.dataTransfer.effectAllowed='move';e.dataTransfer.setData('application/bastionterm-tab',dragged);};
    row.ondragend=()=>{dragged='';window.draggingTab=false;row.classList.remove('moving');drawTabs(sessions);};
    row.ondragover=e=>{if(dragged&&dragged!==session.session_id){e.preventDefault();row.classList.add('moving');}};
    row.ondragleave=()=>row.classList.remove('moving');
    row.ondrop=async e=>{
      if(!dragged)return;
      e.preventDefault();row.classList.remove('moving');
      const from=dragged;dragged='';
      try{await settings('move',{session_id:from,target:session.session_id});}catch(e){message(e.message);}
    };
  };
  window.closeDetail=s=>{
    const r=s.risk||{},risk=window.fileRisks?.(s.session_id)||[];
    if(r.active)risk.push((s.agent_name||'Agent')+' 正在执行任务 '+r.active.slice(0,8));
    if(s.queue_depth)risk.push(s.queue_depth+' 项等待执行');
    if(r.transfer)risk.push('正在处理远端文件');
    if(r.manual)risk.push('手动输入或前台程序尚未结束');
    if(r.auth)risk.push('正在等待密码');
    return ['将断开此 SSH 会话并移除标签，保留已保存的连接配置。',...risk].join('\n');
  };
  const dialog=document.createElement('dialog'),body=localEl('div',''),nav=localEl('nav',''),error=localEl('p','');
  dialog.id='work-dialog';dialog.setAttribute('aria-labelledby','work-heading');
  const button=(title,fn)=>{
    const b=localEl('button',title);b.type='button';
    b.onclick=async()=>{error.textContent='';try{await fn();}catch(e){error.textContent=e.message;}};
    return b;
  };
  const heading=localEl('div',''),h=localEl('h2','终端工具');h.id='work-heading';heading.className='dialog-top';
  const x=button('×',()=>dialog.close());x.ariaLabel='关闭';heading.append(h,x);
  error.setAttribute('role','alert');dialog.append(heading,nav,body,error);document.body.append(dialog);
  let target={},epoch=0,view='',lastBridge;
  function show(page){
    ++epoch; view=page;
    if(!dialog.open){target=hostArgs();dialog.showModal();}
    body.replaceChildren();error.textContent='';
    for(const b of nav.children)b.classList.toggle('primary',b.dataset.pane===page);
    dialog.scrollTop=0;
    return epoch;
  }
  dialog.onclose=()=>{view='';++epoch;body.replaceChildren();terminal.focus();};
  function field(title,value='',hint=''){
    const label=localEl('label',title),i=document.createElement('input');
    i.value=value;i.placeholder=hint;i.autocomplete='off';i.spellcheck=false;
    label.append(i);body.append(label);return i;
  }
  function row(...parts){const d=localEl('div','');d.className='wb-row';d.append(...parts);body.append(d);return d;}
  const note=t=>body.append(localEl('p',t));
  function tab(){
    show('tabs');
    const s=sessions.find(v=>v.session_id===target.session_id);
    if(!s)return note('请先选择一个主机标签。');
    const a=field('短名称',s.tab_name||s.name,'留空恢复连接名称');a.maxLength=32;
    row(button('保存名称',async()=>{await settings('alias',{...target,name:a.value});dialog.close();}),
        button(s.pinned?'取消固定':'固定标签',async()=>{await settings('pin',{...target,pinned:!s.pinned});dialog.close();}));
    note('拖动标签可在同组内排序。短名称不影响原连接配置和 MCP 会话编号。');
  }
  function font(){
    show('font');
    const family=field('等宽字体',terminalOptions.fontFamily);
    const size=field('字号',terminalOptions.fontSize),height=field('行高',terminalOptions.lineHeight);
    const cursor=localEl('select','');cursor.ariaLabel='光标';
    for(const [id,title] of [['bar','竖线'],['block','方块'],['underline','下划线']])cursor.add(new Option(title,id,false,id===terminalOptions.cursorStyle));
    row(localEl('span','光标'),cursor);
    note('在终端用 Ctrl 或 ⌘ 配合 + / − / 0 调整字号。');
    row(button('应用',()=>{
      if(!(size.value>=9&&size.value<=28&&height.value>=1&&height.value<=2))throw Error('字号 9–28，行高 1–2');
      applyFont({fontSize:size.value,lineHeight:height.value,fontFamily:family.value,cursorStyle:cursor.value});dialog.close();
    }),button('恢复默认',()=>{applyFont(defaults);font();}));
  }
  function info(){
    show('info');
    const bridge=state.bridge||lastBridge||{};
    const stamp=ms=>ms?new Date(ms).toLocaleString():'—';
    dialog.dataset.signature=JSON.stringify(bridge);
    const duration=localEl('p','');body.append(duration);
    const tick=()=>{
      const q=state.quality||{};
      const elapsed=Math.max(0,Math.floor((q.ended_at||Date.now()/1000)-q.connected_at));
      duration.textContent='连接时长 '+(q.connected_at?[Math.floor(elapsed/3600),Math.floor(elapsed/60)%60,elapsed%60].map(x=>String(x).padStart(2,'0')).join(':'):'—')+' · 最近响应 '+stamp(q.last_response*1000);
    };
    tick();const timer=setInterval(()=>duration.isConnected?tick():clearInterval(timer),1000);
    if(state.quality?.reason)note('断线原因 · '+state.quality.reason);
    note((bridge.url||'')+'  ·  v'+(bridge.version||'—')+'  ·  '+(bridge.windows||0)+' 个窗口');
    if(!bridge.windows)note('请先打开终端窗口，再调用 MCP。');
    note('最近的 MCP 请求 · 仅保留本次运行的请求摘要');
    for(const e of bridge.requests||[]){
      const tab=sessions.find(s=>s.session_id===e.session_id);
      row(localEl('span',[stamp(e.at),e.agent,e.tool,e.status].join(' · ')),
        tab?button(tab.tab_name||tab.name,()=>{dialog.close();selectSession(tab.session_id);}):localEl('small',e.session_id?'已关闭':'全局'));
    }
    if(!bridge.requests?.length)note('尚无请求');
  }
  async function recipes(){
    const n=show('recipes');
    const result=await settings('read');if(n!==epoch)return;
    row(button('新建快捷命令',()=>edit({})),localEl('small','先预览，填入后按回车执行。'));
    let group=null;
    for(const r of result.recipes){
      if(group!==r.project){group=r.project;body.append(localEl('h3',group||'未分类'));}
      row(button(r.name,()=>preview(r)),localEl('code',r.command),button('编辑',()=>edit(r)));
    }
  }
  function edit(r){
    show('recipes');
    const project=field('项目',r.project),name=field('名称',r.name),command=field('命令',r.command,'systemctl status {{服务}}');
    note('参数用空格分隔，如 systemctl status {{服务}}。请勿保存密码或令牌。');
    const actions=row(button('保存',async()=>{
      await settings('save',{id:r.id,project:project.value,name:name.value,command:command.value});await recipes();
    }));
    if(r.id)actions.append(button('删除此命令',async()=>{await settings('remove',{id:r.id});await recipes();}));
    project.focus();
  }
  async function preview(r){
    const n=show('recipes'), {keys}=await settings('render',{command:r.command});
    if(n!==epoch)return;
    const fields=keys.map(k=>[k,field(k)]);
    const pre=localEl('pre','');body.append(pre);
    let current='',version=0;
    const can=()=>target.connection_id===state.connection_id&&target.session_id===activeSessionId&&state.manual_file_ready;
    const fill=button('填入终端',async()=>{
      const command=current, dest={...target};
      if(!command||!can()||actionPending)throw Error('请接管原标签并回到空闲提示符');
      fill.disabled=true;await inputQueue;
      if(n!==epoch||!can()||command!==current)return;
      try{await api('input',{...dest,data:command,require_idle:true});dialog.close();}finally{fill.disabled=!can();}
    });
    const copy=button('复制命令',async()=>{await navigator.clipboard.writeText(current);error.textContent='已复制';});
    row(fill,copy);note('人工接管并回到空闲提示符后可填入。确认后请按回车执行。');
    async function render(){
      const seq=++version;
      fill.disabled=copy.disabled=true;current='';pre.textContent='';
      const values=Object.fromEntries(fields.map(([k,i])=>[k,i.value]));
      try{
        const result=await settings('render',{command:r.command,values});
        if(n!==epoch||version!==seq)return;
        pre.textContent=current=result.command;copy.disabled=false;fill.disabled=!can();
      }catch(e){if(n===epoch&&version===seq)pre.textContent=e.message;}
    }
    for(const [,i] of fields)i.oninput=render;
    fields[0]?.[1]?.focus();await render();
  }
  for(const [pane,label,fn] of [['recipes','快捷命令',recipes],['tabs','标签',tab],['font','字体',font],['info','连接与 MCP',info]]){
    const b=button(label,fn);b.dataset.pane=pane;nav.append(b);
  }
  $('work-tools').onclick=()=>recipes().catch(e=>error.textContent=e.message);
  $('tab-prefs').onclick=()=>{$('task-dialog').close();tab();};
  $('tab-info').onclick=()=>{$('task-dialog').close();info();};

  const ghost=localEl('span','');ghost.id='terminal-ghost';ghost.ariaHidden='true';
  function update(){
    const b=terminal.buffer.active,screen=terminal.element?.querySelector('.xterm-screen');
    const hint=state.suggestion;
    ghost.hidden=!screen||!hint||state.state!=='manual'||state.waiting_for_password||b.type!=='normal'||b.viewportY!==b.baseY;
    if(ghost.hidden)return;
    if(ghost.parentNode!==screen)screen.append(ghost);
    ghost.textContent=hint.suffix;
    const height=screen.clientHeight/terminal.rows;
    Object.assign(ghost.style,{fontFamily:terminal.options.fontFamily,fontSize:terminal.options.fontSize+'px',lineHeight:height+'px',
      left:(b.cursorX*screen.clientWidth/terminal.cols)+'px',top:(b.cursorY*height)+'px'});
  }
  window.workScreen=t=>{
    t.onRender(update);t.onScroll(update);
    t.attachCustomKeyEventHandler(e=>{
      if(e.type!=='keydown'||e.isComposing||document.querySelector('dialog[open]'))return true;
      if(e.key==='ArrowRight'&&!e.shiftKey&&!e.altKey&&!e.ctrlKey&&!e.metaKey&&state.suggestion&&!ghost.hidden){
        e.preventDefault();const args={...hostArgs(),key:state.suggestion.key};
        state.suggestion=null;update();
        inputQueue=inputQueue.then(()=>api('complete',args)).catch(e=>message(e.message));return false;
      }
      return true;
    });
  };
  window.workScreen(terminal);
  window.refreshWork=()=>{
    if(state.bridge)lastBridge=state.bridge;
    if(activeSessionId&&activeSessionId!==read('active',''))save('active',activeSessionId);
    update();
    if(view==='info'&&dialog.open&&state.bridge&&JSON.stringify(state.bridge)!==dialog.dataset.signature){
      dialog.dataset.signature=JSON.stringify(state.bridge);info();
    }
  };
  document.addEventListener('keydown',e=>{
    if((e.metaKey||e.ctrlKey)&&!e.altKey&&['=','+','-','0'].includes(e.key)&&!document.querySelector('dialog[open]')&&$('terminal').contains(e.target)){
      e.preventDefault();e.stopImmediatePropagation();
      applyFont({...terminalOptions,fontSize:e.key==='0'?13:terminalOptions.fontSize+(e.key==='-'?-1:1)});
    }
  },true);
})();
