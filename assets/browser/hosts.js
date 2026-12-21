// Saved host directory and portable profiles. The active login form owns its
// own copy of the list, so refreshing this panel cannot reset typed credentials.
(() => {
  const panel = $('hosts-panel');
  let entries = [], filter = 'all', revision = 0, formVersion = 0;
  const collapsed = new Set();
  function el(tag, cls, text) {
    const node = document.createElement(tag);
    if (cls) node.className = cls;
    if (text != null) node.textContent = text;
    return node;
  }
  function button(label, title, action, cls) {
    const node = el('button', cls, label);
    node.type = 'button';
    node.title = title;
    node.setAttribute('aria-label', title);
    node.onclick = async () => {
      try { await action(); }
      catch (e) { status.textContent = e.message; }
    };
    return node;
  }

  const meta = el('div', 'host-meta');
  function field(name, label, hint, limit) {
    const row = el('label', '', label);
    const input = el('input');
    input.name = name;
    input.autocomplete = 'off';
    input.placeholder = hint;
    input.maxLength = limit;
    row.append(input);
    meta.append(row);
    return input;
  }
  const group = field('group', '分组（用 / 分层）', '如 研发/测试', 731);
  const notes = field('notes', '备注', '用途或负责人', 500);
  const favorite = el('input');
  favorite.type = 'checkbox';
  favorite.name = 'favorite';
  const star = el('label', 'host-star');
  star.append(favorite, '收藏');
  meta.append(star);
  form.elements.name.closest('label').after(meta);
  const probeNote = el('p', 'host-probe-note');
  probeNote.setAttribute('role', 'status');
  const probe = button('测试连接', '测试网络、端口与 SSH 认证', async () => {
    if (actionPending || !form.reportValidity()) return;
    const version = ++formVersion;
    const data = Object.fromEntries(new FormData(form));
    if (matchesTarget(selectedProfile())) data.profile_id = selectedProfile().id;
    data.favorite = favorite.checked;
    probe.disabled = true;
    probeNote.classList.remove('error');
    probeNote.textContent = '正在测试网络、SSH 握手和认证…';
    $('login-error').textContent = '';
    try {
      const result = await api('profile-test', data);
      if (version !== formVersion) return;
      probeNote.classList.toggle('error', !result.ok);
      probeNote.textContent = result.message;
    } catch (e) {
      if (version !== formVersion) return;
      probeNote.classList.add('error');
      probeNote.textContent = e.message;
    } finally {
      data.password = '';
      probe.disabled = false;
    }
  });
  probe.id = 'test-profile';
  form.querySelector('.profile-actions').prepend(probe);
  $('login-error').before(probeNote);
  function resetTest() {
    formVersion++;
    probeNote.textContent = '';
  }
  form.addEventListener('input', resetTest);
  window.fillHostFields = p => {
    group.value = p?.group || '';
    notes.value = p?.notes || '';
    favorite.checked = !!p?.favorite;
    resetTest();
  };
  window.fillHostFields(selectedProfile());

  const head = el('div','hosts-head');
  const title = el('h2', '', '主机');
  head.append(title, button('＋ 新建', '新建主机', () => edit('')));
  const search = el('input');
  search.id = 'hosts-search';
  search.type = 'search';
  search.autocomplete = 'off';
  search.placeholder = '搜索名称、地址、账号或备注';
  search.setAttribute('aria-label', search.placeholder);
  search.oninput = () => { draw(); list.scrollTop = 0; };
  const tabs = el('div', 'host-tabs');
  for (const [key, text] of [['all', '全部'], ['favorite', '收藏'], ['recent', '最近连接']]) {
    const tab = button(text, text, async () => {
      filter = key;
      list.scrollTop = 0;
      await window.refreshHosts();
    });
    tab.dataset.filter = key;
    tabs.append(tab);
  }
  const list = el('div', 'host-list');
  const footer = el('div','host-transfer');
  const picker = el('input');
  picker.type = 'file';
  picker.hidden = true;
  picker.accept = '.json,.csv';
  const status = el('small', 'host-status');
  status.setAttribute('role', 'status');
  const hint = el('small', '', '仅导入新增主机，不传递凭据或私钥路径。');
  const importBtn = button('导入', '导入 JSON 或 CSV 主机列表', () => picker.click());
  const saveJSON = button('导出 JSON','导出 JSON 主机列表', () => download('json'));
  const saveCSV = button('导出 CSV','导出 CSV 主机列表', () => download('csv'));
  footer.append(importBtn, saveJSON, saveCSV, picker);
  panel.append(head, search, tabs, list, status, footer, hint);

  async function edit(id, prompt = false) {
    if (actionPending || reconnectFormPending) return;
    actionPending = true;
    setControls();
    try {
      await loadProfiles(id);
      if (id && !profiles.some(p => p.id === id)) throw new Error('主机已删除，请刷新列表。');
      $('login').showModal();
      if (prompt) {
        $('login-error').textContent = '请填写登录凭据后连接。';
        form.elements.password.focus();
      }
    } finally {
      actionPending = false;
      setControls();
    }
  }
  async function connect(p) {
    if (actionPending || reconnectFormPending) return;
    if (!p.has_password && !p.key_path) return edit(p.id, true);
    actionPending = true;
    setControls();
    status.textContent = '正在连接 ' + p.name + '…';
    try {
      const session = await api('connect', {profile_id:p.id});
      if (!sessions.some(s => s.session_id === session.session_id)) sessions.push(session);
      selectSession(session.session_id);
      status.textContent = '';
      await window.refreshHosts();
    } finally {
      actionPending = false;
      setControls();
    }
  }
  function host(p, depth) {
    const row = el('div', 'host-row');
    row.style.paddingLeft = Math.min(depth, 6) * 9 + 'px';
    const star = button(p.favorite ? '★' : '☆', (p.favorite ? '取消收藏 ' : '收藏 ') + p.name, async () => {
      await api('profile-favorite', {id:p.id, favorite:!p.favorite});
      await window.refreshHosts();
    }, 'host-favorite');
    star.setAttribute('aria-pressed', String(!!p.favorite));
    const route = p.user + '@' + (p.host.includes(':') ? '[' + p.host + ']' : p.host) + ':' + p.port;
    const target = button('', ['连接 ' + p.name, route, p.group, p.notes].filter(Boolean).join(' · '),
      () => connect(p), 'host-open');
    target.append(el('span', '', p.name), el('small', '', route));
    row.append(star, target, button('编辑', '编辑 ' + p.name, () => edit(p.id), 'host-edit'));
    return row;
  }
  function draw() {
    const text = search.value.trim().toLowerCase();
    title.textContent = '主机 · ' + entries.length;
    saveJSON.disabled = saveCSV.disabled = !entries.length;
    for (const tab of tabs.children) tab.setAttribute('aria-pressed', String(tab.dataset.filter === filter));
    const rows = entries.filter(p =>
      (filter === 'all' || (filter === 'favorite' ? p.favorite : p.last_used > 0))
      && (!text || ['name','host','port','user','group','notes'].some(k =>
        String(p[k] ?? '').toLowerCase().includes(text))));
    rows.sort((a,b) => filter === 'recent' ? b.last_used - a.last_used : a.name.localeCompare(b.name));
    const tree = () => ({children: new Map(), hosts: [], count:0});
    const root = tree();
    for (const p of rows) {
      let node = root;
      if (filter === 'all' && !text) {
        for (const part of (p.group || '').split('/').filter(Boolean).slice(0,12)) {
          if (!node.children.has(part)) node.children.set(part,tree());
          node = node.children.get(part);
          node.count++;
        }
      }
      node.hosts.push(p);
    }
    const fragment = document.createDocumentFragment();
    function visit(node, prefix, depth) {
      for (const name of [...node.children.keys()].sort((a,b) => a.localeCompare(b))) {
        const path = prefix ? prefix + '/' + name : name;
        const open = !collapsed.has(path);
        const child = node.children.get(name);
        const branch = button((open ? '▾  ' : '▸  ') + name, path, () => {
          if (open) collapsed.add(path); else collapsed.delete(path);
          draw();
        },'host-branch');
        branch.setAttribute('aria-expanded',String(open));
        branch.style.paddingLeft = 5 + Math.min(depth,6) * 9 + 'px';
        branch.append(el('small','', '  ' + child.count));
        fragment.append(branch);
        if (open) visit(child, path, depth + 1);
      }
      for (const p of node.hosts) fragment.append(host(p,depth));
    }
    visit(root, '', 0);
    if (!rows.length) fragment.append(el('div','empty',entries.length ? '暂无匹配主机' : '添加或导入第一台主机'));
    list.replaceChildren(fragment);
  }
  window.refreshHosts = async () => {
    const request = ++revision;
    try {
      const data = await api('profiles');
      if (request !== revision) return;
      entries = data.profiles;
      draw();
    } catch (e) { if (request === revision) status.textContent = e.message; }
  };
  $('login').addEventListener('close', () => {
    resetTest();
    if (!panel.hidden) window.refreshHosts();
  });
  picker.onchange = async () => {
    const file = picker.files[0];
    picker.value = '';
    if (!file) return;
    importBtn.disabled = true;
    try {
      if (file.size > 3*1024*1024) throw new Error('主机列表不能超过 3 MiB');
      const format = file.name.split('.').pop().toLowerCase();
      if (!['csv','json'].includes(format)) throw new Error('请选择 JSON 或 CSV 文件');
      const content = new TextDecoder('utf-8',{fatal:true}).decode(await file.arrayBuffer());
      const result = await api('profiles-import',{format, content});
      status.textContent = '已导入 ' + result.imported + ' 台，跳过 ' + result.skipped + ' 条重复记录。';
      await window.refreshHosts();
    } catch (e) { status.textContent = e.message; }
    finally { importBtn.disabled = false; }
  };
  async function download(format) {
    const {content, count} = await api('profiles-export', {format});
    const file = new Blob([content], {type:format === 'json' ? 'application/json' : 'text/csv;charset=utf-8'});
    const link = el('a');
    link.href = URL.createObjectURL(file);
    link.download = 'BastionTerm-hosts.' + format;
    link.click();
    setTimeout(() => URL.revokeObjectURL(link.href), 30000);
    status.textContent = '已导出 ' + count + ' 台主机。';
  }
})();
