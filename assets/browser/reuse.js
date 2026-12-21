// Agent history is fetched from the current service only on explicit request.
// Manual keystrokes and selections are never recorded here.
(() => {
  function button(title, fn) {
    const el = localEl('button',title);
    el.type = 'button';
    el.onclick = e => { e.stopPropagation(); fn(); };
    return el;
  }
  function popup(id,title) {
    const dialog = document.createElement('dialog'), top = localEl('div','');
    dialog.id = id;
    dialog.className = 'reuse-dialog';
    const heading = localEl('h2',title);
    heading.id = id + '-title';
    dialog.setAttribute('aria-labelledby',heading.id);
    const close = button('×',()=>dialog.close());
    close.setAttribute('aria-label','关闭');
    top.className = 'dialog-top';
    top.append(heading,close);
    dialog.append(top);
    dialog.onclose = () => dialog.remove();
    document.body.append(dialog);
    return dialog;
  }
  const target = job => ({session_id:job.session_id,connection_id:job.connection_id});
  function current(job,screen) {
    return job.connection_id && activeSessionId === job.session_id && screen === terminal &&
      state.connection_id === job.connection_id;
  }
  function ready(job,screen) {
    return current(job,screen) && state.manual_file_ready && state.owner === 'human' &&
      state.state === 'manual' && !state.waiting_for_password && !state.file_operation && !actionPending;
  }
  function check(job,screen) {
    if (!current(job,screen)) throw Error('请切回原主机标签使用此命令。连接已改变时请重新查看历史。');
    if (!ready(job,screen)) throw Error('请先接管原终端，并回到空闲提示符。');
  }
  async function command(job) {
    const result = await api('job-command',{...target(job),id:job.id});
    return result.command;
  }
  async function fill(job,notify,search) {
    const screen = terminal;
    try {
      check(job,screen);
      const text = await command(job);
      if (search && !search.open) return;
      check(job,screen);
      if (!text || /[\x00-\x1f\x7f-\x9f\u2028\u2029]/.test(text))
        throw Error('只能填入不含控制字符的单行命令，请复制后核对。');
      const prompt = popup('reuse-confirm','填入命令');
      const detail = localEl('p',job.name + ' · 当前目录 ' + (state.cwd || '未知') +
        (job.cwd && job.cwd !== state.cwd ? '\n原命令目录 ' + job.cwd : ''));
      const preview = localEl('pre',text);
      const note = localEl('p','仅填入提示符，按回车才执行。');
      note.setAttribute('role','status');
      const insert = button('确认填入',async () => {
        insert.disabled = true;
        inputQueue = inputQueue.then(async () => {
          if (!prompt.open) return;
          check(job,screen);
          await api('input',{...target(job),data:text,require_idle:true});
          prompt.close();
          search?.close();
          if (current(job,screen)) screen.focus();
        }).catch(err=>{ note.textContent = err.message; insert.disabled = false; });
      });
      insert.className = 'primary';
      prompt.append(detail,preview,note,insert);
      prompt.showModal();
    } catch (err) { notify(err.message); }
  }
  function actions(row,job,notify,search) {
    const copy = button('复制命令',async () => {
      try {
        const text = await command(job);
        if (!row.isConnected || search && !search.open) return;
        await navigator.clipboard.writeText(text);
        notify('已复制命令');
      } catch (err) { notify(err.message); }
    });
    const insert = button('填入',()=>fill(job,notify,search));
    insert.title = '接管原主机后按预览填入，不自动执行';
    row.append(copy,insert);
  }
  window.reuseJob = (row,job) => actions(row,{...job,...hostArgs(),name:state.name},message);

  // Filter timestamps by local calendar day rather than UTC.
  const day = seconds => {
    const date = new Date(seconds * 1000);
    const two = n => String(n).padStart(2,'0');
    return [date.getFullYear(),two(date.getMonth()+1),two(date.getDate())].join('-');
  };
  const historyButton = button('检索',async () => {
    const dialog = popup('reuse-history','检索执行记录');
    const fields = localEl('div','');
    fields.className = 'reuse-fields';
    function field(label,type,id) {
      const wrap = localEl('label',label);
      const el = document.createElement(type === 'select' ? 'select' : 'input');
      if (type !== 'select') el.type = type;
      el.id = 'reuse-' + id;
      el.autocomplete = 'off';
      wrap.append(el);
      fields.append(wrap);
      return el;
    }
    const host = field('主机','select','host'), actor = field('执行者','select','actor');
    const date = field('本地日期','date','date'), keyword = field('关键词','search','keyword');
    keyword.placeholder = '命令或目录';
    const summary = localEl('p','正在读取执行记录…');
    const list = localEl('div','');
    list.id = 'reuse-results';
    const note = localEl('p','仅收录各标签最近的 Agent 命令，手动输入不收录。');
    note.setAttribute('role','status');
    const notify = text => note.textContent = text;
    dialog.append(fields,summary,list,note);
    dialog.showModal();
    keyword.focus();
    try {
      const {jobs} = await api('history');
      if (!dialog.open) return;
      host.add(new Option('全部主机',''));
      actor.add(new Option('全部执行者',''));
      const hosts = new Map(jobs.map(j=>[j.session_id,j.name]));
      for (const [id,name] of hosts) {
        const target = sessions.find(s=>s.session_id === id)?.target;
        host.add(new Option(name + (target ? ' · ' + target.host + ':' + target.port : ''),id));
      }
      for (const name of new Set(jobs.map(j=>j.agent_name || 'Agent'))) actor.add(new Option(name,name));
      function render() {
        const q = keyword.value.trim().toLocaleLowerCase();
        const filtered = jobs.filter(j =>
          (!host.value || host.value === j.session_id) &&
          (!actor.value || actor.value === (j.agent_name || 'Agent')) &&
          (!date.value || day(j.started_at) === date.value) &&
          (!q || (j.command + '\n' + (j.cwd || '')).toLocaleLowerCase().includes(q)));
        summary.textContent = '匹配 ' + filtered.length + ' / ' + jobs.length + ' 条';
        list.replaceChildren(...filtered.map(job => {
          const row = localEl('article','');
          row.className = 'job';
          const stamp = new Date(job.started_at * 1000).toLocaleString('zh-CN',{hour12:false});
          const outcome = job.exit_code != null ? 'EXIT ' + job.exit_code :
            ({running:'执行中',cancelled:'已取消',disconnected:'连接中断'}[job.status] || job.status);
          const head = localEl('small',[job.name,job.agent_name || 'Agent',stamp,outcome].join(' · '));
          const text = localEl('code',job.command);
          row.append(head,text);
          if (job.cwd) row.append(localEl('small',job.cwd));
          actions(row,job,notify,dialog);
          return row;
        }));
        list.scrollTop = 0;
      }
      fields.oninput = render;
      render();
    } catch (err) { summary.textContent = err.message; }
  });
  historyButton.id = 'history-search';
  historyButton.title = '检索各主机的 Agent 命令';
  $('job-count').before(historyButton);

  const handoff = button('选区交接',() => {
    const text = terminal.getSelection();
    if (!text.trim()) { message('请先在终端选中报错或文件路径。'); return; }
    const dialog = popup('selection-review','复制给 Agent');
    const details = state.target;
    const host = details ? details.user + '@' + details.host + ':' + details.port : '未知';
    const draft = document.createElement('textarea');
    draft.setAttribute('aria-label','交接说明');
    draft.spellcheck = false;
    draft.value = ['主机 ' + (state.name || '') + ' · ' + host,
      '工作目录 ' + (state.cwd || '未知'),'终端选区（仅供排查）',text].join('\n');
    const note = localEl('p','请先删除密码、令牌等敏感内容，确认后再复制。');
    note.setAttribute('role','status');
    const copy = button('复制交接说明',async () => {
      if (!draft.value.trim()) { note.textContent = '请先填写交接说明。'; return; }
      try {
        await navigator.clipboard.writeText(draft.value);
        dialog.close();
        message('已复制交接说明');
      } catch { note.textContent = '剪贴板不可用，请手动复制。'; draft.select(); }
    });
    copy.className = 'primary';
    dialog.append(draft,note,copy);
    dialog.showModal();
    draft.focus();
  });
  handoff.id = 'selection-handoff';
  handoff.title = '选中文本后补充主机与目录，检查后复制给 Agent';
  handoff.onmousedown = e => e.preventDefault();
  $('copy').after(handoff);
})();
