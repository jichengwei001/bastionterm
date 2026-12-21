// Each operation captures its SSH connection. Switching tabs never retargets
// an in-flight request or sends the next block of a file to a different host.
(() => {
  const byId = id => document.getElementById(id);
  const files = name => byId('files-' + name);
  const editor = name => byId('editor-' + name);
  const main = document.querySelector('main');
  const rail = ['hosts', 'files', 'transfers'];
  const child = (base, name) => base.replace(/\/$/, '') + '/' + name;
  const basename = path => path.slice(path.lastIndexOf('/') + 1);
  const dirname = path => path.slice(0, path.lastIndexOf('/')) || '/';
  const node = (tag, text, cls) => {
    const element = document.createElement(tag);
    if (text != null) element.textContent = text;
    if (cls) element.className = cls;
    return element;
  };
  const button = (text, title, handler) => {
    const result = node('button', text);
    result.type = 'button';
    result.title = title;
    result.onclick = handler;
    return result;
  };
  const size = bytes => {
    if (bytes == null) return '—';
    const unit = Math.max(0, Math.min(4, Math.floor(Math.log2(bytes) / 10)));
    return (bytes / 1024 ** unit).toFixed(unit ? 1 : 0) + ' ' + ['B','KiB','MiB','GiB','TiB'][unit];
  };
  function stored(key, fallback) {
    try { return JSON.parse(localStorage.getItem('bastionterm.' + key)) ?? fallback; }
    catch { return fallback; }
  }
  function remember(key, value) {
    try { localStorage.setItem('bastionterm.' + key, JSON.stringify(value)); return true; }
    catch { return false; }
  }

  function show(name) {
    if (current && name !== 'files') current.pending = null;
    for (const key of rail) {
      byId(key + '-toggle').setAttribute('aria-expanded', String(key === name));
      byId(key + '-panel').hidden = key !== name;
    }
    main.classList.toggle('files-open', !!name);
    if (name === 'hosts') window.refreshHosts?.();
    if (name === 'files') sync();
    if (name === 'transfers') renderTransfers();
  }
  for (const key of rail) byId(key + '-toggle').onclick =
    () => show(byId(key + '-panel').hidden ? key : '');
  for (const side of ['left', 'right']) {
    const grip = byId(side + '-grip');
    const key = 'width.' + side;
    const left = side === 'left';
    function adjust(width) {
      width = Math.round(Math.max(left ? 296 : 216, Math.min(width, window.innerWidth * .57)));
      main.style.setProperty(left ? '--left-width' : '--history-width', width + 'px');
      grip.setAttribute('aria-valuenow', width);
      return width;
    }
    const saved = stored(key, null);
    if (Number.isFinite(saved)) adjust(saved);
    const width = () => grip.parentElement.getBoundingClientRect().width - (left ? 0 : 24);
    grip.onpointerdown = event => {
      const x = event.clientX, initial = width();
      grip.setPointerCapture(event.pointerId);
      grip.onpointermove = e => adjust(initial + (e.clientX - x) * (left ? 1 : -1));
      grip.onlostpointercapture = () => { grip.onpointermove = null; remember(key, width()); };
    };
    grip.onkeydown = e => {
      if (e.key !== 'ArrowLeft' && e.key !== 'ArrowRight') return;
      e.preventDefault();
      remember(key, adjust(width() + ((e.key === 'ArrowRight') === left ? 16 : -16)));
    };
  }

  const tasks = [];
  const taskButton = node('button');
  taskButton.id = 'agent-file-tasks';
  taskButton.hidden = true;
  files('panel').prepend(taskButton);
  const busy = new Set();
  const panels = new Map(); // Transient only. A reconnect gives the session a new connection id.
  const tree = p => p.tree && !p.query && !files('filter').value;
  const waiting = p => tasks.some(t => t.connection === p.connection && !t.finished);
  let current;
  const active = p => p && p === current && p.connection && p.connection === state.connection_id &&
    p.session === activeSessionId && !busy.has(p.connection) && !waiting(p) && !state.file_operation &&
    (state.state === 'ready' || state.manual_file_ready);
  const remote = (p, op, args) => api('file-' + op, {...args,
    session_id:p.session, connection_id:p.connection});
  const status = (p, text, error=false) => {
    if (p !== current) return;
    files('status').textContent = text;
    files('status').classList.toggle('error', error);
  };
  // History is per live connection. Only browsing preferences and recent
  // directories are retained per target. A restored path never changes cwd.
  function initBrowser(p) {
    const prefs = stored('browser.' + p.host, {});
    const recent = Array.isArray(prefs.recent) ? prefs.recent.filter(path =>
      typeof path === 'string' && path.startsWith('/') && !hasControl(path)).slice(0,12) : [];
    Object.assign(p, {
      tree:prefs.tree ?? p.tree, showHidden:prefs.showHidden !== false,
      sort:['size','mtime'].includes(prefs.sort) ? prefs.sort : 'name',
      desc:!!prefs.desc, recent, restore:recent.length ? {path:recent[0],cwd:prefs.cwd} : null
    });
  }
  function saveBrowser(p) {
    if (!p.connection || !p.path || p !== current) return;
    const {tree, showHidden, sort, desc, recent} = p;
    remember('browser.' + p.host, {tree, showHidden, sort, desc, recent, cwd:p.followed});
  }
  function rememberPath(p,path,navigation) {
    if (p.path && p.path !== path) {
      if (navigation) p[navigation].pop();
      else p.forward = [];
      const stack = navigation === 'back' ? p.forward : p.back;
      stack.push(p.path);
      if (stack.length > 100) stack.shift();
    }
    p.path = path;
    p.restore = null;
    if (!hasControl(path)) {
      p.recent = [path,...p.recent.filter(item => item !== path)].slice(0,12);
      saveBrowser(p);
    }
  }
  const navBar = node('div',null,'file-bar files-nav');
  navBar.setAttribute('role','group');
  navBar.setAttribute('aria-label','目录导航与排序');
  files('list').before(navBar);
  function navButton(id,text,title,fn) {
    const b = button(text,title,fn);
    b.id = 'files-' + id;
    b.setAttribute('aria-label',title);
    navBar.append(b);
  }
  for (const [id,arrow,title] of [['back','←','后退'],['forward','→','前进']])
    navButton(id,arrow,title,() => list(current,current[id].at(-1),{navigation:id}));
  navButton('recent','最近','最近目录',event => {
    const p = current;
    menu(event,p.recent.map(path => [path,()=>list(p,path)]));
  });
  function redraw() { saveBrowser(current); renderFiles(); }
  navButton('hidden','隐藏项','显示隐藏文件',() => { current.showHidden = !current.showHidden; redraw(); });
  const sorting = node('select');
  sorting.id = 'files-sort';
  sorting.title = '已加载项目的排序方式，目录优先';
  sorting.setAttribute('aria-label','文件排序');
  sorting.append(new Option('名称','name'),new Option('大小','size'),new Option('时间','mtime'));
  sorting.onchange = () => {
    current.sort = sorting.value;
    current.desc = current.sort !== 'name';
    redraw();
  };
  navBar.append(sorting);
  navButton('direction','↑','升序',() => { current.desc = !current.desc; redraw(); });
  function arrange(p, entries) {
    const visible = p.showHidden ? entries : entries.filter(e => !e.name.split('/').some(n=>n.startsWith('.')));
    if (p.sort === 'name' && !p.desc) return visible;
    const dir = p.desc ? -1 : 1;
    return visible.slice().sort((a,b) => {
      if (!!a.directory !== !!b.directory) return a.directory ? -1 : 1;
      const x = a[p.sort], y = b[p.sort];
      if ((x == null) !== (y == null)) return x == null ? 1 : -1;
      return dir * ((p.sort === 'name' ? 0 : x-y) || order.compare(a.name,b.name));
    });
  }
  function controls() {
    const p = current;
    const enabled = active(p), ready = enabled && !!p.path;
    byId('file-plan')?.syncState();
    if (doc && doc.blocked !== !active(doc.p)) updateEditor();
    const count = p.selected.size, local = p.local;
    const checked = count && local.filter(e => p.selected.has(e.path)).length;
    files('handoff').hidden = state.owner !== 'human' || state.manual_file_ready || !!state.file_operation;
    files('count').textContent = count ? '已选 ' + count :
      (tree(p) ? '当前目录 ' + p.visibleCount : local.length) + (p.offset != null ? '+' : '') + ' 项';
    files('all').title = tree(p) ? '全选当前目录已显示的直接子项' : '全选当前列表';
    files('all').checked = checked > 0 && checked === local.length;
    files('all').indeterminate = checked > 0 && checked < local.length;
    files('all').disabled = !local.length;
    files('tree').setAttribute('aria-pressed', String(tree(p)));
    files('flat').setAttribute('aria-pressed', String(!tree(p)));
    files('collapse').hidden = !tree(p);
    files('collapse').disabled = !ready || !p.expanded.size;
    for (const id of ['back','forward','recent']) files(id).disabled = !ready || !p[id].length;
    files('hidden').setAttribute('aria-pressed',String(p.showHidden));
    files('direction').textContent = p.desc ? '↓' : '↑';
    files('direction').title = p.desc ? '当前降序，切换为升序' : '当前升序，切换为降序';
    files('direction').setAttribute('aria-label',files('direction').title);
    sorting.value = p.sort;
    files('hidden').disabled = sorting.disabled = files('direction').disabled = !ready;
    files('up').disabled = !ready || p.path === '/';
    files('search').disabled = !ready || (!p.query && !files('filter').value);
    files('search').textContent = p.query ? '退出搜索' : '递归查找';
    for (const id of ['refresh','address','edit-path','terminal','bookmarks','flat','tree']) files(id).disabled = !enabled;
    for (const id of ['upload','folder','favorite','new','filter','more']) files(id).disabled = !ready;
    for (const id of ['download','delete']) files(id).disabled = !ready || !count;
    files('path').inert = !enabled;
    // Keep names reachable for copying, previews and targeted drag/drop
    // while the foreground command owns the PTY.
    files('list').inert = !p.path;
    files('terminal').setAttribute('aria-pressed', String(!!p.path && p.path === state.cwd));
  }
  window.resetFilePanel = function() {
    clearDrop();
    if (preview.open) preview.close();
    byId('file-plan')?.close();
    if (current) {
      current.visit = null;
      current.pending = null;
      for (const t of tasks) {
        if (t.dropped && t.connection === current.connection && !t.started && !t.finished) {
          t.finished = true;
          t.error = '连接已切换，取消待上传文件';
        }
      }
      renderTransfers();
    }
    if (current?.connection) {
      clearTimeout(current.hydrating);
      current.hydrating = null;
      current.scroll = files('list').scrollTop;
      current.filter = files('filter').value;
    }
    files('menu').hidden = true;
    current = {entries:[], visible:[], local:[], selected:new Set(), tree:stored('files.tree', true),
      expanded:new Set(), dirs:new Map(), visibleCount:0, back:[],forward:[],recent:[],
      showHidden:true,sort:'name',desc:false};
    files('filter').value = files('address').value = '';
    editPath(false);
    files('list').replaceChildren();
    files('path').textContent = '等待终端目录…';
    files('status').textContent = '';
    files('more').hidden = true;
    files('favorite').textContent = '☆';
    controls();
  };
  function sync() {
    const connection = state.state === 'disconnected' ? null : state.connection_id;
    if (!current || connection !== current.connection || activeSessionId !== current.session) {
      window.resetFilePanel();
      for (const [id,p] of panels) {
        if (!sessions.some(s => s.session_id === p.session) || (p.session === activeSessionId && id !== connection))
          panels.delete(id);
      }
      const {user,host,port} = state.target || {};
      if (panels.has(connection)) current = panels.get(connection);
      Object.assign(current, {session:activeSessionId, connection, label:state.name,
        host:JSON.stringify([user,host,port]), address:host ? user + '@' + host + ':' + port : '', visit:{}});
      if (connection && !panels.has(connection)) initBrowser(current);
      if (connection) panels.set(connection,current);
      if (current.path) {
        files('filter').value = current.filter || '';
        pathBar(current);
        renderFiles();
        files('list').scrollTop = current.scroll || 0;
      }
    }
    const p = current;
    controls();
    if (!connection) { status(p, '请先连接 SSH 主机'); return; }
    if (files('panel').hidden || busy.has(connection) || waiting(p)) return;
    if (p.pending) {
      if (!active(p) || state.paused && !state.manual_file_ready) return;
      const pending = p.pending;
      p.pending = null;
      p.followed = state.cwd;
      pending();
      return;
    }
    if (state.cwd && state.cwd !== p.followed) {
      p.followed = state.cwd;
      if (p.restore?.cwd === state.cwd && p.restore.path !== state.cwd && active(p) && !state.paused) {
        const {path} = p.restore, visit = p.visit;
        p.restore = null;
        run(p,'正在恢复浏览目录…',async () => {
          try { await load(p,path); }
          catch (e) {
            if (p !== current || visit !== p.visit) return;
            await load(p,'.',{follow:true});
            status(p,'无法恢复上次目录，已跟随终端。' + e.message,true);
          }
        });
      } else list(p, '.', {follow:true});
    } else fillAncestors(p);
  }
  window.syncFileTarget = sync;
  async function run(p, text, fn) {
    if (!active(p)) { status(p, '请等待传输结束或终端回到空闲提示符。', true); return; }
    clearTimeout(p.hydrating);
    p.hydrating = null;
    busy.add(p.connection);
    controls();
    if (text != null) status(p, text);
    try { await fn(); }
    catch (e) { status(p, e.message, true); }
    finally { busy.delete(p.connection); sync(); }
  }

  function favorites(p) { return stored('favorites.' + p.host, []); }
  function editPath(editing) {
    files('path').hidden = editing;
    files('edit-path').hidden = editing;
    const input = files('address');
    input.hidden = !editing;
    input.value = current.path || '';
    if (editing) { input.focus(); input.select(); }
    else files('path').scrollLeft = files('path').scrollWidth;
  }
  files('edit-path').onclick = () => editPath(true);
  files('address').onblur = () => editPath(false);
  files('path').onclick = e => { if (!e.target.closest('button')) editPath(true); };
  function pathBar(p) {
    editPath(false);
    const crumbs = files('path');
    crumbs.replaceChildren();
    let prefix = '';
    for (const part of p.path.split('/')) {
      if (part) prefix += '/' + part;
      const destination = prefix || '/';
      if (part && crumbs.childElementCount) crumbs.append(node('span', '›'));
      if (part || !crumbs.childElementCount)
        crumbs.append(button(part || '/', destination, () => list(p, destination)));
    }
    crumbs.scrollLeft = crumbs.scrollWidth;
    const saved = favorites(p).includes(p.path);
    files('favorite').textContent = saved ? '★' : '☆';
    files('favorite').title = saved ? '取消收藏' : '收藏此目录';
    files('favorite').setAttribute('aria-label', files('favorite').title);
    files('favorite').setAttribute('aria-pressed', String(saved));
  }
  const order = new Intl.Collator('zh-CN', {numeric:true});
  function parsePage(response, previous=[]) {
    const entries = new Map(previous.map(e => [e.name,e]));
    for (const item of response.entries)
      entries.set(item.name, {...item,path:child(response.path,item.name)});
    return {entries:[...entries.values()].sort((a,b) => Number(b.directory) - Number(a.directory) ||
      order.compare(a.name,b.name)), offset:response.next_offset};
  }
  function expandPath(p) {
    for (let path=p.path; path && path !== '/'; path=dirname(path)) p.expanded.add(path);
  }
  async function load(p, path, {follow=false, query='', offset=0, reveal=true, navigation}={}) {
    const visit = p.visit;
    const response = await remote(p, query ? 'search' : 'list', {path,follow,query,offset});
    if (p !== current || visit !== p.visit) { if (follow) p.followed = null; return; }
    files('menu').hidden = true;
    const changed = response.path !== p.path || p.query !== query;
    rememberPath(p,response.path,navigation);
    p.query = query;
    const page = parsePage(response, offset ? p.entries : []);
    Object.assign(p,page);
    if (!query) p.dirs.set(p.path,page);
    if (reveal && p.tree) expandPath(p);
    if (!offset) p.selected.clear();
    if (changed || follow || (reveal && !offset)) {
      files('filter').value = query;
      if (changed || follow) files('list').scrollTop = 0;
    }
    pathBar(p);
    renderFiles(reveal && !offset);
    status(p, query ? '递归查找 “' + query + '”' : '');
  }
  function list(p, path, options) {
    if (options?.follow) {
      busy.add(p.connection);
      controls();
      status(p, '正在同步终端目录…');
      return load(p, path, options).catch(e => {
        if (p !== current) { p.followed = null; return; }
        p.path = null;
        p.offset = null;
        p.entries = [];
        p.selected.clear();
        files('address').value = '';
        files('path').textContent = state.cwd || '';
        renderFiles();
        status(p, e.message, true);
      }).finally(() => { busy.delete(p.connection); sync(); });
    }
    return run(p, '正在读取目录…', () => load(p, path, options));
  }
  function invalidate(p,path) {
    for (const key of p.dirs.keys())
      if (key === path || key.startsWith(path + '/')) p.dirs.delete(key);
    for (const key of p.expanded)
      if (key === path || key.startsWith(path + '/')) p.expanded.delete(key);
    p.dirs.delete(dirname(path));
  }
  function refresh(p) {
    if (p.query) p.dirs.delete(p.path);
    return load(p, p.path || '.', {query:p.query,reveal:false});
  }
  files('up').onclick = () => list(current, dirname(current.path));
  files('address').onkeydown = e => {
    const path = e.target.value;
    if (e.isComposing) return;
    if (e.key === 'Escape') editPath(false);
    if (e.key === 'Enter' && path) {
      editPath(false);
      list(current, path.startsWith('/') || path.startsWith('~') ? path : child(current.path || '.', path));
    }
  };
  files('terminal').onclick = () => list(current, '.');
  files('refresh').onclick = () => {
    const p = current;
    run(p, '刷新中…', async () => {
      for (const [path,page] of p.dirs) if (page.error) p.dirs.delete(path);
      await load(p, p.path || '.', {query:p.query});
    });
  };
  files('more').onclick = () => list(current, current.path, {query:current.query, offset:current.offset});
  files('favorite').onclick = () => {
    const p = current, saved = favorites(p);
    if (!remember('favorites.' + p.host, saved.includes(p.path)
        ? saved.filter(path => path !== p.path) : [...saved,p.path])) {
      status(p, '浏览器未允许保存收藏夹。', true);
    }
    pathBar(p);
  };
  files('bookmarks').onclick = e => {
    const p = current;
    const items = favorites(p).map(path => [path, () => list(p, path)]);
    if (items.length) menu(e, items);
    else status(p, '点击地址旁的 ☆ 收藏当前目录');
  };
  files('filter').oninput = () => {
    if (current.query && !files('filter').value) list(current, current.path);
    else renderFiles(!files('filter').value);
  };
  files('filter').onkeydown = e => {
    if (e.key === 'Enter' && e.target.value) list(current, current.path, {query:e.target.value});
  };
  files('search').onclick = () => list(current, current.path,
    {query:current.query ? '' : files('filter').value});


  function changeView(isTree) {
    const p = current;
    p.tree = isTree;
    saveBrowser(p);
    files('filter').value = '';
    if (p.query) return list(p,p.path);
    if (isTree) expandPath(p);
    files('list').scrollTop = 0;
    renderFiles(true);
  }
  files('tree').onclick = () => changeView(true);
  files('flat').onclick = () => changeView(false);
  files('collapse').onclick = () => {
    current.expanded.clear();
    files('list').scrollTop = 0;
    renderFiles();
  };

  // Start with the prompt's cached page. Fetch only the missing ancestor
  // pages, one at a time, yielding the shared PTY between requests. A denied
  // parent still has a navigable path to the working directory.
  function fillAncestors(p) {
    if (p.hydrating || !p.missing?.length || !tree(p) || !active(p) || files('panel').hidden) return;
    p.hydrating = setTimeout(() => {
      p.hydrating = null;
      if (!active(p) || !tree(p) || files('panel').hidden || !p.missing.length) return;
      if (document.hidden || p.picking || panel.classList.contains('dropping') || !files('address').hidden ||
          document.querySelector('dialog[open]') || !files('menu').hidden) return fillAncestors(p);
      readBranch(p,p.missing[0],true);
    },250);
  }
  function readBranch(p,path,background=false,offset=0) {
    return run(p, background ? null : '正在读取目录…',async () => {
      const previous = p.dirs.get(path);
      try {
        const response = await remote(p,'list',{path,offset});
        const page = parsePage(response,offset ? previous.entries : []);
        if (offset) page.limit = previous.entries.length + rowLimit;
        p.dirs.set(path,page);
        if (path === p.path && !p.query) Object.assign(p,page);
        if (!background) status(p,'');
      } catch (e) {
        p.dirs.set(path,{...previous,error:e.message});
      }
      if (current === p) renderFiles(false,background);
    });
  }
  function toggleBranch(p,path) {
    if (!active(p)) return;
    if (!p.expanded.delete(path)) {
      p.expanded.add(path);
      if (!p.dirs.has(path) || p.dirs.get(path).error) return readBranch(p,path);
    }
    renderFiles();
  }
  const rowLimit = 150;
  function treeRows(p,rows) {
    const route = new Map();
    for (let path = p.path; path !== '/'; path = dirname(path)) route.set(dirname(path),path);
    p.visible = [];
    let depth = 1;
    function visit(path,level) {
      depth = Math.max(depth,level);
      const page = p.dirs.get(path);
      const entries = arrange(p,page?.entries || []);
      if (path === p.path) p.visibleCount = entries.length;
      const limit = page?.limit || rowLimit;
      const shown = entries.slice(0,limit);
      const next = route.get(path);
      if (next && !shown.some(e => e.path === next)) {
        // The next segment might be on another page, or the parent
        // might permit traversal without allowing a directory listing.
        shown.push(entries.find(e => e.path === next) ||
          {name:basename(next),path:next,directory:true,placeholder:true});
      }
      const more = (title,action,err=false) => {
        const b = button(title,title,action);
        b.className = 'tree-note' + (err ? ' error' : '');
        b.style.setProperty('--depth',level);
        rows.append(b);
      };
      if (page?.error) more(page.error + ' · 重试',() => readBranch(p,path,false,page.offset),true);
      for (const item of shown) {
        if (!item.placeholder) p.visible.push(item);
        rows.append(fileRow(p,item,level));
        if (item.directory && p.expanded.has(item.path)) visit(item.path,level+1);
      }
      if (page?.error) return;
      if (!page) {
        p.missing.push(path);
        more('读取目录…',() => readBranch(p,path));
      } else if (limit < entries.length) more('显示更多（剩余 ' + (entries.length-limit) + ' 项）',() => {
        page.limit = limit + rowLimit;
        renderFiles();
      });
      else if (page.offset != null) more('加载下一页',() => readBranch(p,path,false,page.offset));
      else if (!shown.length) more('空目录',() => readBranch(p,path));
    }
    visit('/',0);
    files('list').style.setProperty('--levels',depth);
  }

  // SVG geometry is constant. Remote names and metadata only enter textContent.
  function fileIcon(e) {
    const svg = document.createElementNS('http://www.w3.org/2000/svg','svg');
    svg.setAttribute('viewBox','0 0 20 20');
    svg.setAttribute('aria-hidden','true');
    const path = document.createElementNS(svg.namespaceURI,'path');
    let shape = 'M5 2h7l4 4v12H5zM12 2v5h4M8 10h5m-5 3h4';
    if (e.directory) {
      svg.classList.add('folder');
      shape = 'M1 5q0-2 2-2h5l2 2h7q2 0 2 2v8q0 2-2 2H3q-2 0-2-2z';
    } else if (/\.(sh|bash|ps1|js|ts|py|rs|java|go|c|cpp|html|css|sql)$/i.test(e.name)) {
      svg.classList.add('code');
      shape = 'M6 6l-4 4 4 4m8-8 4 4-4 4m-3-11-3 14';
    } else if (/\.(zip|tgz|gz|tar|7z|bz2|xz)$/i.test(e.name)) {
      shape = 'M2 4h16v4H2zM4 8v9h12V8m-8 3h4';
    } else if (/\.(jpg|jpeg|gif|png|svg|webp|avif)$/i.test(e.name)) {
      shape = 'M2 3h16v14H2zM2 14l5-5 4 4 3-3 4 4M13 6h1';
    } else if (/\.(json|ya?ml|toml|cfg|conf|ini|env)$/i.test(e.name)) {
      shape = 'M2 6h5m4 0h7m-16 8h8m4 0h4M7 4h4v4H7zM10 12h4v4h-4z';
    }
    path.setAttribute('d',shape);
    svg.append(path);
    return svg;
  }
  const dateFormat = new Intl.DateTimeFormat('sv-SE',{dateStyle:'short',timeStyle:'medium'});
  function fileRow(p,e,depth=null) {
    const branch = depth !== null;
    const row = node('div', null, 'file-row');
    row.dataset.path = e.path;
    row.dataset.directory = String(e.directory);
    row.dataset.link = String(!!e.link);
    const checkbox = node('input');
    checkbox.type = 'checkbox';
    checkbox.setAttribute('aria-label', '选择 ' + e.name);
    checkbox.checked = p.selected.has(e.path);
    checkbox.onchange = () => {
      if (checkbox.checked) p.selected.add(e.path);
      else p.selected.delete(e.path);
      controls();
    };
    const detail = [
      e.link ? '链接' : e.directory ? '目录' : size(e.size),
      e.mtime == null ? '—' : dateFormat.format(new Date(e.mtime*1000)),
      e.mode || '—', e.owner || '—'
    ].join(' · ');
    const item = button('', e.path + '\n' + detail, event => {
      if (branch && e.directory && (e.placeholder || !(event.metaKey || event.ctrlKey))) {
        if (event.detail < 2) openEntry(p,e);
      } else checkbox.click();
    });
    item.className = 'file-name';
    item.append(node('b',e.name));
    if (branch) {
      row.style.setProperty('--depth',depth);
      item.prepend(fileIcon(e));
      if (e.link) item.append(node('span','↗','link-mark'));
      if (e.path === p.path) row.setAttribute('aria-current','location');
      if (e.directory) {
        const open = p.expanded.has(e.path);
        const arrow = button('',(open ? '折叠 ' : '展开 ') + e.name,() => toggleBranch(p,e.path));
        arrow.className = 'tree-arrow';
        arrow.setAttribute('aria-expanded',String(open));
        arrow.setAttribute('aria-label',arrow.title);
        row.append(item,arrow);
      } else row.append(item);
      if (!e.placeholder) row.append(checkbox);
    } else {
      item.append(node('small',detail));
      row.append(checkbox,item);
    }
    if (!branch || !e.directory) item.ondblclick = () => openEntry(p,e);
    item.onkeydown = async event => {
      if (event.isComposing || event.ctrlKey || event.altKey || event.metaKey) return;
      if (event.key === 'F2' && !e.placeholder) {
        event.preventDefault();
        if (!event.repeat && active(p)) await change(p,e,'rename','重命名');
        return;
      }
      if (event.key === ' ' && e.file && !e.link) {
        event.preventDefault();
        if (!event.repeat) quickLook(p,e.path);
        return;
      }
      if (event.key === 'Enter') { event.preventDefault(); return openEntry(p,e); }
      if (!event.key.startsWith('Arrow')) return;
      event.preventDefault();
      const left = event.key === 'ArrowLeft', right = event.key === 'ArrowRight';
      if (!branch && (left || right)) return;
      if (e.directory && (left || right) && p.expanded.has(e.path) === left) {
        await toggleBranch(p,e.path);
        if (p !== current) return;
      }
      const visible = [...files('list').querySelectorAll('.file-row')];
      const index = visible.findIndex(r => r.dataset.path === e.path);
      let target = visible[index + (event.key === 'ArrowUp' ? -1 : 1)];
      if (left || right) {
        if (!row.isConnected) target = visible[index];
        else if (left) target = visible.find(r => r.dataset.path === dirname(e.path));
        else if (target && dirname(target.dataset.path) !== e.path) return;
      }
      target?.querySelector('.file-name').focus();
    };
    if (!e.placeholder) {
      const more = button('⋯','更多操作',event => context(event,p,e));
      more.className = 'file-actions';
      row.oncontextmenu = event => context(event,p,e);
      row.append(more);
    }
    return row;
  }
  function rowFor(path) {
    return Array.from(files('list').querySelectorAll('.file-row'))
      .find(row => row.dataset.path === path)?.querySelector('.file-name');
  }
  files('list').onkeydown = event => {
    if (event.defaultPrevented || event.isComposing || event.ctrlKey || event.altKey || event.metaKey) return;
    if (event.key === 'Escape') {
      event.preventDefault();
      if (files('filter').value) {
        files('filter').value = '';
        files('filter').oninput();
      } else terminal.focus();
    } else if (event.target === files('list') && ['ArrowDown','ArrowUp'].includes(event.key)) {
      event.preventDefault();
      const rows = files('list').querySelectorAll('.file-name');
      rows[event.key === 'ArrowDown' ? 0 : rows.length-1]?.focus();
    }
  };
  function renderFiles(reveal=false, keepLocation=false) {
    const p = current;
    const view = files('list'), rows = document.createDocumentFragment();
    const filter = files('filter').value.toLocaleLowerCase();
    const focusPath = view.contains(document.activeElement) &&
      document.activeElement.closest('.file-row')?.dataset.path;
    const asTree = tree(p) && !!p.path;
    p.visibleCount = p.entries.length;
    view.classList.toggle('file-tree',asTree);
    files('more').hidden = asTree || p.offset == null;
    p.missing = [];
    const previous = keepLocation && view.querySelector('[aria-current]')?.getBoundingClientRect().top;
    if (asTree) treeRows(p,rows);
    else {
      p.visible = arrange(p,p.entries).filter(e => !filter || p.query === files('filter').value ||
        e.name.toLocaleLowerCase().includes(filter));
      if (!p.visible.length) rows.append(node('p', filter ? '没有匹配项' :
        p.path ? '空目录 · 可拖入文件或文件夹上传' : '', 'file-empty'));
      for (const e of p.visible) rows.append(fileRow(p,e));
    }
    p.local = asTree ? p.visible.filter(e => dirname(e.path) === p.path) : p.visible;
    p.selected = new Set(p.visible.filter(e => p.selected.has(e.path)).map(e => e.path));
    view.replaceChildren(rows);
    if (focusPath) (rowFor(focusPath) || view).focus({preventScroll:true});
    const target = view.querySelector('[aria-current]');
    if (target && (reveal || keepLocation)) {
      const top = view.getBoundingClientRect().top;
      const y = target.getBoundingClientRect().top;
      if (reveal) view.scrollTop += y - top - Math.min(108, view.clientHeight / 3);
      else if (previous != null) view.scrollTop += y - previous;
    }
    controls();
    fillAncestors(p);
  }
  function openEntry(p,e) {
    // A sibling can already be visible while the previous directory page is
    // still in flight. Preserve that click on this visit and original path.
    if (!active(p)) return whenIdle(p,()=>openEntry(p,e));
    if (e.directory) list(p,e.path);
    else if (e.file && !e.link) openEditor(p,e.path);
    else status(p,'仅普通文件支持编辑。');
  }
  files('all').onchange = e => {
    current.selected = new Set(e.target.checked ? current.local.map(v => v.path) : []);
    renderFiles();
  };
  const selection = p => p.visible.filter(e => p.selected.has(e.path));
  files('delete').onclick = () => remove(current, selection(current));
  files('download').onclick = () => download(current, selection(current));
  files('new').onclick = e => context(e, current);
  files('list').oncontextmenu = e => context(e, current);
  function menu(event, choices) {
    event.preventDefault();
    event.stopPropagation();
    const menu = files('menu');
    const origin = event.currentTarget;
    menu.onkeydown = e => {
      if (e.key === 'Escape') {
        e.preventDefault();
        menu.hidden = true;
        (origin.querySelector('.file-name') || origin).focus();
      }
    };
    menu.replaceChildren(...choices.map(([title, action]) => {
      const b = button(title, title, async () => {
        menu.hidden = true;
        try { await action(); } catch (e) { status(current, e.message, true); }
      });
      b.setAttribute('role','menuitem');
      return b;
    }));
    menu.hidden = false;
    const rect = event.currentTarget.getBoundingClientRect();
    menu.style.left = Math.max(0, Math.min(event.clientX || rect.left, innerWidth - menu.offsetWidth - 6)) + 'px';
    menu.style.top = Math.max(0, Math.min(event.clientY || rect.bottom, innerHeight - menu.offsetHeight - 6)) + 'px';
    menu.firstChild.focus();
  }
  document.addEventListener('pointerdown', e => {
    if (!files('menu').contains(e.target)) files('menu').hidden = true;
  });
  document.addEventListener('keydown', e => { if (e.key === 'Escape') files('menu').hidden = true; });
  function context(event, p, e) {
    event.preventDefault();
    event.stopPropagation();
    if (!p.path || p !== current || !e && !active(p)) return;
    const directory = !e ? p.path : e.directory ? e.path : dirname(e.path);
    const choices = active(p) ? [
      ['新建文件',()=>change(p, null, 'create', '新建文件',directory)],
      ['新建文件夹',()=>change(p, null, 'mkdir', '新建文件夹',directory)]
    ] : [];
    if (e && active(p)) {
      if (e.directory && tree(p) && p.expanded.has(e.path))
        choices.unshift(['刷新目录',()=>readBranch(p,e.path)]);
      if (e.file || e.directory) choices.unshift(['下载',()=>download(p,[e])]);
      if (e.directory || (e.file && !e.link))
        choices.unshift([e.directory ? '打开目录' : '编辑',()=>openEntry(p,e)]);
      choices.push(['重命名',()=>change(p, e, 'rename', '重命名')],
        ['复制到…',()=>change(p, e, 'copy', '复制到')],
        ['移动到…',()=>change(p, e, 'move', '移动到')]);
      if ((e.file || e.directory) && !e.link) {
        choices.push(['权限与属主…',()=>plan(p,e,'permissions')],['压缩…',()=>plan(p,e,'pack')]);
        if (e.file && archiveFormat(e.path)) choices.push(['解压…',()=>plan(p,e,'unpack')]);
      }
    }
    if (e) {
      if (e.file && !e.link) choices.unshift(['预览 · 空格',()=>quickLook(p,e.path)]);
      const copy = text => async () => {
        await navigator.clipboard.writeText(text);
        status(p,'已复制到剪贴板');
      };
      choices.push(['复制文件名',copy(basename(e.path))], ['复制路径',copy(e.path)]);
      const safe = !hasControl(e.path);
      if (safe) choices.push(['复制带引号路径',copy(quotePath(e.path))]);
      if (mayFill(p) && safe)
        choices.push(['填入路径',()=>fillPrompt(p,quotePath(e.path))],
          ['填入 cd',()=>fillPrompt(p,'cd -- ' + quotePath(directory))]);
      if (active(p)) choices.push(['删除',()=>remove(p,[e])]);
    }
    menu(event, choices);
  }

  const quotePath = path => "'" + path.replaceAll("'", "'\\''") + "'";
  const hasControl = path => /[\x00-\x1f\x7f-\x9f]/.test(path);
  const mayFill = p => active(p) && state.owner === 'human' && state.manual_file_ready &&
    !state.waiting_for_password && !actionPending;
  function fillPrompt(p, data) {
    const visit = p.visit;
    inputQueue = inputQueue.then(async () => {
      if (!mayFill(p) || p.visit !== visit) throw new Error('请在原终端的空闲提示符填入');
      await api('input', {session_id:p.session, connection_id:p.connection, require_idle:true, data});
      if (current === p && p.visit === visit) {
        terminal.focus();
        status(p, '已填入终端，按回车执行');
      }
    }).catch(e => status(p,e.message,true));
    return inputQueue;
  }

  // Queue light reads without inserting anything into an interactive program.
  // The back end also checks the connection and reserves the PTY at dispatch.
  function whenIdle(p, fn) {
    if (p !== current || !p.connection) return;
    if (active(p) && (!state.paused || state.manual_file_ready)) return fn();
    p.pending = fn;
    status(p,'正在等待终端空闲，关闭文件栏可取消');
  }
  const preview = node('dialog');
  preview.id = 'file-preview';
  const caption = node('div',null,'dialog-top');
  const heading = node('h2');
  heading.id = 'preview-title';
  preview.setAttribute('aria-labelledby',heading.id);
  const close = button('×','关闭预览',()=>preview.close());
  close.setAttribute('aria-label','关闭预览');
  caption.append(heading,close);
  const content = node('div',null,'preview-content');
  content.tabIndex = 0;
  const details = node('div',null,'preview-details');
  details.setAttribute('role','status');
  const nav = node('div',null,'editor-bar');
  preview.append(caption,content,details,nav);
  document.body.append(preview);
  preview.onkeydown = e => {
    if (e.key === ' ' && e.target.tagName !== 'BUTTON') {
      e.preventDefault();
      preview.close();
    }
  };
  preview.onclose = () => {
    current.pending = null;
    content.replaceChildren();
    nav.replaceChildren();
    syncSudo();
  };
  function quickLook(p,path,line=1) {
    const visit = p.visit, chunk = 65536;
    const valid = () => p === current && p.visit === visit;
    const read = request => {
      if (!valid()) return;
      if (preview.open && !active(p)) details.textContent = '正在等待终端空闲…';
      return whenIdle(p,()=>run(p,'正在读取预览…',async () => {
        if (!preview.open) {
          if (document.querySelector('dialog[open]')) throw new Error('请先处理当前窗口中的提示');
          heading.textContent = p.label + ' · ' + path;
          heading.title = path;
          preview.showModal();
        }
        details.textContent = '正在读取预览…';
        nav.replaceChildren();
        try {
          const page = await remote(p,'preview',{path,length:chunk,...request});
          if (!valid() || !preview.open) return;
          const stamp = new Date().toLocaleTimeString();
          let position = '';
          if (page.kind === 'image') {
            if (!/^image\/(png|jpeg|gif|webp)$/.test(page.mime)) throw new Error('图片格式无效');
            const img = node('img');
            img.alt = basename(path);
            img.onerror = () => { if (img.isConnected) details.textContent = '图片解码失败'; };
            img.src = 'data:' + page.mime + ';base64,' + page.data;
            content.replaceChildren(img);
          } else {
            const text = node('pre',page.text);
            if (request.line > 1) {
              position = '第 ' + request.line + ' 行起 · ';
              if (page.text) {
                const first = page.text.split('\n',1)[0];
                text.replaceChildren(node('mark',first),page.text.slice(first.length));
              } else position = '该行没有内容 · ';
            } else if (page.truncated) {
              position = '字节 ' + page.offset + '–' + (page.offset + page.length) + ' · ';
            }
            content.replaceChildren(text);
            const go = (title,params,disabled=false) => {
              const b = button(title,title,()=>read(params));
              b.disabled = disabled;
              nav.append(b);
            };
            go('开头',{});
            go('上一段',{offset:Math.max(0,page.offset-chunk)},!page.offset);
            go('下一段',{offset:page.next_offset},page.next_offset == null);
            go('日志末尾',{mode:'tail'});
          }
          nav.append(button('刷新','刷新预览',()=>read(request)));
          details.textContent = position + size(page.size) + ' · ' + stamp + ' 读取';
          content.scrollTop = request.mode === 'tail' ? content.scrollHeight : 0;
          content.scrollLeft = 0;
          content.focus();
          status(p,'');
        } catch (e) {
          if (!valid() || !preview.open) return;
          content.replaceChildren();
          details.textContent = e.message;
          nav.append(button('重试','重新预览',()=>read(request)));
          if (request.line > 1) nav.append(button('开头','从开头读取',()=>read({})));
          status(p,'');
        }
      }));
    };
    return read({line});
  }

  window.revealRemotePath = (path,cwd,line) => {
    const p = current;
    if (!p?.connection || !path || typeof path !== 'string' || hasControl(path)) return;
    show('files');
    if (!path.startsWith('/') && !path.startsWith('~/') && path !== '~') {
      if (!cwd?.startsWith('/') || hasControl(cwd))
        return status(p,'缺少该命令的绝对工作目录，请使用完整路径',true);
      path = child(cwd,path);
    }
    const directory = path === '~' || ['', '.', '..'].includes(basename(path));
    const visit = p.visit;
    const valid = () => p === current && p.visit === visit && !files('panel').hidden;
    return whenIdle(p,async () => {
      let entry, target;
      await run(p,'正在定位文件…',async () => {
        // Resolve directory traversal and ~ in the existing remote Bash.
        await load(p,directory ? path : dirname(path));
        if (!valid() || directory) return;
        target = child(p.path,basename(path));
        // A directory page contains up to 2048 entries. Stop at a finite
        // boundary so a path in remote output cannot request an endless scan.
        for (let i=0; i<8; i++) {
          entry = p.entries.find(e=>e.path === target);
          if (entry || p.offset == null || i === 7) break;
          await load(p,dirname(target),{offset:p.offset});
          if (!valid()) return;
        }
        if (!entry) throw new Error(p.offset == null ? '当前目录中没有此项' : '目录过大，请使用递归查找');
        p.selected = new Set([target]);
        if (entry.name.startsWith('.')) p.showHidden = true;
        if (tree(p)) p.dirs.get(p.path).limit = Math.max(rowLimit,arrange(p,p.entries).indexOf(entry)+1);
        renderFiles();
      });
      if (!valid() || !entry) return;
      const row = Array.from(files('list').querySelectorAll('.file-row')).find(r => r.dataset.path === target);
      row?.scrollIntoView({block:'center'});
      row?.querySelector('.file-name').focus({preventScroll:true});
      if (entry.directory) return list(p,target);
      if (entry.file && !entry.link && Number.isSafeInteger(line) && line > 0)
        return quickLook(p,target,line);
    });
  };

  const extensions = {tgz:'.tar.gz',tar:'.tar',zip:'.zip',gz:'.gz'};
  const archiveSuffix = /\.(tar\.gz|tar|tgz|zip|gz)$/i;
  function archiveFormat(path) {
    const suffix = path.match(archiveSuffix)?.[1].toLowerCase();
    return suffix === 'tar.gz' ? 'tgz' : suffix;
  }
  // A plan is short-lived and scoped to this exact view of the SSH connection.
  // The server checks the reviewed fingerprint again before making any change.
  function plan(p,e,operation) {
    if (!active(p) || byId('file-plan')) return;
    const visit = p.visit, path = e.path;
    const permission = operation === 'permissions', unpack = operation === 'unpack';
    const action = permission ? '权限与属主' : unpack ? '解压' : '压缩';
    const op = permission ? 'permissions' : 'archive';
    const dialog = node('dialog');
    dialog.id = 'file-plan';
    dialog.setAttribute('aria-labelledby','file-plan-title');
    const heading = node('h2',action);
    heading.id = 'file-plan-title';
    const fields = node('fieldset');
    const valid = () => dialog.open && p === current && p.visit === visit;
    const message = node('p');
    message.setAttribute('role','status');
    const items = node('ol');
    items.hidden = true;
    const attributes = node('p');
    const controls = node('div',null,'confirm-actions');
    const cancel = button('取消','取消',()=>dialog.close());
    const review = button('预览范围','预览范围',()=>request(false));
    const apply = button(permission ? '确认修改' : '确认' + action,'按预览执行',()=>request(true));
    apply.className = 'primary';
    apply.disabled = true;
    controls.append(cancel,review,apply);
    dialog.append(heading,node('p',p.label + ' · ' + p.address + '\n' + path,'plan-path'),attributes,fields,message,items,controls);
    let approved, committing = false;
    const inputs = {};
    function add(key, label, type='text') {
      const el = node(type === 'select' ? 'select' : 'input');
      el.id = 'plan-' + key;
      if (type !== 'select') {
        el.type = type;
        el.autocomplete = 'off';
        el.spellcheck = false;
      }
      const row = node('label',label);
      if (type === 'checkbox') row.prepend(el);
      else row.append(el);
      fields.append(row);
      inputs[key] = el;
      return el;
    }
    if (permission) {
      add('mode','权限（八进制）');
      add('owner','属主');
      add('group','组');
      if (e.directory) add('recursive','递归修改目录及其下的普通文件与目录，跳过符号链接，遇特殊文件或多硬链接时停止','checkbox');
      fields.append(node('p','留空保持不变。递归时，同一权限将同时应用于目录和文件，请核对执行位。'));
    } else {
      const format = add('format','格式','select');
      for (const [key,suffix] of Object.entries(extensions))
        if (key !== 'gz' || e.file) format.add(new Option(suffix.slice(1),key));
      const dest = add('destination','目标绝对路径');
      if (unpack) { format.value = archiveFormat(path); format.disabled = true; }
      const defaultDest = () => unpack ? path.replace(archiveSuffix,'') : path + extensions[format.value];
      let suggested = dest.value = defaultDest();
      format.onchange = () => {
        if (dest.value === suggested) dest.value = suggested = defaultDest();
        reset();
      };
      fields.append(node('p',unpack && format.value !== 'gz' ?
        '将解压到新目录，不合并或覆盖已有内容。' : '仅创建新文件，不覆盖已有目标。'));
    }
    function reset() {
      approved = null;
      apply.disabled = items.hidden = true;
      message.textContent = '';
      message.className = '';
      items.replaceChildren();
    }
    dialog.syncState = () => {
      review.disabled = fields.disabled || !active(p);
      apply.disabled = review.disabled || !approved;
    };
    fields.oninput = reset;
    fields.onchange = reset;
    const values = () => permission ? {
      path, mode:inputs.mode.value.trim(), owner:inputs.owner.value.trim(), group:inputs.group.value.trim(),
      recursive:!!inputs.recursive?.checked
    } : {path,operation,format:inputs.format.value,destination:inputs.destination.value};
    async function request(commit,initial=false) {
      if (!valid() || committing || fields.disabled) return;
      const args = values();
      if (commit && (!approved || approved.params !== JSON.stringify(args))) { reset(); return; }
      if (!active(p)) { message.textContent = '请等待原终端空闲后再试。'; return; }
      if (commit) args.fingerprint = approved.fingerprint;
      reset();
      fields.disabled = review.disabled = true;
      committing = cancel.disabled = commit;
      message.textContent = commit ? '正在执行…' : '正在读取…';
      await run(p,null,async () => {
        try {
          const result = await remote(p,op,args);
          if (commit) {
            p.dirs.clear();
            if (!valid()) return;
            dialog.close();
            await refresh(p);
            status(p,action + '完成 · ' + (args.destination || path));
            return;
          }
          if (!valid()) return;
          if (permission) {
            attributes.textContent = '当前权限 ' + result.mode + ' · 属主 ' + result.owner + ' · 组 ' + result.group;
            for (const key of ['mode','owner','group']) inputs[key].placeholder = result[key];
          }
          if (initial) {
            message.textContent = '';
            return;
          }
          items.replaceChildren(...result.entries.map(name => node('li',name)));
          items.hidden = false;
          const unchanged = permission && !args.mode && !args.owner && !args.group;
          const blocked = result.conflict || unchanged || !result.fingerprint;
          message.className = blocked ? 'error' : '';
          const scope = '共 ' + result.count + ' 项' + (result.skipped ? '，跳过 ' + result.skipped + ' 项' : '');
          message.textContent = scope + ' · ' + (result.conflict ? '目标已存在，请改用未占用的路径' :
            unchanged ? '请填写要修改的内容' : permission ?
            [args.mode && '权限 ' + args.mode,args.owner && '属主 ' + args.owner,args.group && '组 ' + args.group]
              .filter(Boolean).join(' · ') : '写入 ' + args.destination);
          if (!blocked) {
            approved = {fingerprint:result.fingerprint,params:JSON.stringify(args)};
            apply.disabled = false;
          }
        } catch (error) {
          if (!valid()) { if (commit) status(p,error.message,true); return; }
          message.className = 'error';
          message.textContent = error.message;
        }
      });
      committing = fields.disabled = cancel.disabled = false;
      dialog.syncState();
    }
    dialog.oncancel = event => { if (committing) event.preventDefault(); };
    dialog.onclose = () => dialog.remove();
    document.body.append(dialog);
    dialog.showModal();
    if (permission) request(false,true);
  }

  function question(title, detail, options, initial=null) {
    const dialog = byId('file-question');
    if (dialog.open) return Promise.resolve(null);
    const input = byId('file-answer');
    byId('file-question-title').textContent = title;
    byId('file-question-detail').textContent = detail;
    input.hidden = input.disabled = initial === null;
    input.value = initial || '';
    byId('batch-choice').hidden = initial !== null;
    byId('conflict-batch').checked = false;
    byId('file-question-actions').replaceChildren(...[['','取消'],...options].map(([value,label]) => {
      const button = node('button', label);
      button.value = value;
      button.formNoValidate = !value;
      if (value === 'overwrite') button.className = 'danger';
      return button;
    }));
    dialog.returnValue = '';
    return new Promise(resolve => {
      dialog.addEventListener('close', () => resolve(dialog.returnValue ? {
        choice:dialog.returnValue, value:input.value, apply:byId('conflict-batch').checked
      } : null), {once:true});
      dialog.showModal();
      if (!input.hidden) { input.select(); input.focus(); }
    });
  }
  byId('file-answer').onkeydown = e => {
    if (e.key === 'Enter' && !e.isComposing) {
      e.preventDefault(); byId('file-question-actions').lastChild.click();
    }
  };
  async function change(p, entry, op, title, directory) {
    const base = p.path, path = entry?.path, visit = p.visit;
    const full = op === 'move' || op === 'copy';
    const answer = await question(title, p.label + ' · ' + p.address + '\n' + (path || directory) + (full ? '\n输入完整目标路径，含文件名' : ''),
      [['ok','确定']], full ? path : path ? basename(path) : '');
    if (!answer || base !== p.path || visit !== p.visit) return;
    const name = answer.value;
    if (!full && (!name || name.includes('/') || name === '.' || name === '..')) {
      status(p, '请输入有效名称，不能含 /', true); return;
    }
    await run(p, '正在' + title + '…', async () => {
      const destination = full ? name : child(path ? dirname(path) : directory,name);
      if (path) await remote(p, op === 'rename' ? 'move' : op, {path,destination});
      else await remote(p, op, {path:destination});
      if (path && op !== 'copy') {
        invalidate(p,path);
        if (base === path || base.startsWith(path + '/')) {
          return load(p,destination + base.slice(path.length));
        }
      }
      p.dirs.delete(dirname(destination));
      if (!path && p.tree) p.expanded.add(directory);
      await refresh(p);
      if (op === 'rename' && p.visit === visit) rowFor(destination)?.focus();
    });
  }
  async function remove(p, entries) {
    const base = p.path, visit = p.visit;
    if (!entries.length || !await confirmAction('永久删除 ' + entries.length + ' 项？',
        p.label + ' · ' + p.address + '\n目录内的所有内容也将删除。' + entries.slice(0,5).map(e => e.path).join('、') +
        (entries.length > 5 ? '…' : ''), '永久删除') || base !== p.path || visit !== p.visit) return;
    await run(p, '删除中…', async () => {
      let done = 0;
      try {
        for (const e of entries) {
          if (!entries.some(x => x.directory && !x.link && e.path.startsWith(x.path + '/'))) {
            await remote(p, 'delete', {path:e.path,recursive:e.directory && !e.link});
            invalidate(p,e.path);
            if (base === e.path || base.startsWith(e.path + '/')) p.path = dirname(e.path);
          }
          done++;
        }
      } catch (e) { throw new Error('已处理 ' + done + ' 项。' + e.message); }
      finally { await refresh(p); }
    });
  }


  // One FIFO per connection. Cancellation is checked between protocol
  // blocks, and the server discards a partial upload on file-abort.
  function queue(p, jobs, dropped=false) {
    if (current !== p || !p.connection || p.session !== activeSessionId ||
        p.connection !== state.connection_id) return;
    if (!dropped && !active(p)) { status(p, '终端暂时忙，请空闲后重试。', true); return; }
    for (const job of jobs) {
      tasks.push({...job, dropped, connection:p.connection, session:p.session, label:p.label, address:p.address, bytes:0});
    }
    show('transfers');
    pump(p.connection);
  }
  const running = new Set();
  const onTarget = t => t.connection === current?.connection && t.session === current.session &&
    t.session === activeSessionId && t.connection === state.connection_id && state.state !== 'disconnected';
  function check(t) {
    if (t.cancelled) throw new Error('已取消');
    if (!onTarget(t) && !sessions.some(s => s.session_id === t.session &&
        s.connection_id === t.connection && s.state !== 'disconnected'))
      throw new Error('原 SSH 连接已失效');
  }
  function transferHint(error) {
    if (/断开|失效|切换|重连/.test(error)) return '请核对原主机上的结果，再重新发起传输。';
    if (/权限|许可|可写|只读|permission/i.test(error)) return '请检查源文件的读取权限和目标目录的写入权限。';
    if (/空间|磁盘|quota/i.test(error)) return '请确认两端有足够的可用空间。';
    if (/长度|校验|中断|变化|变更/.test(error)) return '请等文件写入完成，刷新目录后重试。';
    if (/取消/.test(error)) return '可以在原连接上重试。';
    if (/忙|空闲|正在|提示符/.test(error)) return '请等原终端回到空闲提示符后重试。';
    return '请在原连接核对路径和已完成的内容后重试。';
  }
  function resultButton(t) {
    if (t.upload) return button('定位','在原连接中定位上传结果',() => {
      if (!onTarget(t)) {
        t.detail.textContent = '请切回原 SSH 连接定位该文件，重连后需手动查找。';
        return;
      }
      window.revealRemotePath(t.resultPath || t.path);
    });
    const canOpen = t.handle && window.showOpenFilePicker;
    return button(canOpen ? '打开目录' : '查找下载','在本机查看已下载的文件',async () => {
      if (canOpen) {
        // A browser may show the original containing folder in a native
        // picker, but may not launch the OS file manager. Never read a pick.
        try { await window.showOpenFilePicker({startIn:t.handle}); return; }
        catch (err) { if (err.name === 'AbortError') return; }
      }
      t.detail.textContent = '请在浏览器下载记录中点“在文件夹中显示”，查找 ' + t.name;
    });
  }
  function publishing(t) {
    t.publishing = true;
    const cancel = t.bar.parentNode.querySelector('button');
    if (cancel) cancel.disabled = true;
  }
  function progress(t) {
    const elapsed = (performance.now() - t.started) / 1000;
    const speed = elapsed > 0 ? t.bytes / elapsed : 0;
    const remaining = speed && t.total ? Math.ceil((t.total - t.bytes) / speed) : null;
    const detail = t.finished ? (t.error || t.note || '已完成') :
      t.cancelled ? '取消中…' : !t.started ? (t.note || '排队中') : t.note ||
      size(t.bytes) + ' / ' + size(t.total) + (speed ? ' · ' + size(speed) + '/s' : '') +
      (remaining > 0 ? ' · 还需 ' + remaining + 's' : '');
    t.detail.textContent = t.error ? detail + ' · ' + transferHint(t.error) : detail;
    if (t.total > 0 || t.finished || !t.started)
      t.bar.value = t.finished && !t.error ? 1 : t.total ? t.bytes / t.total : 0;
    else t.bar.removeAttribute('value');
  }
  function renderTransfers() {
    const list = byId('transfers-list'), badge = byId('transfers-badge');
    const pending = tasks.filter(t => !t.finished).length;
    badge.hidden = !pending;
    badge.textContent = pending;
    list.replaceChildren();
    if (!tasks.length) list.append(node('p','暂无传输任务','file-empty'));
    for (const t of tasks) {
      const row = node('div', null, 'transfer-row');
      const heading = node('b', (t.upload ? '↑ ' : '↓ ') + t.name);
      heading.title = t.address + '\n' + (t.resultPath || t.path);
      t.detail = node('span', null, t.error ? 'error' : '');
      t.bar = node('progress');
      t.bar.max = 1;
      row.append(heading, node('small', t.label + (t.dropped ? ' · ' + t.path : '')), t.bar, t.detail);
      if (!t.finished) {
        const cancel = button('取消', '取消传输', () => {
          t.cancelled = true;
          if (!t.started) { t.finished = true; t.error = '已取消'; }
          if (t.conflict) byId('file-question').close('');
          renderTransfers();
          controls();
        });
        cancel.disabled = t.cancelled || t.publishing;
        row.append(cancel);
      } else if (t.error) {
        row.append(button('重试', '在原 SSH 连接上重新传输', () => {
          if (!onTarget(t) || !active(current)) {
            t.detail.textContent = '请切回原连接，并确认终端空闲';
            return;
          }
          Object.assign(t, {finished:false,cancelled:false,publishing:false,started:0,bytes:0,
            note:'',error:'',batch:{},skipped:0});
          pump(t.connection);
        }));
      } else if (!t.upload || t.resultPath) row.append(resultButton(t));
      progress(t);
      list.append(row);
    }
  }
  byId('transfers-clear').onclick = () => {
    for (let i=tasks.length - 1; i>=0; i--) if (tasks[i].finished) tasks.splice(i,1);
    renderTransfers();
  };
  async function pump(connection) {
    if (running.has(connection)) return;
    running.add(connection);
    for (;;) {
      const t = tasks.find(item => item.connection === connection && !item.finished);
      if (!t) break;
      if (t.dropped) {
        if (connection !== current.connection || connection !== state.connection_id) {
          t.finished = true;
          t.error = '连接已切换，取消待上传文件';
          renderTransfers();
          continue;
        }
        if (busy.has(connection) || state.file_operation || !state.manual_file_ready &&
          (state.paused || state.state !== 'ready')) {
          t.note = '等待终端空闲';
          renderTransfers();
          await new Promise(resolve => setTimeout(resolve,200));
          continue;
        }
        t.note = '';
      }
      t.started = performance.now();
      renderTransfers();
      try {
        check(t);
        if (t.upload) await sendFile(t); else await receive(t);
        if (t.upload && !t.note) t.note = size(t.bytes) + ' · 已上传';
        if (t.dropped) panels.get(connection)?.dirs.delete(t.base);
      } catch (e) { t.error = e.message; }
      t.finished = true;
      if (!t.error) delete t.file;
      renderTransfers();
    }
    running.delete(connection);
    const p = current;
    if (p.connection === connection && p.path && active(p)) {
      busy.add(connection);
      try { await refresh(p); } catch (e) { status(p, e.message, true); }
      finally { busy.delete(connection); }
    }
    sync();
  }
  async function sendFile(t) {
    // Create each ancestor explicitly so the shell checks that a pre-existing
    // entry inside the dropped tree is a directory and not a symbolic link.
    for (const path of t.parents) {
      check(t);
      await remote(t, 'mkdir', {path,parents:true});
    }
    check(t);
    if (t.folder) {
      await remote(t, 'mkdir', {path:t.path,parents:true});
      t.note = '目录已创建';
      t.resultPath = t.path;
      return;
    }
    let result = await remote(t, 'upload', {path:t.path,conflict:t.batch.policy || 'ask'});
    if (result.conflict) {
      check(t);
      t.conflict = true;
      const answer = await question('目标已存在', t.label + ' · ' + t.address + '\n' + t.path,
        [['skip','跳过'],['rename','自动重命名'],['overwrite','覆盖']]);
      t.conflict = false;
      if (!answer) throw new Error('已取消');
      check(t);
      if (answer.apply) t.batch.policy = answer.choice;
      result = await remote(t, 'upload', {path:t.path,conflict:answer.choice});
    }
    if (result.skipped) { t.note = '已跳过'; return; }
    const id = result.id;
    try {
      while (t.bytes < t.file.size) {
        check(t);
        const bytes = new Uint8Array(await t.file.slice(t.bytes,t.bytes + result.chunk_size).arrayBuffer());
        check(t);
        if (!bytes.length) throw new Error('本地文件读取中断');
        let raw = '';
        for (let i=0; i<bytes.length; i+=8192) raw += String.fromCharCode(...bytes.subarray(i,i+8192));
        await remote(t, 'write', {id,data:btoa(raw)});
        t.bytes += bytes.length;
        progress(t);
      }
      check(t);
      publishing(t);
      await remote(t, 'finish', {id});
      t.resultPath = result.path;
      if (t.path !== result.path) t.note = '已保存为 ' + basename(result.path);
    } catch (e) {
      await remote(t,'abort',{id}).catch(() => {});
      throw e;
    }
  }
  function upload(p, base, items, dropped=false) {
    if (p !== current || !dropped && base !== p.path || !base || !items.length) return;
    const batch = {};
    const jobs = items.map(({file,name}) => {
      const parts = name.split('/');
      if (parts.some(part => !part || part === '.' || part === '..')) throw new Error('文件名无效');
      const parents = [];
      let path = base;
      for (const part of parts.slice(0,-1)) { path = child(path,part); parents.push(path); }
      return {upload:true, base, path:child(base,name), name, parents, file, total:file?.size, folder:!file, batch};
    });
    queue(p, jobs,dropped);
  }
  for (const [trigger,id] of [['upload','files-input'],['folder','folder-input']]) {
    files(trigger).onclick = () => {
      const p = current, base = p.path, input = byId(id), visit = p.visit;
      p.picking = true;
      input.oncancel = () => { p.picking = false; };
      input.onchange = () => {
        p.picking = false;
        if (visit !== p.visit) { input.value = ''; return; }
        try { upload(p, base, Array.from(input.files,file => ({file,name:file.webkitRelativePath || file.name}))); }
        catch (e) { status(p,e.message,true); }
        input.value = '';
      };
      input.click();
    };
  }
  async function walkLocal(entry, prefix, items) {
    const name = prefix + entry.name;
    if (entry.isFile) {
      items.push({name,file:await new Promise((ok,fail) => entry.file(ok,fail))});
    } else if (entry.isDirectory) {
      const reader = entry.createReader(), start = items.length;
      for (;;) {
        const children = await new Promise((ok,fail) => reader.readEntries(ok,fail));
        if (!children.length) break;
        for (const item of children) await walkLocal(item, name + '/', items);
      }
      if (start === items.length) items.push({name});
    }
  }
  const panel = files('panel');
  const hint = node('div',null,'drop-hint');
  hint.hidden = true;
  panel.append(hint);
  function clearDrop() {
    panel.classList.remove('dropping');
    panel.querySelector('.drop-folder')?.classList.remove('drop-folder');
    hint.hidden = true;
  }
  let dragVisit;
  function destination(target) {
    const p = current;
    if (!panel.contains(target) || !p?.path || p.connection !== state.connection_id) return;
    if (dragVisit && p.visit !== dragVisit) return;
    const row = target.closest('.file-row[data-directory="true"]');
    if (row?.dataset.link === 'true' || hasControl(row?.dataset.path || p.path)) return;
    return {row, base:row?.dataset.path || p.path};
  }
  document.addEventListener('dragover', e => {
    if (!e.dataTransfer.types.includes('Files')) return;
    e.preventDefault();
    clearDrop();
    const target = destination(e.target);
    e.dataTransfer.dropEffect = target ? 'copy' : 'none';
    if (!target) return;
    dragVisit = current.visit;
    panel.classList.add('dropping');
    target.row?.classList.add('drop-folder');
    hint.textContent = (active(current) && !state.paused ? '松开上传' : '松开后排队上传') +
      ' · ' + current.label + ' · ' + state.target.host + '\n' + target.base;
    hint.classList.toggle('at-top',e.clientY > panel.getBoundingClientRect().top + panel.clientHeight/2);
    hint.hidden = false;
  });
  panel.ondragleave = e => { if (!panel.contains(e.relatedTarget)) clearDrop(); };
  document.addEventListener('dragend',()=>{dragVisit = null; clearDrop();});
  document.addEventListener('dragleave',e=>{
    if (!e.relatedTarget && !document.elementFromPoint(e.clientX,e.clientY)) {
      dragVisit = null;
      clearDrop();
    }
  });
  document.addEventListener('drop', async e => {
    if (!e.dataTransfer.types.includes('Files')) return;
    e.preventDefault();
    clearDrop();
    const p = current, base = destination(e.target)?.base;
    dragVisit = null;
    if (!base) return;
    const visit = p.visit;
    const items = [];
    p.picking = true;
    try {
      const entries = Array.from(e.dataTransfer.items, item => item.webkitGetAsEntry?.()).filter(Boolean);
      if (entries.length) for (const entry of entries) await walkLocal(entry,'',items);
      else for (const file of e.dataTransfer.files) items.push({file,name:file.name});
      if (p.visit === visit) upload(p,base,items,true);
    } catch (err) { status(p, err.message, true); }
    finally { p.picking = false; }
  });

  // Use a single UTF-8 ZIP (stored, no compression) for a tree or multiple
  // selections. There is no remote zip dependency or PWD change. Paths and
  // CRCs are validated here, before offering the archive to the browser.
  const table = Uint32Array.from({length:256}, (_,n) => {
    for (let i=0; i<8; i++) n = (n >>> 1) ^ (n & 1 ? 0xedb88320 : 0);
    return n;
  });
  function zipWriter(write) {
    const central = [], names = new Set();
    const encoder = new TextEncoder();
    let offset = 0;
    function fields(...values) {
      const buf = new Uint8Array(values.reduce((n,x) => n + (Array.isArray(x) ? 4 : 2),0));
      const view = new DataView(buf.buffer);
      let pos = 0;
      for (const value of values) {
        if (Array.isArray(value)) { view.setUint32(pos,value[0],true); pos+=4; }
        else { view.setUint16(pos,value,true); pos+=2; }
      }
      return buf;
    }
    async function put(block) {
      offset += block.length;
      if (offset >= 0xffffffff) throw new Error('ZIP 超出 4 GiB，请分批下载');
      await write(block);
    }
    return {
      async add(e, read) {
        const path = e.name + (e.directory ? '/' : '');
        if (names.has(path)) return;
        if (/[:\\]/.test(path) || e.name.split('/').some(p => !p || p === '.' || p === '..'))
          throw new Error('文件名不适合跨平台 ZIP，请单独下载 ' + e.name);
        names.add(path);
        const name = encoder.encode(path);
        if (name.length > 65535 || names.size >= 65535) throw new Error('ZIP 目录超限，请分批下载');
        const date = new Date((e.mtime ?? Date.now()/1000)*1000);
        const info = [20,0x808,0,(date.getHours()<<11)|(date.getMinutes()<<5)|(date.getSeconds()>>1),
          ((Math.min(2107,Math.max(1980,date.getFullYear()))-1980)<<9)|((date.getMonth()+1)<<5)|date.getDate()];
        const start = offset;
        await put(fields([0x04034b50],...info,[0],[0],[0],name.length,0));
        await put(name);
        let crc = -1, length = 0;
        if (!e.directory) await read(async bytes => {
          for (const byte of bytes) crc = table[(crc ^ byte) & 255] ^ (crc >>> 8);
          length += bytes.length;
          await put(bytes);
        });
        const stats = [[~crc],[length],[length]];
        await put(fields([0x08074b50],...stats));
        central.push(fields([0x02014b50],20,...info,...stats,name.length,0,0,0,0,[e.directory ? 16 : 0],[start]),name);
      },
      async finish() {
        const start = offset;
        for (const bytes of central) await put(bytes);
        await put(fields([0x06054b50],0,0,names.size,names.size,[offset-start],[start],0));
      }
    };
  }
  async function enumerate(t) {
    const list = [], seen = new Set(), stack = t.entries.slice();
    t.total = 0;
    t.note = '正在读取目录…';
    t.skipped = 0;
    progress(t);
    while (stack.length) {
      check(t);
      const e = stack.pop();
      if (seen.has(e.name)) continue;
      seen.add(e.name);
      if ((t.archive && e.link) || (!e.directory && !e.file)) { t.skipped++; continue; }
      list.push(e);
      if (!e.directory) { t.total += e.size || 0; continue; }
      let offset = 0;
      do {
        check(t);
        const page = await remote(t, 'list', {path:child(t.path,e.name),offset});
        for (const item of page.entries) stack.push({...item,name:child(e.name,item.name)});
        offset = page.next_offset;
      } while (offset != null);
    }
    t.note = '';
    if (!list.length) throw new Error('没有可下载的普通文件或目录');
    return list;
  }
  async function readFile(t, entry, write) {
    check(t);
    const start = await remote(t,'download',{path:child(t.path,entry.name)});
    const id = start.id;
    const before = t.bytes;
    t.total += start.size - (entry.size || 0);
    try {
      for (;;) {
        check(t);
        const block = await remote(t,'read',{id});
        if (block.eof) break;
        const bytes = Uint8Array.from(atob(block.data), c => c.charCodeAt(0));
        await write(bytes);
        t.bytes += bytes.length;
        progress(t);
      }
      if (t.bytes - before !== start.size) throw new Error('远端文件长度变化，请重试');
    } catch (e) {
      await remote(t,'abort',{id}).catch(() => {});
      throw e;
    }
  }
  async function receive(t) {
    const list = await enumerate(t);
    const chunks = [];
    const writer = t.handle ? await t.handle.createWritable() : null;
    const write = writer ? bytes => writer.write(bytes) : bytes => { chunks.push(bytes); };
    try {
      if (t.archive) {
        const zip = zipWriter(write);
        for (const e of list) {
          check(t);
          await zip.add(e, sink => readFile(t,e,sink));
        }
        await zip.finish();
      } else await readFile(t,list[0],write);
      check(t);
      publishing(t);
      if (writer) await writer.close();
      else {
        const link = node('a');
        link.href = URL.createObjectURL(new Blob(chunks,{type:t.archive ? 'application/zip' : 'application/octet-stream'}));
        link.download = t.name;
        link.click();
        setTimeout(() => URL.revokeObjectURL(link.href),60000);
      }
      t.note = size(t.bytes) + (writer ? ' · 已保存至本机' : ' · 已交付浏览器') + (t.skipped ? ' · 跳过链接或特殊文件 ' + t.skipped + ' 项' : '');
    } catch (e) { if (writer) await writer.abort().catch(() => {}); throw e; }
  }
  async function download(p, entries) {
    if (!entries.length || !active(p)) return;
    const visit = p.visit;
    // Preserve relative paths within the active directory. For selections
    // across sibling branches, root the ZIP at their common parent instead.
    let path = dirname(entries[0].path);
    for (const e of entries) while (path !== '/' && !e.path.startsWith(path + '/')) path = dirname(path);
    if (entries.length > 1 && path.startsWith(child(p.path,''))) path = p.path;
    entries = entries.map(e => ({...e,name:e.path.slice(child(path,'').length)}));
    const archive = entries.length > 1 || entries[0].directory;
    const name = (entries.length > 1 ? basename(path) || 'BastionTerm' : basename(entries[0].name)) +
      (archive ? '.zip' : '');
    try {
      const handle = window.showSaveFilePicker ? await window.showSaveFilePicker({suggestedName:name}) : null;
      if (p === current && visit === p.visit) queue(p,[{path,name,archive,handle,entries}]);
    } catch (e) { if (e.name !== 'AbortError') status(p,e.message,true); }
  }


  // The textarea owns all input (including composition and native undo).
  // A non-interactive layer renders tokens using textContent only.
  const modal = byId('file-editor'), input = editor('input'), overlay = editor('highlight');
  let doc;
  const normalized = s => s.replace(/\r\n?/g,'\n');
  function highlight() {
    const text = input.value;
    const tokens = /#[^\n]*|\/\/[^\n]*|"(?:[^"\\\n]|\\.)*"|'(?:[^'\\\n]|\\.)*'|\b(?:true|false|null|None|if|then|elif|else|fi|function|class|def|return|export|import|from|const|var|let|for|in|while|do|done|echo|sudo|server|location|listen|include)\b|\b\d+(?:\.\d+)?\b|\b[\w.-]{1,120}(?=[ \t]{0,32}[:=])/g;
    const fragment = document.createDocumentFragment();
    let start = 0, count = 0;
    for (const match of text.matchAll(tokens)) {
      if (++count > 20000) break;
      const word = match[0];
      const cls = /^[#/]/.test(word) ? 'comment' : /^["']/.test(word) ? 'string' : 'keyword';
      fragment.append(text.slice(start,match.index),node('span',word,cls));
      start = match.index + word.length;
    }
    fragment.append(text.slice(start),'\n');
    overlay.replaceChildren(fragment);
    input.onscroll();
  }
  input.onscroll = () => {
    overlay.scrollTop = input.scrollTop;
    overlay.scrollLeft = input.scrollLeft;
  };
  function dirty() { return input.value !== normalized(doc.text); }
  function updateEditor() {
    const comparing = !editor('diff').hidden;
    const busy = doc.pending;
    doc.blocked = !active(doc.p);
    const locked = busy || doc.blocked;
    draftActions.hidden = busy || !doc.conflict && !doc.blocked && !doc.localBackup;
    editor('compare').textContent = comparing ? '返回编辑' : '查看差异';
    editor('compare').disabled = locked && !comparing;
    editor('restore').disabled = locked || doc.conflict || !editor('versions').value;
    editor('save').disabled = locked || doc.conflict || comparing || !dirty();
    editor('versions').disabled = busy || comparing;
    editor('close').disabled = busy;
    for (const id of ['find','next','replacement','replace','all']) editor(id).disabled = comparing || busy;
    input.readOnly = busy;
    editor('title').textContent = (dirty() ? '● ' : '') + basename(doc.path) + '   ·   ' + dirname(doc.path);
    editor('title').title = doc.path;
  }
  input.oninput = () => { highlight(); updateEditor(); };
  editor('versions').onchange = updateEditor;
  function editMode() {
    editor('diff').hidden = true;
    overlay.hidden = input.hidden = false;
    updateEditor();
    input.focus();
    input.onscroll();
  }
  function versions() {
    const options = editor('versions');
    options.replaceChildren(new Option('当前远端版本',''));
    for (const v of doc.versions) {
      const item = new Option('备份 ' + new Date(v.date).toLocaleString('zh-CN'),v.path);
      item.title = v.path;
      options.append(item);
    }
    if (doc.versions.length) options.selectedIndex = 1;
  }
  function info(text, error=false) {
    editor('status').textContent = text;
    editor('status').classList.toggle('error', error);
  }
  function openEditor(p, path) {
    const visit = p.visit;
    run(p, '正在读取文本…', async () => {
      const result = await remote(p,'open',{path});
      if (current !== p || visit !== p.visit) return;
      const key = 'backups.' + JSON.stringify([p.host,path]);
      doc = {...result, p, path, key, versions:stored(key,[])};
      input.value = result.text;
      input.setSelectionRange(0,0);
      editor('find').value = editor('replacement').value = '';
      versions();
      info('UTF-8 · ' + size(new TextEncoder().encode(result.text).length) + ' · 保存时自动创建远端备份');
      modal.showModal();
      editMode();
      highlight();
      status(p,'');
    });
  }
  async function closeEditor() {
    if (doc.pending || dirty() && !await confirmAction('放弃未保存的修改？',doc.path,'放弃修改')) return;
    modal.close();
    input.value = '';
    overlay.replaceChildren();
    editor('diff').replaceChildren();
    doc = null;
  }
  modal.oncancel = event => { event.preventDefault(); closeEditor(); };
  editor('close').onclick = closeEditor;
  window.fileRisks = sessionId => {
    const includes = target => !sessionId || sessionId === target.session;
    const items = tasks.filter(t => includes(t) && !t.finished).map(t =>
      t.label + ' · ' + (t.started ? '' : '待') + (t.upload ? '上传 ' : '下载 ') + t.name);
    if (doc && includes(doc.p) && (doc.pending || dirty()))
      items.push(doc.p.label + (dirty() ? ' · 未保存 ' : ' · 正在编辑 ') + doc.path);
    for (const p of panels.values()) {
      if (includes(p) && busy.has(p.connection) && !(doc?.pending && doc.p === p))
        items.push(p.label + ' · 正在执行文件操作');
    }
    return items;
  };
  window.addEventListener('beforeunload', event => {
    if (window.fileRisks().length) { event.preventDefault(); event.returnValue = true; }
  });
  function find(replace=false) {
    const term = editor('find').value;
    if (!term) { editor('find').focus(); return; }
    if (replace && input.value.slice(input.selectionStart,input.selectionEnd) === term) {
      input.setRangeText(editor('replacement').value,input.selectionStart,input.selectionEnd,'end');
      input.oninput();
    }
    let index = input.value.indexOf(term, input.selectionEnd);
    if (index < 0) index = input.value.indexOf(term);
    if (index < 0) { info(replace ? '没有更多匹配项' : '没有匹配项'); return; }
    input.focus();
    input.setSelectionRange(index,index + term.length);
    const row = input.value.slice(0,index).split('\n').length - 1;
    input.scrollTop = row * parseFloat(getComputedStyle(input).lineHeight) - input.clientHeight / 2;
    info('第 ' + (row + 1) + ' 行');
  }
  editor('next').onclick = () => find();
  editor('replace').onclick = () => find(true);
  editor('find').onkeydown = e => { if (e.key === 'Enter') find(); };
  editor('all').onclick = () => {
    const term = editor('find').value;
    if (!term) { editor('find').focus(); return; }
    const parts = input.value.split(term), replacement = editor('replacement').value;
    if (input.value.length + (parts.length - 1)*(replacement.length - term.length) > 1048576) {
      info('替换后的文本超过 1 MiB。',true); return;
    }
    input.value = parts.join(replacement);
    input.oninput();
    info('已替换 ' + (parts.length - 1) + ' 处');
  };
  modal.onkeydown = e => {
    if (e.isComposing || (!e.ctrlKey && !e.metaKey)) return;
    if (e.key.toLowerCase() === 's') { e.preventDefault(); editor('save').click(); }
    if (e.key.toLowerCase() === 'f') { e.preventDefault(); editor('find').select(); editor('find').focus(); }
  };
  // Trim unchanged ends first. Bound the LCS table and use one replacement
  // block for large changes instead of allocating a quadratic-size matrix.
  function diff(before, after) {
    const a = normalized(before).split('\n'), b = normalized(after).split('\n');
    let head = 0, n = a.length, m = b.length;
    while (head < n && head < m && a[head] === b[head]) head++;
    while (n > head && m > head && a[n-1] === b[m-1]) { n--; m--; }
    const view = editor('diff');
    view.replaceChildren();
    if (n === head && m === head) { view.textContent = '内容一致'; return; }
    const cols = m-head+1, cells = (n-head+1) * cols;
    const table = cells <= 1500000 ? new Uint32Array(cells) : null;
    const pos = (i,j) => (i-head)*cols + j-head;
    if (table) for (let i=n-1; i>=head; --i) for (let j=m-1; j>=head; --j)
      table[pos(i,j)] = a[i] === b[j] ? 1 + table[pos(i+1,j+1)] :
        Math.max(table[pos(i+1,j)],table[pos(i,j+1)]);
    let i=head, j=head, lines=[];
    const emit = (mark, line) => {
      lines.push(mark + ' ' + line);
      if (lines.length >= 10000) throw new Error('差异超过 10,000 行，请缩小修改范围或下载对比。');
    };
    while (i<n || j<m) {
      if (i<n && j<m && a[i] === b[j]) { emit(' ',a[i++]); j++; }
      else if (i<n && (j===m || !table || table[pos(i+1,j)] >= table[pos(i,j+1)])) emit('-',a[i++]);
      else emit('+',b[j++]);
    }
    view.append(node('b','从第 ' + (head+1) + ' 行开始 · − 所选版本 / + 编辑内容\n\n'));
    for (const line of lines) view.append(node('span',line+'\n',line[0]==='+'?'added':line[0]==='-'?'removed':''));
  }
  async function editRequest(fn) {
    if (!doc || doc.pending) return;
    if (!active(doc.p)) { info('原 SSH 连接已改变或正忙，请保留编辑内容。',true); return; }
    doc.pending = true;
    busy.add(doc.p.connection);
    updateEditor();
    try { await fn(); }
    catch (e) { info(e.message,true); }
    finally { busy.delete(doc.p.connection); doc.pending = false; updateEditor(); sync(); }
  }
  editor('compare').onclick = () => {
    if (!editor('diff').hidden) { editMode(); return; }
    editRequest(async () => {
      const path = editor('versions').value || doc.path;
      info('读取对比版本…');
      const version = await remote(doc.p, 'open', {path});
      diff(version.text,input.value);
      overlay.hidden = input.hidden = true;
      editor('diff').hidden = false;
      editor('diff').scrollTop = 0;
      info(path);
    });
  };
  function draftText() {
    const eol = doc.text.match(/\r\n?|\n/)?.[0] || '\n';
    return input.value.replaceAll('\n',eol);
  }
  const draftActions = node('div',null,'editor-bar');
  draftActions.hidden = true;
  editor('status').after(draftActions);
  draftActions.append(
    button('复制草稿','将编辑中的内容复制到剪贴板',async () => {
      const original = doc;
      try {
        await navigator.clipboard.writeText(draftText());
        if (original === doc) info('已复制本地草稿，未修改远端。');
      } catch { if (original === doc) info('复制失败，请另存草稿。',true); }
    }),
    button('另存草稿','将本地修改下载为独立草稿',() => {
      const link = node('a');
      link.href = URL.createObjectURL(new Blob([draftText()],{type:'text/plain;charset=utf-8'}));
      link.download = basename(doc.path) + '.draft';
      link.click();
      setTimeout(() => URL.revokeObjectURL(link.href),60000);
      info('已交给浏览器另存草稿，未修改远端。');
    }));
  function save(restore) {
    if (!doc || doc.conflict) return;
    editRequest(async () => {
      const {p,path,sha256} = doc, visit = p.visit;
      const backup = editor('versions').value;
      if (restore && !await confirmAction('恢复所选备份？',
          p.label + ' · ' + p.address + '\n将先备份当前远端文件。未保存的修改会丢失。' + backup,'恢复备份')) return;
      if (p !== current || p.visit !== visit) throw new Error('原连接已变化，请保留草稿。');
      info('正在校验原文件并创建备份…');
      const text = draftText();
      let result;
      try {
        result = await remote(p,restore?'restore':'save',{path,sha256,backup,text:restore ? undefined : text});
      } catch (error) {
        doc.localBackup = true;
        if (!/文件已变化|原文件已删除|目标已变更|文件版本已变更/.test(error.message)) throw error;
        doc.conflict = true;
        editor('versions').value = '';
        if (p !== current || p.visit !== visit) throw error;
        try {
          const latest = await remote(p,'open',{path});
          diff(latest.text,input.value);
          overlay.hidden = input.hidden = true;
          editor('diff').hidden = false;
          editor('diff').scrollTop = 0;
          info('远端文件已变化。− 最新远端 / + 本地草稿。请复制或另存草稿，重新打开后合并。',true);
        } catch (err) {
          info('远端文件已变化，无法显示差异。请先另存草稿。' + err.message,true);
        }
        return;
      }
      doc.localBackup = false;
      doc.text = restore ? result.text : text;
      doc.sha256 = result.sha256;
      doc.versions.unshift({path:result.backup,date:Date.now()});
      const saved = remember(doc.key,doc.versions);
      if (restore) input.value = result.text;
      versions();
      editMode();
      highlight();
      info((restore ? '已恢复' : '已保存') + (saved ? ' · 备份 ' : ' · 请记下备份路径 ') + result.backup);
      p.dirs.delete(dirname(path));
      try { await refresh(p); } catch (e) { status(p,e.message,true); }
    });
  }
  editor('save').onclick = () => save(false);
  editor('restore').onclick = () => save(true);
})();

