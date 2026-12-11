(() => {
  if (self !== top || !['m.youtube.com', 'www.youtube.com', 'consent.youtube.com'].includes(location.hostname)) return;
  const bridge = window.chrome.webview;
  const options = 'a[href],button,input:not([type=hidden]),[role=button],[role=tab],summary,video,ytm-search-box,[class*="search-box"],[class*="searchbox"],[aria-label*="search" i]';
  const searchField = 'input[type=search],input[name=search_query],input[placeholder*="search" i],input[aria-label*="search" i]';
  let current, picker, ring, expanded, expansionStyle, fullscreenButton, active = true, keyIndex = 0;
  const keys = [...'abcdefghijklmnopqrstuvwxyz', ...'0123456789', 'Space', 'Erase', 'Search', 'Cancel'];

  function fitViewport() {
    const style = document.createElement('style');
    style.textContent = 'html{overflow-x:clip!important;scrollbar-width:none!important}' +
      'html::-webkit-scrollbar,body::-webkit-scrollbar{display:none!important}' +
      'body{overflow-x:clip!important;scrollbar-width:none!important}';
    document.head.append(style);
  }
  if (document.head) fitViewport();
  else document.addEventListener('DOMContentLoaded', fitViewport, {once:true});

  function hitPoint(node) {
    const rect = node.getBoundingClientRect();
    if (rect.width < 12 || rect.height < 12 || rect.bottom < 0 || rect.top > innerHeight
        || rect.right < 0 || rect.left > innerWidth || node.matches(':disabled,[aria-disabled=true]')) return null;
    const left = Math.max(0, rect.left);
    const top = Math.max(0, rect.top);
    const right = Math.min(innerWidth - 1, rect.right);
    const bottom = Math.min(innerHeight - 1, rect.bottom);
    for (const [dx, dy] of [[.5,.5],[.25,.5],[.75,.5],[.5,.25],[.5,.75]]) {
      const x = left + (right - left) * dx;
      const y = top + (bottom - top) * dy;
      const hit = document.elementFromPoint(x, y);
      if (hit && (node === hit || node.contains(hit))) return [x,y];
    }
    return null;
  }

  const visible = node => !!hitPoint(node);

  function targets() {
    return [...document.querySelectorAll(options)].filter(visible);
  }

  function highlight(node) {
    current = node;
    if (!node || picker) { ring?.remove(); return; }
    const bounds = node.getBoundingClientRect();
    if (!ring) {
      ring = document.createElement('div');
      ring.setAttribute('aria-hidden', 'true');
      ring.style.cssText = 'position:fixed;pointer-events:none;z-index:2147483647;box-sizing:border-box;border:3px solid #73eaff;border-radius:8px;box-shadow:0 0 2px 2px #111';
    }
    Object.assign(ring.style, {left: Math.max(0, bounds.left) + 'px', top: Math.max(0, bounds.top) + 'px',
      width: Math.min(innerWidth, bounds.right) - Math.max(0, bounds.left) + 'px',
      height: Math.min(innerHeight, bounds.bottom) - Math.max(0, bounds.top) + 'px'});
    const container = document.fullscreenElement || document.body;
    if (ring.parentElement !== container) container?.append(ring);
  }

  function position(node) {
    const r = node.getBoundingClientRect();
    return [r.left + r.width / 2, r.top + r.height / 2];
  }

  function isSearchControl(node) {
    if (node.matches(searchField)) return true;
    const label = node.getAttribute('aria-label') || node.getAttribute('title') || node.innerText || '';
    return /^(open )?search( youtube)?$/i.test(label.trim()) || node.matches('ytm-search-box');
  }

  function initial(list) {
    return list.find(node => /^(read more|reject all|accept all)$/i.test((node.innerText || '').trim()))
      || list.filter(isSearchControl).sort((a,b) => b.getBoundingClientRect().width - a.getBoundingClientRect().width)[0]
      || list[0];
  }

  function move(command) {
    const list = targets();
    if (!list.includes(current)) {
      highlight(initial(list));
      return;
    }
    let [x, y] = position(current);
    const vertical = command === 2 || command === 3;
    const sign = command === 2 || command === 4 ? -1 : 1;
    let target, score = Infinity;
    for (const candidate of list) {
      if (candidate === current) continue;
      const [cx, cy] = position(candidate);
      const forward = sign * (vertical ? cy - y : cx - x);
      const across = Math.abs(vertical ? cx - x : cy - y);
      if (forward < 8 || across > forward * 2 + 24) continue;
      const distance = forward + across * 3;
      if (distance < score) { target = candidate; score = distance; }
    }
    if (target) { highlight(target); return; }
    if (vertical) {
      const panel = current.closest('ytm-app,ytd-app')?.querySelector('[style*="overflow"]');
      const dy = sign * Math.round(innerHeight * 0.62);
      if (panel && panel.scrollHeight > panel.clientHeight + 10) panel.scrollBy(0, dy);
      else window.scrollBy(0, dy);
      const next = targets().filter(node => {
        if (node === current) return false;
        const [, cy] = position(node);
        return cy > innerHeight * 0.12 && cy < innerHeight * 0.88;
      }).sort((a,b) => Math.abs(position(a)[1] - innerHeight * 0.5) - Math.abs(position(b)[1] - innerHeight * 0.5));
      if (next.length) highlight(next[0]);
    }
  }
  function keyboard(input) {
    const dialog = document.createElement('dialog');
    dialog.style.cssText = 'width:min(90vw,540px);box-sizing:border-box;background:#222;color:white;padding:16px;border:1px solid #777;border-radius:16px;font:18px system-ui';
    const output = document.createElement('input');
    output.type = 'text';
    output.placeholder = 'Search YouTube';
    output.value = input.value || '';
    output.maxLength = 120;
    output.style.cssText = 'box-sizing:border-box;width:100%;margin-bottom:12px;padding:8px;font:inherit;background:#fff;color:#111;border:1px solid #aaa;border-radius:6px';
    const grid = document.createElement('div');
    grid.style.cssText = 'display:grid;grid-template-columns:repeat(6,minmax(0,1fr));gap:4px';
    const buttons = keys.map(label => {
      const button = document.createElement('button');
      button.textContent = label;
      button.style.cssText = 'font:inherit;font-size:clamp(12px,3.5vw,18px);min-height:39px;padding:2px;border-radius:5px;background:#383838;color:white;border:2px solid transparent';
      button.addEventListener('click', () => enter(label));
      grid.append(button);
      return button;
    });
    function dismiss() {
      dialog.close();
      dialog.remove();
      picker = undefined;
      bridge.postMessage({typing: false});
    }
    function enter(label) {
      if (label === 'Search' && output.value.trim()) {
        const query = output.value.trim();
        dismiss();
        location.assign('/results?search_query=' + encodeURIComponent(query));
      } else if (label === 'Cancel') dismiss();
      else if (label === 'Erase') output.value = output.value.slice(0,-1);
      else if (output.value.length < output.maxLength && label !== 'Search')
        output.value += label === 'Space' ? ' ' : label;
    }
    dialog.append(output, grid);
    document.body.append(dialog);
    dialog.showModal();
    ring?.remove();
    bridge.postMessage({typing: true});
    keyIndex = 0;
    function focusKey() {
      buttons.forEach((button,index) => {
        button.style.borderColor = index === keyIndex ? '#73eaff' : 'transparent';
        button.style.background = index === keyIndex ? '#174657' : '#383838';
      });
      buttons[keyIndex].focus();
    }
    focusKey();
    picker = {dismiss, type(key) {
      if (key === 'Enter') enter('Search');
      else if (key === 'Backspace') enter('Erase');
      else if (key === 'Escape') dismiss();
      else if (output.value.length < output.maxLength) output.value += key;
    }, move(command) {
      const length = keys.length;
      if (command === 6) { enter(keys[keyIndex]); return; }
      if (command === 2 && keyIndex >= 6) keyIndex -= 6;
      if (command === 3 && (Math.floor(keyIndex / 6) + 1) * 6 < length) keyIndex = Math.min(keyIndex + 6, length - 1);
      if (command === 4 && keyIndex % 6) keyIndex--;
      if (command === 5 && keyIndex % 6 !== 5 && keyIndex + 1 < length) keyIndex++;
      focusKey();
    }};
  }

  function select() {
    if (!current?.isConnected || !visible(current)) highlight(initial(targets()));
    if (!current) return;
    if (isSearchControl(current)) {
      const field = current.matches(searchField) ? current : current.querySelector(searchField);
      keyboard(field || {value: new URLSearchParams(location.search).get('search_query') || ''});
      return;
    }
    const [x, y] = hitPoint(current);
    bridge.postMessage({click: [Math.floor(x), Math.floor(y)]});
    highlight(current);
    setTimeout(() => {
      const field = document.querySelector(searchField);
      if (!picker && field && document.activeElement === field && visible(field)) keyboard(field);
    }, 180);
  }

  const videoPage = () => ['/watch','/live','/shorts'].some(path => location.pathname.startsWith(path));

  function positionFullscreenButton() {
    const video = active && !expanded && !picker && !document.fullscreenElement && videoPage()
      && [...document.querySelectorAll('video')].find(item => item.getBoundingClientRect().width > 0);
    if (!video) { fullscreenButton?.remove(); return; }
    const box = video.getBoundingClientRect();
    if (box.bottom < 78 || box.top > innerHeight - 80) { fullscreenButton?.remove(); return; }
    if (!fullscreenButton) {
      fullscreenButton = document.createElement('button');
      fullscreenButton.textContent = 'Fullscreen (X)';
      fullscreenButton.style.cssText =
        'position:fixed;z-index:2147483646;padding:7px 11px;border:1px solid #fff;border-radius:8px;color:#fff;background:#111d;font:600 14px system-ui';
      fullscreenButton.addEventListener('click', toggleFullscreen);
    }
    fullscreenButton.style.top = Math.min(innerHeight - 40, Math.max(44, box.bottom - 42)) + 'px';
    fullscreenButton.style.right = Math.max(8, innerWidth - box.right + 8) + 'px';
    if (!fullscreenButton.isConnected) document.body?.append(fullscreenButton);
  }

  function endExpansion() {
    if (!expanded) return;
    expanded.classList.remove('scorpion-expanded-video');
    document.documentElement.classList.remove('scorpion-video-open');
    expanded = undefined;
  }

  function toggleFullscreen() {
    if (document.fullscreenElement) {
      document.exitFullscreen().then(endExpansion).catch(() => bridge.postMessage({escape: true}));
      return true;
    }
    if (expanded) { endExpansion(); return true; }
    if (!videoPage()) return false;
    const size = element => {
      const bounds = element.getBoundingClientRect();
      return bounds.width * bounds.height;
    };
    const video = [...document.querySelectorAll('video')].filter(item => size(item) > 0)
      .sort((left, right) => size(right) - size(left))[0];
    const target = video?.closest('.html5-video-player') || video ||
      [...document.querySelectorAll('#player, #player-container')].find(item => size(item) > 30_000);
    if (!target) return false;
    if (!expansionStyle) {
      expansionStyle = document.createElement('style');
      expansionStyle.textContent =
        'html.scorpion-video-open{overflow:hidden!important;background:#000!important}' +
        'html.scorpion-video-open body *{visibility:hidden!important}' +
        'html.scorpion-video-open .scorpion-expanded-video,html.scorpion-video-open .scorpion-expanded-video *{visibility:visible!important}' +
        '.scorpion-expanded-video{position:fixed!important;inset:0!important;width:100vw!important;height:100vh!important;max-width:none!important;max-height:none!important;z-index:2147483646!important;background:#000!important;transform:none!important;margin:0!important;object-fit:contain!important}' +
        '.scorpion-expanded-video .html5-video-container{position:absolute!important;inset:0!important;width:100%!important;height:100%!important;overflow:visible!important}' +
        '.scorpion-expanded-video video{display:block!important;visibility:visible!important;position:absolute!important;inset:0!important;width:100%!important;height:100%!important;max-width:none!important;max-height:none!important;object-fit:contain!important}';
      document.head.append(expansionStyle);
    }
    expanded = target;
    expanded.classList.add('scorpion-expanded-video');
    document.documentElement.classList.add('scorpion-video-open');
    highlight(undefined);
    return true;
  }

  window.scorpionToggleVideoFullscreen = toggleFullscreen;

  function expandedInput(command) {
    const video = expanded.matches('video') ? expanded : expanded.querySelector('video');
    if (!video) { endExpansion(); return; }
    if (command === 6) {
      if (video.paused) {
        const [x,y] = position(video);
        bridge.postMessage({click: [Math.floor(x), Math.floor(y)]});
      } else video.pause();
    }
    if (command === 4 || command === 5) {
      video.currentTime = Math.max(0, Math.min(video.duration || Infinity, video.currentTime + (command === 4 ? -10 : 10)));
    }
  }

  function back() {
    if (picker) { picker.dismiss(); return; }
    if (expanded || document.fullscreenElement) { toggleFullscreen(); return; }
    const menu = [...document.querySelectorAll(
      'dialog[open],[role=dialog],[aria-modal=true],ytm-menu-popup-renderer,ytm-bottom-sheet-renderer,ytm-engagement-panel'
    )].find(visible);
    if (menu) {
      const dismiss = [...menu.querySelectorAll('button,[role=button]')].find(button =>
        /^(back|close|cancel|done|dismiss)( menu| panel| dialog)?$/i.test(
          (button.getAttribute('aria-label') || button.innerText || '').trim()) && visible(button));
      if (dismiss) { dismiss.click(); return; }
      bridge.postMessage({escape: true});
      setTimeout(() => {
        if (active && menu.isConnected && visible(menu))
          bridge.postMessage(location.pathname === '/' ? {exit: true} : {back: true});
      }, 250);
      return;
    }
    bridge.postMessage(location.pathname === '/' ? {exit: true} : {back: true});
  }

  bridge.addEventListener('message', ({data}) => {
    if (data.kind === 'close') {
      active = false;
      picker?.dismiss();
      endExpansion();
      highlight(undefined);
      for (const video of document.querySelectorAll('video')) video.pause();
      if (document.fullscreenElement) document.exitFullscreen().catch(() => {});
    } else if (data.kind === 'open') {
      active = true;
      highlight(initial(targets()));
    } else if (data.kind === 'key') {
      if (!picker) {
        const field = [...document.querySelectorAll(searchField)].find(visible);
        if (field) keyboard(field);
      }
      picker?.type(data.key);
    } else if (data.kind === 'pad') {
      active = true;
      if (data.command === 7) back();
      else if (data.command === 8) toggleFullscreen();
      else if (picker) picker.move(data.command);
      else if (expanded) expandedInput(data.command);
      else if (data.command === 6) select();
      else move(data.command);
    }
  });
  setInterval(() => {
    if (expanded && (!expanded.isConnected || !videoPage())) endExpansion();
    positionFullscreenButton();
    if (active && !picker && !expanded)
      highlight(current?.isConnected && visible(current) ? current : initial(targets()));
  }, 250);
})();
