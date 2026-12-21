const $ = id => document.getElementById(id);
const token = document.querySelector('meta[name="terminal-token"]').content;
const terminalOptions = {cursorBlink:true, cursorStyle:'bar', fontFamily:document.documentElement.dataset.platform==='windows'?'"JetBrains Mono", Consolas, "Microsoft YaHei UI", monospace':'"SFMono-Regular", Menlo, Consolas, monospace', fontSize:13, lineHeight:1.3, scrollback:10000, allowProposedApi:true, disableStdin:true, theme:TerminalSkins.current().terminal};
let terminal, fit;
function createTerminal(){
  terminal?.dispose(); $('terminal').replaceChildren();
  terminal=new Terminal({...terminalOptions,theme:TerminalSkins.current().terminal});fit=new FitAddon.FitAddon();
  // The SSH session answers these queries once at receipt, including when several
  // windows display it. Replaying a transcript here must never send a second reply.
  for (const id of [{final:'n'}, {prefix:'?',final:'n'}, {final:'c'}, {prefix:'>',final:'c'},
    {intermediates:'$',final:'p'}, {prefix:'?',intermediates:'$',final:'p'}]) {
    terminal.parser.registerCsiHandler(id, () => true);
  }
  terminal.parser.registerDcsHandler({intermediates:'$', final:'q'}, () => true);
  // In bundled xterm 6, OSC color reports and keyboard/paste input share onData.
  // Keep local palette changes in xterm while the SSH broker supplies the sole reply.
  const core=terminal._core.coreService, send=core.triggerDataEvent.bind(core);
  core.triggerDataEvent=(data,userInput=false)=>{
    if(!userInput && /^\x1b\](?:4;\d+|10|11|12);rgb:[0-9a-f/]+\x1b\\$/i.test(data))return;
    send(data,userInput);
  };
  terminal.loadAddon(fit);terminal.open($('terminal'));fit.fit();terminal.onData(sendInput);registerPaths(terminal);window.workScreen?.(terminal);
}
let state = {}, actionPending = false, inputQueue = Promise.resolve(), historySignature = '', eventSource;
let profiles=[], sessions=[], activeSessionId='', tabsSignature='';
const reconnecting=new Set();
let reconnectFormPending=false;
let requestedSessionId=new URLSearchParams(location.search).get('session_id');
// An authenticated browser view renews a short UI lease. MCP credentials
// alone never authorize dispatch when all terminal windows are closed.
const windowId=crypto.randomUUID(), marks=new Map();
let heartbeat;
function pulse(open){
  fetch('/api/window',{method:'POST',headers:{'Content-Type':'application/json','X-Terminal-Token':token},
    body:JSON.stringify({window_id:windowId,open}),keepalive:!open}).catch(()=>{});
}
function resumePulse(){clearInterval(heartbeat);pulse(true);heartbeat=setInterval(()=>pulse(true),1400);}
window.addEventListener('pageshow',resumePulse);
window.addEventListener('pagehide',()=>{clearInterval(heartbeat);pulse(false);});
resumePulse();
const localEl=(tag,text)=>{const e=document.createElement(tag);e.textContent=text;return e;};
const hostArgs=()=>({session_id:activeSessionId,connection_id:state.connection_id});
function writeMarked(screen,next){
  if(next.truncated || state.connection_id && next.connection_id!==state.connection_id){
    screen.reset();marks.clear();
  }
  const jobs=next.jobs||[], data=next.data||'';
  for(const [id,m] of marks)if(!jobs.some(j=>j.id===id)){m.start?.dispose();m.end?.dispose();marks.delete(id);}
  if(!data)return;
  const chars=Array.from(data),base=next.offset-chars.length,events=[];
  for(const j of jobs) for(const key of ['start','end']){
    const off=j[key+'_offset'];
    if(Number.isInteger(off)&&off>=base&&off<=next.offset)events.push({pos:off-base,key,j});
  }
  let i=0;
  for(const {pos,key,j} of events.sort((a,b)=>a.pos-b.pos)){
    screen.write(chars.slice(i,pos).join(''),()=>{
      if(screen!==terminal)return;
      const m=marks.get(j.id)||{};
      m[key]?.dispose();m[key]=screen.registerMarker(0);m.cwd=j.cwd;marks.set(j.id,m);
    });
    i=pos;
  }
  if(i<chars.length)screen.write(chars.slice(i).join(''));
}
function registerPaths(t){
  marks.clear();
  t.registerLinkProvider({provideLinks(row,done){
    const buf=t.buffer.active, l=buf.getLine(row-1),links=[];
    if(!l)return done([]);
    const cells=[];let text='';
    for(let x=0;x<l.length;x++){
      const cell=l.getCell(x); if(!cell?.getWidth())continue;
      const s=cell.getChars()||' ';
      for(let i=0;i<s.length;i++)cells.push(x+1);
      text+=s;
    }
    cells.push(l.length+1);
    for(const hit of text.matchAll(/[^\s"'<>|()\[\]{}=,;]+/gu)){
      const token=hit[0], result=/^([^:]+?)(?::(\d+)(?::\d+)?)?:?$/u.exec(token);
      if(!result||/^[-$~]/.test(token)||!/[\p{L}_]/u.test(result[1]))continue;
      const [,path,line]=result;if(!path.includes('/')&&!(line&&path.includes('.')))continue;
      const task=[...marks.values()].find(m=>m.start?.line>=0&&m.start.line<=row-1&&m.end?.line>=row-1);
      const cwd=task?task.cwd:state.cwd,conn=state.connection_id;
      links.push({text:token,range:{start:{x:cells[hit.index],y:row},end:{x:cells[hit.index+token.length]-1,y:row}},
        activate:async()=>{
          if(t!==terminal||conn!==state.connection_id)return;
          try{if(document.fullscreenElement)await document.exitFullscreen();await window.revealRemotePath(path,cwd,line?Number(line):null);}
          catch(e){message(e.message);}
        }});
    }
    done(links);
  }});
}
function jobControls(row,job){
  const jump=()=>{
    const m=marks.get(job.id);
    if(!m?.start||m.start.line<0)return message('这段结果已移出终端缓存，可尝试单独复制。');
    terminal.scrollToLine(Math.max(0,m.start.line-1));
    terminal.selectLines(m.start.line,Math.max(m.start.line,m.end?.line??0));
  };
  row.onclick=()=>{if(!window.getSelection().toString())jump();};
  const locate=localEl('button','定位输出'),copy=localEl('button',job.exit_code?'复制报错':'复制结果');
  locate.onclick=e=>{e.stopPropagation();jump();};
  copy.onclick=async e=>{
    e.stopPropagation();
    try{
      const out=await api('job-result',{...hostArgs(),id:job.id});
      if(out.truncated)throw Error('完整结果已过期，请按行查看保留部分。');
      if(!out.output)throw Error('该任务没有输出。');
      await navigator.clipboard.writeText(out.output);message('已复制这条命令的输出');
    }catch(err){message(err.message);}
  };
  if(job.guidance?.action)row.append(localEl('div',job.guidance.action));
  row.append(locate,copy);
}
const reasons={password:'请在本机密码框中输入，切勿发送到聊天。',verification:'需要本机验证。请接管后输入，切勿发送到聊天。',confirmation:'请接管并在终端中确认。',human:'人工操作中。回到空闲提示符后可附言交还。',paused:'已暂停派发，前台任务继续运行。',busy:'前台任务执行中，可直接接管或暂停后续任务。',file:'文件操作占用当前终端，后续任务等待空闲。',queued:'等待终端空闲，按提交顺序执行。',ready:'终端空闲，可执行下一项。',disconnected:'请重连并核对结果，避免重复执行。'};
function fileProgress(t){
  const op={upload:'↑ 上传',download:'↓ 下载',write:'写入',list:'列目录',read:'读取'}[t.op];
  const info={queued:'排队中',running:t.total?Math.floor(100*t.bytes/t.total)+'% · '+t.bytes+'/'+t.total+' B':'进行中 · '+t.bytes+' B',completed:t.verified?'已校验 · '+t.bytes+' B':'已完成',failed:'失败',cancelled:'已取消',disconnected:'断开 · 核对结果'}[t.status];
  return op+' · '+info;
}
let taskSignature='';
function controlsA(connected){
  const tasks=state.agent_files||[],current=tasks.find(t=>t.status==='running')||tasks[0];
  const bar=$('agent-file-tasks');
  if(bar){
    bar.hidden=!current;
    bar.textContent=current?fileProgress(current)+' · '+current.path:'';
    bar.title=current?.path||'';bar.onclick=()=>openTasks();
  }
  $('show-tasks').textContent=current?.status==='running'?fileProgress(current):state.queue_depth?'队列 '+state.queue_depth:'任务';
  $('show-tasks').disabled=!activeSessionId;
  $('pause-agent').disabled=!connected||state.owner==='human'||actionPending;
  $('pause-agent').textContent=state.paused?'继续派发':'暂停派发';
  if(state.paused||['password','verification','confirmation'].includes(state.waiting_for))$('hint').textContent=reasons[state.waiting_for];
  if(state.owner==='human'&&['confirmation','verification'].includes(state.waiting_for))$('hint').textContent=state.waiting_for==='verification'?'请在本机验证，本条后续输出会隐藏':'等待回答 · 在终端输入或按 Ctrl C';
  if($('task-dialog').open)renderTasks();
}
function renderTasks(){
  const sig=JSON.stringify([hostArgs(),state.waiting_for,state.cwd,state.queue,state.handoff,state.agent_files]);
  if(taskSignature===sig)return;taskSignature=sig;
  const root=$('task-body'),args=hostArgs();
  root.replaceChildren(localEl('strong',(state.name||'')+' · '+(state.cwd||'')),localEl('p',reasons[state.waiting_for]||'正在同步终端'));
  if(state.handoff?.note)root.append(localEl('p','上次交还 · '+state.handoff.note));
  for(const [i,q] of (state.queue||[]).entries())root.append(localEl('p',(i+1)+'   '+q.agent_name+' · '+(q.kind==='file'?'文件操作':'终端命令')));
  for(const t of state.agent_files||[]){
    const e=document.createElement('section');
    e.append(localEl('strong',t.agent_name+'   ·   '+fileProgress(t)),localEl('div',t.path));
    if(t.error)e.append(localEl('p',t.error+' '+(t.guidance?.action||'')));
    const active=['queued','running'].includes(t.status);
    if(active||t.has_diff){
      const btn=localEl('button',active?'取消任务':'查看差异');
      btn.onclick=async()=>{
        try{
          if(e.querySelector('pre')){e.querySelector('pre').remove();btn.textContent='查看差异';return;}
          const view=await api('file-task',{...args,id:t.id,cancel:active});
          if(!active){e.append(localEl('pre',view.diff||'暂无差异'));btn.textContent='收起差异';}
        }catch(err){e.append(localEl('p',err.message));}
      };e.append(btn);
    }
    root.append(e);
  }
}
function openTasks(){renderTasks();$('task-dialog').showModal();}
$('show-tasks').onclick=openTasks;
$('pause-agent').onclick=()=>control('pause',{paused:!state.paused});
$('close-tasks').onclick=()=>$('task-dialog').close();
$('handoff-form').onsubmit=async e=>{
  e.preventDefault();
  const d=$('handoff-dialog');d.close();
  if(state.connection_id===d.dataset.connection)await control('release',{note:$('handoff-note').value.trim()});
  else message('连接已经改变，请重新核对。');
  $('handoff-note').value='';
};
$('cancel-handoff').onclick=()=>$('handoff-dialog').close();
function notifyTasks(next){
  if(!('Notification'in window)||Notification.permission!=='granted'||localStorage.btNotices!=='yes')return;
  for(const s of next){
    const old=sessions.find(p=>p.session_id===s.session_id);if(!old)continue;
    let body;
    if(old.waiting_for!==s.waiting_for&&['password','verification','confirmation'].includes(s.waiting_for))body='终端等待人工处理';
    else if(s.state==='disconnected'&&old.state!=='disconnected')body='连接已断开，请核对状态';
    else if(s.last_file&&old.last_file?.id!==s.last_file.id&&old.connection_id===s.connection_id)
      body=s.last_file.status==='failed'?'文件任务失败，请查看详情':s.last_file.status==='completed'&&localStorage.btSuccess==='yes'?'文件任务已完成':null;
    else if(s.last_finished&&s.last_finished.status!=='cancelled'&&old.last_finished?.id!==s.last_finished.id&&old.connection_id===s.connection_id)
      body=!s.last_finished.ok?'命令未成功，请查看记录':localStorage.btSuccess==='yes'?'命令已完成':null;
    if(!body)continue;
    try{const n=new Notification('BastionTerm',{body,tag:s.session_id});
      n.onclick=()=>{window.focus();if(!document.querySelector('dialog[open]')&&sessions.some(t=>t.connection_id===s.connection_id))selectSession(s.session_id);n.close();};
    }catch{}
  }
}
function notifyUI(){
  $('notify-task').textContent=localStorage.btNotices==='yes'?'关闭网页通知':'启用网页通知';
  $('notify-success').checked=localStorage.btSuccess==='yes';
}
$('notify-task').onclick=async()=>{
  if(!('Notification'in window))return;
  localStorage.btNotices=localStorage.btNotices!=='yes'&&await Notification.requestPermission()==='granted'?'yes':'no';notifyUI();
};
$('notify-success').onchange=e=>localStorage.btSuccess=e.target.checked?'yes':'no';
notifyUI();

function message(text=''){ $('message').textContent=text; }
function confirmAction(title, detail, label){
  const dialog=$('confirm-dialog');
  if(dialog.open)return Promise.resolve(false);
  $('confirm-title').textContent=title;$('confirm-detail').textContent=detail;
  $('confirm-accept').textContent=label;dialog.returnValue='cancel';
  return new Promise(resolve=>{
    dialog.addEventListener('close',()=>resolve(dialog.returnValue==='confirm'),{once:true});
    dialog.showModal();$('confirm-cancel').focus();
  });
}
async function api(action, data={}){
  const response = await fetch('/api/'+action,{method:'POST',headers:{'Content-Type':'application/json','X-Terminal-Token':token},body:JSON.stringify(data)});
  const value=await response.json(); if(!response.ok) throw new Error([value.error||'操作失败',value.guidance?.action].filter(Boolean).join(' · ')); return value;
}
const sudoDialog=$('sudo-dialog'), sudoInput=$('sudo-password');
let sudoRequest=null;
function syncSudo(){
  const prompt=state.sudo_prompt;
  if(sudoRequest && sudoRequest.prompt_id!==prompt?.id){
    const submitted=sudoRequest.pending;
    sudoRequest=null;sudoInput.value='';sudoDialog.close();
    // Do not return unsubmitted keystrokes to the shell after a timeout.
    if(!submitted)terminal.blur();
  }
  if(!prompt || sudoRequest || document.querySelector('dialog[open]'))return;
  sudoRequest={session_id:activeSessionId, connection_id:state.connection_id, prompt_id:prompt.id};
  $('sudo-target').textContent=state.name+'  ·  '+prompt.user+'  ·  '+state.target.host+':'+state.target.port;
  $('sudo-command').textContent=prompt.command ? prompt.agent_name+' ❯ '+prompt.command : '你在当前终端输入的 sudo 命令';
  $('sudo-message').textContent=prompt.retry?'sudo 再次请求认证，请重新输入密码。':'仅发送到当前 SSH 终端，垒桥不会保存密码。';
  sudoInput.value='';sudoInput.disabled=false;
  $('sudo-send').disabled=false;
  sudoDialog.showModal();sudoInput.focus();
}
async function answerSudo(cancel){
  const request=sudoRequest;
  if(!request || request.pending || request.prompt_id!==state.sudo_prompt?.id)return;
  const args={...request,cancel};
  if(!cancel)args.password=sudoInput.value;
  request.pending=true;sudoInput.value='';sudoInput.disabled=true;$('sudo-send').disabled=true;
  try{await api('sudo-reply',args);}
  catch(error){
    if(request!==sudoRequest)return;
    request.pending=false;sudoInput.disabled=false;$('sudo-send').disabled=false;
    $('sudo-message').textContent=error.message;sudoInput.focus();
  }
}
$('sudo-form').onsubmit=e=>{e.preventDefault();answerSudo(false);};
$('sudo-cancel').onclick=$('sudo-close').onclick=()=>answerSudo(true);
sudoDialog.oncancel=e=>{e.preventDefault();answerSudo(true);};
document.addEventListener('close',syncSudo,true);
function setControls(){
  syncSudo();
  const pending=actionPending || state.waiting_for_password || reconnecting.has(activeSessionId);
  const manual = state.owner==='human' && state.state==='manual';
  const connected = ['ready','busy','manual','synchronizing'].includes(state.state);
  $('takeover').hidden=state.owner==='human'; $('release').hidden=state.owner!=='human';
  $('takeover').disabled=!connected || pending; $('release').disabled=!manual || pending || !state.can_release;
  terminal.options.disableStdin=!manual || pending;
  for(const id of ['ctrlc','escape','tab']) $(id).disabled=!manual || pending;
  $('owner').textContent=manual?'你正在操作':(state.agent_name||'Agent 操作');
  $('owner').classList.toggle('manual',manual); $('mode-dot').classList.toggle('manual',manual);
  $('hint').textContent=manual?'可直接输入 · 交还前请退出全屏程序':state.state==='disconnected'?'SSH 已断开 · 点击标签 ↻ 重连':state.file_operation?'文件操作中':state.state==='busy'?'Agent 正在执行 · 实时输出':state.state==='synchronizing'?'正在同步终端…':'观察模式 · 点击接管后可输入';
  $('connection').textContent=connected?'SSH 已连接':state.state==='connecting'?'SSH 登录中…':'SSH 未连接';
  $('connection-dot').classList.toggle('online',connected);
  $('route').textContent='尚未连接';$('terminal-title').textContent='SSH';
  if(state.target){
    const host=state.target.host.includes(':')?'['+state.target.host+']':state.target.host;
    $('route').textContent=`${host}:${state.target.port}`;
    $('route').title=`${state.target.user}@${host}:${state.target.port}`;
    $('terminal-title').textContent=`SSH · ${state.target.user}`;
  }
  controlsA(connected);syncProfileUI();window.refreshWork?.();
}
function drawJobs(jobs=[]){
  const signature=JSON.stringify(jobs); if(signature===historySignature)return; historySignature=signature;
  $('job-count').textContent=jobs.length; if(!jobs.length){$('jobs').replaceChildren();return;}
  $('jobs').replaceChildren(...jobs.map(job=>{
    const row=document.createElement('div'); row.className='job';
    const top=document.createElement('div');top.className='job-top';
    const stamp=document.createElement('span');stamp.textContent=job.started_at?new Date(job.started_at*1000).toLocaleTimeString('zh-CN',{hour12:false}):'—';
    const status=document.createElement('span');status.className=job.status==='running'?'running':job.exit_code===0?'success':'failed';
    status.textContent=job.status==='cancelled'?'已取消':job.status==='running'?'● 执行中':job.status==='disconnected'?'连接中断':`EXIT ${job.exit_code}`;
    const cmd=document.createElement('code');cmd.textContent=job.command;cmd.title=job.command;
    stamp.textContent+=' · '+(job.agent_name||'Agent');
    top.append(stamp,status);row.append(top,cmd);jobControls(row,job);window.reuseJob?.(row,job);return row;
  }));
}
function drawTabs(next){
  sessions=next;
  if(window.draggingTab)return;
  // Output and response timestamps change without affecting the tab strip.
  const tabs=sessions.map(s=>[s.session_id,s.connection_id,s.name,s.tab_name,s.target,s.state,s.pinned,s.owner,
    s.waiting_for,s.waiting_for_password,s.paused,s.queue_depth,s.file_operation,s.risk]);
  const signature=JSON.stringify([activeSessionId,tabs,[...reconnecting]]);if(signature===tabsSignature)return;tabsSignature=signature;
  $('session-tabs').replaceChildren(...sessions.map(session=>{
    const row=document.createElement('div');row.className=`session-tab ${session.state}${session.session_id===activeSessionId?' active':''}`;
    const button=document.createElement('button');button.type='button';button.setAttribute('role','tab');
    button.setAttribute('aria-selected',String(session.session_id===activeSessionId));button.setAttribute('aria-controls','session-terminal');
    button.title=`${session.target.user}@${session.target.host}:${session.target.port}`;
    const name=document.createElement('span');name.className='tab-name';name.textContent=(session.pinned?'★ ':'')+(session.tab_name||session.name);
    window.dragTab?.(row,session);
    const status=document.createElement('span');status.className='tab-state';status.textContent=reconnecting.has(session.session_id)?'重连中…':session.waiting_for_password?'等待密码':session.state==='disconnected'?'已断开':session.waiting_for==='verification'?'等待验证':session.waiting_for==='confirmation'?'等待确认':session.owner==='human'?'人工操作':session.paused?'已暂停':session.queue_depth?'等待空闲':session.file_operation?'文件操作':({ready:'就绪',busy:'执行中',connecting:'连接中',synchronizing:'同步中',disconnected:'已断开'}[session.state]||session.state);
    button.append(name,status);button.onclick=()=>session.session_id===activeSessionId?openTasks():selectSession(session.session_id);
    const reconnect=document.createElement('button');reconnect.type='button';reconnect.className='reconnect-session';reconnect.textContent='↻';
    reconnect.setAttribute('aria-label',`重连 ${session.name}`);
    reconnect.disabled=session.state!=='disconnected' || reconnecting.has(session.session_id);
    reconnect.title=reconnecting.has(session.session_id)?'正在重新连接…':session.state==='disconnected'?'重新连接此 SSH 主机':'仅在 SSH 断开后可重连';
    reconnect.onclick=()=>reconnectSession(session);
    const close=document.createElement('button');close.type='button';close.className='close-session';close.textContent='×';close.title='关闭此 SSH 会话';close.setAttribute('aria-label',`关闭 ${session.name}`);
    close.onclick=async()=>{
      if(actionPending || reconnecting.has(session.session_id))return;
      if(!await confirmAction(`关闭“${session.name}”？`,window.closeDetail(session),'关闭会话'))return;
      if(actionPending || reconnecting.has(session.session_id))return;
      actionPending=true;setControls();
      try{await inputQueue;await api('close-session',{session_id:session.session_id,connection_id:session.connection_id,risk:session.risk});
        drawTabs(sessions.filter(s=>s.session_id!==session.session_id));
        if(activeSessionId===session.session_id)selectSession(sessions[0]?.session_id||'');
      }catch(error){message(error.message);}finally{actionPending=false;setControls();}
    };
    close.disabled=reconnecting.has(session.session_id);
    row.append(button,reconnect,close);return row;
  }));
}
async function reconnectSession(session){
  const id=session.session_id;
  if(actionPending || reconnecting.has(id) || session.state!=='disconnected')return;
  reconnecting.add(id);drawTabs(sessions);setControls();
  try{
    const result=await api('reconnect',{session_id:id,connection_id:session.connection_id});
    if(result.needs_credentials){
      if($('login').open || reconnectFormPending){message(`“${session.name}”需要登录凭据，请先完成当前连接配置，再点此标签重连。`);return;}
      reconnectFormPending=true;
      try{
      await loadProfiles(result.profile_id||'');
      const profile=profiles.find(p=>p.id===result.profile_id && ['host','port','user'].every(k=>String(p[k])===String(result.target[k])));
      fillProfile(profile||null);
      for(const key of ['host','port','user'])form.elements[key].value=result.target[key];
      form.elements.name.value=result.name||profile?.name||'';
      $('login-error').textContent='请检查登录凭据后重新连接。重连会创建新 shell，不会重放旧命令。';
      $('login').showModal();form.elements.password.focus();
      }finally{reconnectFormPending=false;}
    }else{
      drawTabs(sessions.map(s=>s.session_id===id?{...s,...result}:s));
      if(activeSessionId===id){state={...state,...result};setControls();resize();message('SSH 已重新连接；使用新 shell，旧命令不会重放。');}
    }
  }catch(error){message(`“${session.name}”重连失败：${error.message}`);}
  finally{reconnecting.delete(id);drawTabs(sessions);setControls();}
}
let searchAnchor = null;
function openSearch(){
  $('search-bar').hidden=false;
  $('search-output').focus();
  $('search-output').select();
}
function closeSearch(){
  if($('search-bar').hidden)return;
  $('search-bar').hidden=true;
  $('search-output').value='';
  $('search-count').textContent='';
  searchAnchor=null;
  terminal.clearSelection();
  terminal.focus();
}
function findOutput(reverse=false){
  const query=$('search-output').value.toLowerCase();
  const buffer=terminal.buffer.active;
  let first, last, chosen, count=0;
  let text='', cells=[];
  if(query){
    for(let row=0;row<buffer.length;row++){
      const line=buffer.getLine(row);
      for(let col=0;col<line.length;col++){
        const cell=line.getCell(col);
        if(!cell || cell.getWidth()===0)continue;
        if(col===line.length-1 && !cell.getChars() && buffer.getLine(row+1)?.isWrapped
            && buffer.getLine(row+1).getCell(0)?.getWidth()===2)continue;
        const start=row*terminal.cols+col;
        const chars=(cell.getChars() || ' ').toLowerCase();
        for(let j=0;j<chars.length;j++)cells.push(start);
        text+=chars;
      }
      if(buffer.getLine(row+1)?.isWrapped)continue;
      text=text.trimEnd();
      for(let i=text.indexOf(query);i>=0;i=text.indexOf(query,i+query.length)){
        const start=cells[i], end=cells[i+query.length-1];
        const width=buffer.getLine(Math.floor(end/terminal.cols)).getCell(end%terminal.cols).getWidth();
        last={start,length:end-start+width,index:++count};
        first??=last;
        if(searchAnchor!==null && (reverse ? start<searchAnchor : !chosen && start>searchAnchor))chosen=last;
      }
      text=''; cells=[];
    }
  }
  chosen??=(reverse || searchAnchor===null)?last:first;
  searchAnchor=chosen?.start??null;
  $('search-count').textContent=query?(chosen?.index??0)+'/'+count:'';
  terminal.clearSelection();
  if(chosen){
    const row=Math.floor(chosen.start/terminal.cols);
    terminal.scrollToLine(Math.max(0,row-Math.floor(terminal.rows/2)));
    terminal.select(chosen.start%terminal.cols,row,chosen.length);
  }
  $('search-output').focus();
}
$('find').onclick=openSearch;
$('search-next').onclick=()=>findOutput();
$('search-prev').onclick=()=>findOutput(true);
$('search-close').onclick=closeSearch;
$('search-output').oninput=()=>{searchAnchor=null;findOutput();};
document.addEventListener('keydown',event=>{
  if(event.isComposing || document.querySelector('dialog[open]'))return;
  if(event.key.toLowerCase()==='f' && (event.metaKey || event.ctrlKey && event.shiftKey))openSearch();
  else if(event.key==='Escape' && !$('search-bar').hidden)closeSearch();
  else if(event.key==='Enter' && event.target===$('search-output'))findOutput(event.shiftKey);
  else return;
  event.preventDefault();
  event.stopPropagation();
},true);
$('terminal').addEventListener('paste',async event=>{
  const text=event.clipboardData?.getData('text/plain');
  if(!text || !/[\x00-\x08\x0a-\x1f\x7f-\x9f]/.test(text))return;
  event.stopImmediatePropagation();
  event.preventDefault();
  if(state.state!=='manual' || actionPending)return;
  const screen=terminal, connection=state.connection_id;
  const lines=text.split(/\r\n?|\n/).length;
  const approved=await confirmAction('粘贴 '+lines+' 行到当前终端？','内容包含换行或控制字符，粘贴后可能立即执行命令。','确认粘贴');
  if(screen!==terminal || connection!==state.connection_id || state.state!=='manual' || actionPending)return;
  if(approved)screen.paste(text);
  screen.focus();
},true);
function selectSession(id){
  closeSearch();resetFilePanel();eventSource?.close();activeSessionId=id;state=sessions.find(s=>s.session_id===id)||{};
  historySignature='';drawJobs([]);message();createTerminal();setControls();drawTabs(sessions);
  const url=new URL(location.href);if(id)url.searchParams.set('session_id',id);else url.searchParams.delete('session_id');history.replaceState(null,'',url);
  connectEvents();resize();
}
function connectEvents(){
  const selected=activeSessionId, screen=terminal;
  const source=new EventSource('/api/events?token='+encodeURIComponent(token)+'&session_id='+encodeURIComponent(selected));eventSource=source;
  source.onopen=()=>{if(source===eventSource){screen.reset();marks.clear();}};
  source.onmessage=event=>{
    if(source!==eventSource)return;
    const next=JSON.parse(event.data);notifyTasks(next.sessions||[]);drawTabs(next.sessions||[]);
    if(!selected && sessions.length){const id=sessions.find(s=>s.session_id===requestedSessionId)?.session_id||sessions[0].session_id;requestedSessionId=null;selectSession(id);return;}
    if(selected && !sessions.some(s=>s.session_id===selected)){selectSession(sessions[0]?.session_id||'');return;}
    if(next.error){state=next;setControls();message('会话服务暂不可用：'+next.error);return;}
    writeMarked(screen,next);
    state=next;setControls();drawJobs(next.jobs);syncFileTarget();
  };
  source.onerror=()=>{
    if(source!==eventSource)return;
    state={};setControls();$('connection').textContent='页面连接中断 · 自动重连中';
    fetch('/').then(response=>response.text()).then(html=>{
      const fresh=new DOMParser().parseFromString(html,'text/html').querySelector('meta[name="terminal-token"]')?.content;
      if(fresh && fresh!==token)location.reload();
    }).catch(()=>{});
  };
}
async function control(action,extra={}){
  const args=hostArgs();
  if(actionPending || !activeSessionId)return;const selected=activeSessionId;actionPending=true;setControls();message();
  try{await inputQueue;const result=await api(action,{...args,...extra,skin:TerminalSkins.current().id});if(activeSessionId===selected){state=result;setControls();terminal.focus();await resize();}}
  catch(error){message(error.message);}
  finally{actionPending=false;setControls();}
}
function sendInput(data){
  if(state.owner!=='human' || state.state!=='manual' || state.waiting_for_password || actionPending)return;
  // Preserve keyboard/paste ordering; paste and keyboard input share this queue.
  const selected=activeSessionId, connection_id=state.connection_id;const chars=Array.from(data);
  inputQueue=inputQueue.then(async()=>{
    for(let i=0;i<chars.length;i+=2048){
      const chunk=chars.slice(i,i+2048).join('');
      await api('input',{session_id:selected,connection_id,data:chunk});
    }
  }).catch(error=>message(error.message));
}
$('takeover').onclick=()=>control('takeover');$('release').onclick=()=>{
  $('handoff-note').value='';$('handoff-dialog').dataset.connection=state.connection_id;
  $('handoff-dialog').showModal();$('handoff-note').focus();
};
$('ctrlc').onclick=()=>{sendInput('\x03');terminal.focus();};$('escape').onclick=()=>{sendInput('\x1b');terminal.focus();};$('tab').onclick=()=>{sendInput('\t');terminal.focus();};
$('clear').onclick=()=>{terminal.clear();marks.clear();terminal.focus();};
$('copy').onclick=async()=>{
  let text=terminal.getSelection();
  if(!text){const buffer=terminal.buffer.active;const lines=[];for(let n=buffer.viewportY;n<Math.min(buffer.length,buffer.viewportY+terminal.rows);n++)lines.push(buffer.getLine(n).translateToString(true));text=lines.join('\n');}
  try{await navigator.clipboard.writeText(text);message('已复制终端内容。');}catch{message('请先选择终端文本，再按系统复制快捷键。');}
};
$('fullscreen').onclick=()=>document.fullscreenElement?document.exitFullscreen():document.querySelector('.terminal-shell').requestFullscreen();
$('history-toggle').onclick=()=>{
  const open=$('history-toggle').getAttribute('aria-expanded')!=='true';
  document.querySelector('main').classList.toggle('history-open',open);
  $('history-panel').hidden=!open;
  $('history-toggle').setAttribute('aria-expanded',String(open));
  const label=open?'折叠执行记录':'展开执行记录';
  $('history-toggle').setAttribute('aria-label',label);$('history-toggle').title=label;
  $('history-toggle').textContent=open?'▸':'◂';
  requestAnimationFrame(resize);
};
async function resize(){fit.fit();$('geometry').textContent=`${terminal.cols} × ${terminal.rows}`;try{if(activeSessionId)await api('resize',{...hostArgs(),cols:terminal.cols,rows:terminal.rows});}catch{}}
let resizeTimer; new ResizeObserver(()=>{clearTimeout(resizeTimer);resizeTimer=setTimeout(resize,120);}).observe($('terminal'));
const form=$('login-form');
function selectedProfile(){return profiles.find(p=>p.id===$('profile-select').value);}
function matchesTarget(profile){
  return profile && ['host','port','user','key_path'].every(key=>String(profile[key]??'')===form.elements[key].value.trim());
}
function syncProfileUI(){
  const saved=selectedProfile();
  const reusable=saved?.has_password && matchesTarget(saved);
  const usingKey=!!form.elements.key_path.value.trim();
  $('auth-label').textContent=usingKey?'私钥口令':'密码';
  form.elements.password.placeholder=reusable?'已保存，留空沿用':usingKey?'未加密的私钥可留空':'输入 SSH 密码';
  $('password-status').textContent=reusable?'凭据已保存在本机，留空沿用。':'勾选保存后，密码或口令将以明文保存在本机。';
  const connected=state.state && state.state!=='disconnected' && state.state!=='unavailable';
  $('profile-session-note').textContent='连接新主机会打开独立标签页；已有主机保持连接和控制权。';
  $('connect-profile').disabled=actionPending;
  $('save-profile').disabled=!form.elements.save_profile.checked || actionPending;
  $('delete-profile').disabled=!saved || actionPending;
  $('new-profile').disabled=actionPending;
  $('profile-select').disabled=actionPending;
  form.elements.remember_password.disabled=!form.elements.save_profile.checked || actionPending;
}
function fillProfile(profile){
  window.fillHostFields?.(profile);
  $('profile-select').value=profile?.id || '';
  for(const key of ['name','host','port','user','key_path'])form.elements[key].value=profile?.[key] ?? ({name:'',host:'',port:22,user:'',key_path:''}[key]);
  form.elements.password.value='';form.elements.save_profile.checked=true;
  form.elements.remember_password.checked=profile?profile.has_password:true;
  $('login-error').textContent='';syncProfileUI();
}
async function loadProfiles(selected){
  const result=await api('profiles');profiles=result.profiles;
  $('profile-select').replaceChildren(new Option('新建连接',''),...profiles.map(p=>new Option(p.name,p.id)));
  const chosen=selected===undefined?result.default_id:selected;
  const profile=profiles.find(p=>p.id===chosen);
  if(profile)fillProfile(profile);else if(selected==='')fillProfile(null);else syncProfileUI();
}
$('connection-settings').onclick=async()=>{
  if(actionPending || reconnectFormPending)return;actionPending=true;setControls();
  try{await loadProfiles();$('login').showModal();}catch(error){message(error.message);}
  finally{actionPending=false;setControls();}
};
$('close-settings').onclick=()=>{$('login').close();form.elements.password.value='';};
$('new-profile').onclick=()=>fillProfile(null);
$('profile-select').onchange=()=>fillProfile(selectedProfile());
form.elements.key_path.addEventListener('input',()=>{
  form.elements.password.value='';
  form.elements.remember_password.checked=false;
});
form.addEventListener('input',syncProfileUI);
$('delete-profile').onclick=async()=>{
  const profile=selectedProfile();if(!profile || actionPending)return;
  if(!await confirmAction(`删除“${profile.name}”？`,'将删除此连接配置及其已保存密码，当前 SSH 会话不受影响。','删除配置'))return;
  if(actionPending)return;actionPending=true;setControls();
  try{await api('profile-delete',{id:profile.id});await loadProfiles();if(!profiles.length)fillProfile(null);$('login-error').textContent='已删除连接配置。';}
  catch(error){$('login-error').textContent=error.message;}
  finally{actionPending=false;setControls();}
};
form.onsubmit=async event=>{
  event.preventDefault();if(actionPending)return;
  const intent=event.submitter?.value || 'connect';
  const fields=Object.fromEntries(new FormData(form));
  fields.remember_password=form.elements.remember_password.checked;
  fields.favorite=form.elements.favorite?.checked ?? !!selectedProfile()?.favorite;
  const save=form.elements.save_profile.checked;
  const saved=selectedProfile();
  actionPending=true;setControls();$('login-error').textContent='';
  try{
    let profile;
    if(save){profile=await api('profile-save',fields);await loadProfiles(profile.id);}
    if(intent==='save'){
      $('login-error').textContent=profile.has_password?'已保存连接配置和凭据。':'已保存连接配置。';
    }else{
      $('connect-profile').textContent='连接中…';
      const useProfile=profile || (matchesTarget(saved)?saved:null);
      const connected=await api('connect',useProfile?{profile_id:useProfile.id,password:fields.password}:fields);
      if(!sessions.some(s=>s.session_id===connected.session_id))sessions.push(connected);
      $('login').close();selectSession(connected.session_id);
    }
  }catch(error){$('login-error').textContent=error.message;}
  finally{form.elements.password.value='';fields.password='';actionPending=false;$('connect-profile').textContent='连接远端';setControls();}
};
$('login').addEventListener('close',()=>{form.elements.password.value='';});
$('add-session').onclick=()=>$('connection-settings').click();
window.addEventListener('pagehide',()=>eventSource?.close());
window.addEventListener('pageshow',e=>{if(e.persisted)connectEvents();});
createTerminal();
$('connection-settings').disabled=true;
const fontReady=document.documentElement.dataset.platform==='windows'
  ? Promise.all([document.fonts.load('13px "JetBrains Mono"'),document.fonts.load('bold 13px "JetBrains Mono"')]).catch(()=>message('JetBrains Mono 加载失败，暂时使用系统等宽字体。'))
  : Promise.resolve();
fontReady.then(()=>{
  // Recreate before opening any stream, so xterm measures the bundled font.
  createTerminal();
  loadProfiles().catch(error=>message(error.message)).finally(()=>{$('connection-settings').disabled=false;connectEvents();resize();});
});

if(document.body.dataset.desktop==='true'){
  $('desktop-settings').hidden=false;let desktopInfo;
  async function loadDesktopInfo(){
    desktopInfo=await api('desktop-info');
    $('app-version').textContent='v'+desktopInfo.version;
    $('app-version').title='当前后台版本 '+desktopInfo.version;
    $('app-version').hidden=false;
    return desktopInfo;
  }
  loadDesktopInfo().catch(()=>{});
  function showConfig(){$('desktop-config').value=JSON.stringify(desktopInfo[$('desktop-client').value],null,2);}
  $('desktop-settings').onclick=async()=>{try{await loadDesktopInfo();$('desktop-data').textContent='数据目录：'+desktopInfo.data_dir;showConfig();$('desktop-dialog').showModal();}catch(error){message(error.message);}};
  $('desktop-client').onchange=showConfig;
  $('close-desktop').onclick=()=>$('desktop-dialog').close();
  $('copy-desktop').onclick=async()=>{try{await navigator.clipboard.writeText($('desktop-config').value);$('desktop-note').textContent='模板已复制。请在桌面端「MCP 设置」中选中相应 Agent，再复制完整配置。';}catch{$('desktop-config').select();document.execCommand('copy');}};
}

function applyTerminalTheme(){
  const skin=TerminalSkins.current();
  terminal.options.theme=skin.terminal;
  if(activeSessionId)api('terminal-theme',{session_id:activeSessionId,skin:skin.id}).catch(e=>message(e.message));
}
for(const skin of TerminalSkins.all){
  const card=document.createElement('button');card.className='skin-card';card.type='button';card.dataset.skin=skin.id;
  for(const [name,value] of Object.entries(skin.ui))card.style.setProperty('--'+name,value);
  card.setAttribute('aria-label',skin.name+' · '+skin.description);
  card.innerHTML='<span class="skin-preview"><b>demo ~ ❯</b> hostname<br>ai-server <em>● ready</em></span><span class="skin-caption"></span>';
  const label=document.createElement('span');label.textContent=skin.name;
  const detail=document.createElement('small');detail.textContent=skin.description;
  card.querySelector('.skin-caption').append(label,detail);
  card.onclick=()=>{const saved=TerminalSkins.apply(skin.id);applyTerminalTheme();syncSkins();$('skin-note').textContent=saved?'已应用「'+skin.name+'」，下次打开自动沿用。':'已应用「'+skin.name+'」。当前浏览器无法保存偏好。';};
  $('skin-grid').append(card);
}
function syncSkins(){for(const card of $('skin-grid').children)card.setAttribute('aria-pressed',String(card.dataset.skin===TerminalSkins.current().id));}
syncSkins();
$('skin-settings').onclick=()=>$('skin-dialog').showModal();
$('close-skin').onclick=()=>$('skin-dialog').close();
window.addEventListener('storage',event=>{if(event.key===TerminalSkins.key){TerminalSkins.apply(event.newValue,false);applyTerminalTheme();syncSkins();}});
