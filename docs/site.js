'use strict';
const $ = (selector, root = document) => root.querySelector(selector);
const all = (selector, root = document) => [...root.querySelectorAll(selector)];
const reducedMotion = matchMedia('(prefers-reduced-motion: reduce)');
const settleMotion = {duration:180, easing:'cubic-bezier(.22,.8,.28,1)'};

// 站内共用的线性图标，离线也能显示。
const paths = {
  plus:'M4 12h16M12 4v16',minus:'M4 12h16',close:'M5 5l14 14M5 19 19 5',
  eye:'M2 12Q12 -4 22 12Q12 28 2 12ZM15 12a3 3 0 1 1-6 0 3 3 0 1 1 6 0',
  mic:'M9 5a3 3 0 0 1 6 0v6a3 3 0 0 1-6 0ZM5 10a7 7 0 0 0 14 0M12 17v5',
  speaker:'M3 9h4l5-5v16l-5-5H3ZM16 8q4 4 0 8M19 5q7 7 0 14',
  pause:'M8 5v14M16 5v14',
  right:'m9 6 6 6-6 6',down:'m6 9 6 6 6-6',up:'M12 20V4m-7 7 7-7 7 7',
  arrowright:'M3 12h18m-7-7 7 7-7 7', external:'M6 18 18 6M6 6h12v12',
  menu:'M3 6h18M3 12h18M3 18h18',play:'M9 6.5 18 12l-9 5.5ZM22 12a10 10 0 1 1-20 0 10 10 0 1 1 20 0Z',
  crop:'M3 8V4a1 1 0 0 1 1-1h4m8 0h4a1 1 0 0 1 1 1v4m0 8v4a1 1 0 0 1-1 1h-4m-8 0H4a1 1 0 0 1-1-1v-4m5-4h8m-4-4v8',
  box:'M3 5h18v14H3z',ellipse:'M22 12a10 8 0 1 1-20 0 10 8 0 1 1 20 0',
  arrow:'M4 20 20 4M7 4h13v13',pen:'m15 5 4 4M4 16 17 3q1-1 2 0l2 2q1 1 0 2L8 20l-5 1Z',
  pixel:'M3 3h5v5H3zm6.5 6.5h5v5h-5zM16 3h5v5h-5zM3 16h5v5H3zm13 0h5v5h-5z',
  undo:'M3 10h11a6 6 0 0 1 0 12h-3M9 4l-6 6 6 6',
  pin:'m14 3 7 7-2 1-2 1-4 6-7-7 6-4zM9.5 14.5 3 21',
  save:'M3 3h14l4 4v14H3zM7 3v7h9V3M8 21v-7h8v7',
  copy:'M9 9h12v12H9zM6 15H3V3h12v3',
  reset:'M3 11a9 9 0 1 1 2 7M3 4v7h7',
  monitor:'M2 4h20v13H2zM12 17v4m-5 0h10',
  sun:'M17 12a5 5 0 1 1-10 0 5 5 0 1 1 10 0ZM12 2v2m0 16v2M2 12h2m16 0h2M5 5l1.4 1.4m11.2 11.2L19 19M5 19l1.4-1.4M17.6 6.4 19 5',
  moon:'M21 13a9.2 9.2 0 1 1-10-10 7.6 7.6 0 0 0 10 10Z',
  scan:'M3 7V3h4m10 0h4v4M3 17v4h4m10 0h4v-4M7 8h10m-5 0v9m-2 0h4',
  scroll:'M3 3h18v18H3zM8 7h8m-8 5h8m-8 5h5',
  video:'M3 5h12v14H3zM15 10l6-4v12l-6-4',
  mouse:'M5 10a7 7 0 0 1 14 0v4a7 7 0 1 1-14 0ZM12 7v4',
  hand:'M9 11V4a1.5 1.5 0 0 1 3 0v8-4a1.5 1.5 0 0 1 3 0v4-2a1.5 1.5 0 0 1 3 0v3-1a1.5 1.5 0 0 1 3 0v3c0 4-2 7-7 7-4 0-6-2-10-8q-.5-3 2-2l3 3z',
  tray:'m3 11 4-7h10l4 7v9H3zm0 0h5l2 3h4l2-3h5',
  folder:'M2 6a2 2 0 0 1 2-2h6l3 3h7a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2ZM2 10h20',
  keyboard:'M2 5h20v14H2zM6 9h.1m4 0h.1m4 0h.1m4 0h.1M6 12h.1m4 0h.1m4 0h.1m4 0h.1M8 15h8',
  sliders:'M3 6h7m4 0h7M3 12h12m4 0h2M3 18h3m4 0h11M10 4v4m8 2v4M7 16v4',
  terminal:'M2 4h20v16H2zm4 4 4 4-4 4m7 0h5',
  download:'M12 3v12m-5-5 5 5 5-5M3 15v6h18v-6',code:'m7 7-5 5 5 5m10-10 5 5-5 5m-4-14-4 18',
  search:'M18 10a8 8 0 1 1-16 0 8 8 0 1 1 16 0Zm-2 6 6 6',
};
const solid = {
  stop:'M5 5h14v14H5z',
  github:'M12 .7a11.6 11.6 0 0 0-3.67 22.61c.58.1.8-.25.8-.56v-2.16c-3.25.7-3.92-1.37-3.92-1.37-.53-1.34-1.29-1.7-1.29-1.7-1.05-.72.08-.7.08-.7 1.16.08 1.77 1.2 1.77 1.2 1.03 1.76 2.7 1.25 3.38.96.1-.75.4-1.26.73-1.55-2.59-.3-5.31-1.29-5.31-5.74 0-1.27.45-2.31 1.2-3.13-.12-.3-.52-1.48.11-3.09 0 0 .98-.31 3.2 1.2a11.1 11.1 0 0 1 5.84 0c2.22-1.51 3.2-1.2 3.2-1.2.63 1.61.23 2.79.11 3.09a4.5 4.5 0 0 1 1.2 3.13c0 4.46-2.73 5.44-5.33 5.73.42.36.79 1.07.79 2.16v3.17c0 .31.22.67.81.56A11.6 11.6 0 0 0 12 .7Z',
  windows:'M1 1h10.2v10.2H1zm11.8 0H23v10.2H12.8zM1 12.8h10.2V23H1zm11.8 0H23V23H12.8z',
  apple:'M12 6c-.1-2.6 2-5 4.7-5.4.1 2.7-2 5-4.7 5.4ZM20.6 8.1c-3.9 2.3-3.4 7.1.6 8.7-1.2 3.1-3.2 6.2-5.4 6.2-1.3 0-2.2-.9-3.8-.9-1.5 0-2.7.9-3.8.9C5.6 23 2.6 17.3 2.6 12.7c0-4 2.5-6.4 5.6-6.4 1.6 0 3 1 3.9 1 1.1 0 2.5-1.1 4.3-1.1 1.6 0 3.1.6 4.2 1.9Z',
  dot:'M20 12a8 8 0 1 1-16 0 8 8 0 1 1 16 0',
  pixel:paths.pixel, cursor:'M3 2 20 14l-7.8.6L8 21Z',
  arrowCursor:'M4 2v18l5-5 3.6 7 3.8-2-3.8-7H20Z'
};
function icon(el, id, label) {
  el.dataset.i = id;
  if (label) el.setAttribute('aria-label',label);
  const fill = solid[id] ? 'currentColor' : 'none';
  const stroke = id === 'cursor' ? '#122d31' : solid[id] ? 'none' : 'currentColor';
  el.innerHTML = '<svg aria-hidden="true" viewBox="0 0 24 24" fill="'+fill+'" stroke="'+stroke+'" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="'+(solid[id]||paths[id])+'"/></svg>';
}
for (const el of all('[data-i]')) icon(el,el.dataset.i);
document.addEventListener('dragstart', e => {
  if (!e.target.matches?.('input,textarea')) e.preventDefault();
});
const nav = $('#nav'), menu = $('.features-menu'), hamburger = $('.hamburger');
const theme = $('.theme');
function toggleNav(open) {
  nav.classList.toggle('open', open);
  hamburger.setAttribute('aria-expanded', open);
  hamburger.setAttribute('aria-label', open ? '收起导航' : '展开导航');
  if (!open) menu.open = false;
}
hamburger.onclick = () => toggleNav(!nav.classList.contains('open'));
document.addEventListener('click', e => {
  if (!theme.contains(e.target)) theme.open = false;
  if (!e.target.closest('.mast') || e.target.closest('a,.theme')) toggleNav(false);
  else if (!menu.contains(e.target)) menu.open = false;
});
document.addEventListener('keydown', e => {
  if (e.key !== 'Escape') return;
  if (theme.open) {
    theme.open = false;
    $('summary',theme).focus({preventScroll:true});
  }
  toggleNav(false);
});

function trackSections(sections, links) {
  const observer = new IntersectionObserver(entries => {
    const current = entries.find(item => item.isIntersecting);
    if (!current) return;
    const active = sections.indexOf(current.target);
    links.forEach((link,i) => {
      if (i === active) link.setAttribute('aria-current','location');
      else link.removeAttribute('aria-current');
    });
  },{rootMargin:'-17% 0px -64% 0px'});
  sections.forEach(section => observer.observe(section));
}

let toastTimer;
function toast(message) {
  const el = $('#toast');
  el.textContent = message;
  el.classList.add('show');
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => el.classList.remove('show'), 2300);
}

const clamp = (n, min, max) => Math.max(min, Math.min(n,max));
function drag(el, start, move, end = () => {}) {
  let origin;
  el.addEventListener('pointerdown', e => {
    if (!e.isPrimary || e.target.closest('button')) return;
    origin = start(e);
    if (!origin) return;
    el.setPointerCapture(e.pointerId);
    e.preventDefault();
  });
  el.addEventListener('pointermove', e => {
    if (origin && el.hasPointerCapture(e.pointerId)) move(e, origin);
  });
  el.addEventListener('lostpointercapture', () => {
    if (origin) end(origin);
    origin = null;
  });
}
function movable(el, bounds) {
  drag(el, e => {
    for (const animation of el.getAnimations()) animation.finish();
    const r = el.getBoundingClientRect(), b = bounds?.getBoundingClientRect();
    return {x:e.clientX - el.offsetLeft, y:e.clientY - el.offsetTop,
      maxX:(b?.width ?? innerWidth)-r.width, maxY:(b?.height ?? innerHeight)-r.height};
  }, (e, o) => {
    el.style.left = clamp(e.clientX - o.x,0,o.maxX) + 'px';
    el.style.top = clamp(e.clientY - o.y,0,o.maxY) + 'px';
    el.style.bottom = el.style.right = 'auto';
  });
}

// 用原图坐标导出，不捕获网页上的选框、手柄和工具栏。
function capture() {
  const stage = $('.landscape'), lake = $('#lake'), shot = $('.shot'), ink = $('#ink'), tools = $('.tools',stage);
  const palette = all('[data-tool]',tools), grid = document.createElement('canvas');
  const marks = [];
  let tool = 'move', frame, pending;
  const measure = () => ({x:shot.offsetLeft, y:shot.offsetTop, w:shot.offsetWidth, h:shot.offsetHeight});
  function source() {
    const w = stage.clientWidth, h = stage.clientHeight;
    let sx = lake.naturalWidth/w, sy = lake.naturalHeight/h;
    if (getComputedStyle(lake).objectFit === 'cover') sx = sy = Math.min(sx,sy);
    const x = frame.x*sx + (lake.naturalWidth - w*sx)*.5;
    const y = frame.y*sy + (lake.naturalHeight - h*sy)*.66;
    return [x,y,Math.round(frame.w*sx),Math.round(frame.h*sy)];
  }
  function redraw() {
    pending = 0;
    const [x,y,w,h] = source();
    if (ink.width !== w || ink.height !== h) {
      ink.width = w;
      ink.height = h;
      $('.measure').textContent = w + ' × ' + h;
    }
    const c = ink.getContext('2d');
    c.clearRect(0,0,w,h);
    c.lineWidth = Math.max(3, w/frame.w * 3);
    c.lineCap = c.lineJoin = 'round';
    c.strokeStyle = c.fillStyle = '#ff5048';
    for (const {type,points} of marks) {
      const [a,b] = points[0], [u,v] = points.at(-1);
      const l = a*w, t = b*h, dx = (u-a)*w, dy = (v-b)*h;
      c.beginPath();
      if (type === 'box') c.rect(l,t,dx,dy);
      if (type === 'ellipse') c.ellipse(l+dx/2,t+dy/2,Math.abs(dx/2),Math.abs(dy/2),0,0,Math.PI*2);
      if (type === 'pen') for (const [px,py] of points) c.lineTo(px*w,py*h);
      if (type === 'arrow') {
        const angle = Math.atan2(dy,dx), len = Math.min(Math.hypot(dx,dy)*.55,c.lineWidth*5);
        c.moveTo(l,t);
        c.lineTo(u*w,v*h);
        for (const side of [-.48,.48]) {
          c.moveTo(u*w,v*h);
          c.lineTo(u*w-len*Math.cos(angle+side),v*h-len*Math.sin(angle+side));
        }
      }
      if (type === 'pixel' && dx && dy) {
        grid.width = Math.max(1,Math.round(Math.abs(dx)/12));
        grid.height = Math.max(1,Math.round(Math.abs(dy)/12));
        grid.getContext('2d').drawImage(lake,x+l,y+t,dx,dy,0,0,grid.width,grid.height);
        c.imageSmoothingEnabled = false;
        c.drawImage(grid,l,t,dx,dy);
      }
      c.stroke();
    }
  }
  function layout(next) {
    if (next) {
      const {x,y,w,h} = next, half = tools.offsetWidth/2 + 5;
      Object.assign(shot.style,{left:x+'px',top:y+'px',width:w+'px',height:h+'px'});
      tools.style.left = clamp(x+w/2,half,stage.clientWidth-half)+'px';
      tools.style.top = (y+h+17)+'px';
    } else {
      shot.removeAttribute('style');
      tools.removeAttribute('style');
    }
    frame = next || measure();
    if (!pending) pending = requestAnimationFrame(redraw);
  }
  function select(name) {
    tool = name;
    for (const b of palette) b.setAttribute('aria-pressed',b.dataset.tool === name);
    shot.classList.toggle('draw',name !== 'move');
  }
  function engage() {
    // 拖动或标注时立即接管选区，避免入场或复位动画影响指针坐标。
    for (const el of [shot,tools]) for (const motion of el.getAnimations()) motion.finish();
    shot.classList.add('used');
  }
  function reset() {
    const old = frame, left = tools.offsetLeft, top = tools.offsetTop;
    shot.classList.remove('used');
    marks.length = 0;
    select('move');
    layout();
    if (!old || reducedMotion.matches) return;
    const delta = (x,y) => x+'px '+y+'px';
    shot.animate([
      {translate:delta(old.x-frame.x,old.y-frame.y),scale:old.w/frame.w+' '+old.h/frame.h},
      {translate:'0 0',scale:1}
    ],settleMotion);
    tools.animate({translate:[delta(left-tools.offsetLeft,top-tools.offsetTop),'0 0']},settleMotion);
  }
  function shift(o,dx,dy) {
    const maxY = stage.clientHeight - tools.offsetHeight - 28;
    let {x,y,w,h,edge = ''} = o;
    if (!edge) {
      x = clamp(x+dx,8,stage.clientWidth-w-8);
      y = clamp(y+dy,stage.clientHeight*.32,maxY-h);
    }
    if (edge.includes('e')) w = clamp(w+dx,85,stage.clientWidth-x-8);
    if (edge.includes('s')) h = clamp(h+dy,60,maxY-y);
    if (edge.includes('w')) {
      const left = clamp(x+dx,8,x+w-85);
      w += x-left; x = left;
    }
    if (edge.includes('n')) {
      const top = clamp(y+dy,stage.clientHeight*.32,y+h-60);
      h += y-top; y = top;
    }
    layout({x,y,w,h});
  }
  const point = (e,r) => [clamp((e.clientX-r.left)/r.width,0,1),clamp((e.clientY-r.top)/r.height,0,1)];
  drag(shot, e => {
    if (e.button !== 0) return;
    engage();
    const edge = e.target.dataset.edge;
    if (edge || tool === 'move') return {...frame,edge,px:e.clientX,py:e.clientY};
    const r = shot.getBoundingClientRect(), mark = {type:tool, points:[point(e,r)]};
    marks.push(mark);
    return {r,mark};
  }, (e,o) => {
    if (!o.mark) return shift(o,e.clientX-o.px,e.clientY-o.py);
    const {type,points} = o.mark;
    points[type === 'pen' ? points.length : 1] = point(e,o.r);
    if (!pending) pending = requestAnimationFrame(redraw);
  }, o => {
    if (o.mark?.points.length === 1) marks.pop();
  });
  shot.onkeydown = e => {
    const dir = {ArrowLeft:[-4,0],ArrowRight:[4,0],ArrowUp:[0,-4],ArrowDown:[0,4]}[e.key];
    if (dir) { e.preventDefault(); engage(); shift(frame,...dir); }
  };
  tools.onclick = e => {
    const b = e.target.closest('button');
    if (!b) return;
    const {action,tool:name} = b.dataset;
    engage();
    if (name) {
      select(tool === name ? 'move' : name);
      toast(tool === 'move' ? '拖动选区或边角调整范围' : '在选区中拖动绘制' + b.getAttribute('aria-label'));
      return;
    }
    if (action === 'reset') return reset();
    if (action === 'undo') {
      if (!marks.pop()) toast('暂无标注可撤销');
      return redraw();
    }
    exportImage(action,lake,source(),ink);
  };
  new ResizeObserver(() => layout()).observe(stage);
  reset();
}

// 选区、贴图和长截图共用裁剪与导出。
async function exportImage(action, image, [x,y,w,h], ink) {
  const result = document.createElement('canvas');
  result.width = w;
  result.height = h;
  const ctx = result.getContext('2d');
  ctx.drawImage(image,x,y,w,h,0,0,w,h);
  if (ink) ctx.drawImage(ink,0,0);
  if (action === 'pin') {
    $('.cutout')?.remove();
    const pin = document.createElement('div');
    pin.className = 'cutout';
    pin.innerHTML = '<button aria-label="关闭贴图">×</button>';
    pin.append(result);
    document.body.append(pin);
    $('button',pin).onclick = () => pin.remove();
    movable(pin);
    return toast('已贴到网页，拖动图片即可移动');
  }
  if (action === 'save') {
    const link = document.createElement('a');
    link.download = 'ZhuoQue.png';
    try { link.href = result.toDataURL(); }
    catch { return toast('请通过网站打开演示后保存截图'); }
    link.click();
  }
  if (action === 'copy') {
    try {
      const png = new Promise(resolve => result.toBlob(resolve));
      await navigator.clipboard.write([new ClipboardItem({'image/png':png})]);
      toast('截图已复制');
    } catch { toast('浏览器未允许复制，请点击保存 PNG'); }
  }
}

// 一张画布同时用于滚动内容、缩略预览和已采集区域的导出。
function scrolling() {
  const stage = $('.scroll'), reader = $('.reader',stage), page = $('canvas',reader);
  const strip = $('.stitched'), direction = $('select',stage), play = $('#autoscroll');
  const lake = $('#lake'), sizeLabel = $('output',stage);
  let rolling, horizontal, axis, extent, length;
  function halt() {
    if (!rolling) return;
    cancelAnimationFrame(rolling);
    rolling = 0;
    icon(play,'play','自动滚动');
  }
  function update() {
    const end = (reader[axis]+reader[extent]) / reader[length];
    const size = horizontal ? page.width : page.height;
    const captured = Math.min(size,Math.round(size * end));
    const crop = (1-captured/size)*100+'%';
    strip.style.clipPath = horizontal ? 'inset(0 '+crop+' 0 0)' : 'inset(0 0 '+crop+' 0)';
    const bounds = horizontal ? [captured,page.height] : [page.width,captured];
    sizeLabel.textContent = bounds.join(' × ');
    return [0,0,...bounds];
  }
  function render() {
    if (!reader.clientWidth || !lake.naturalWidth) return;
    halt();
    horizontal = direction.selectedIndex === 1;
    stage.classList.toggle('horizontal',horizontal);
    axis = horizontal ? 'scrollLeft' : 'scrollTop';
    extent = horizontal ? 'clientWidth' : 'clientHeight';
    length = horizontal ? 'scrollWidth' : 'scrollHeight';
    const w = 600, h = 420;
    page.width = horizontal ? w*3 : w;
    page.height = horizontal ? h : h*3;
    const c = page.getContext('2d');
    c.fillStyle = '#fff';
    c.fillRect(0,0,page.width,page.height);
    for (const [i,title] of ['清晨 · 湖畔','午后 · 帆影','傍晚 · 松林'].entries()) {
      c.fillStyle = '#008e77';
      c.font = 'bold 20px sans-serif';
      c.fillText('旅行手记　/　0'+(i+1),28,42);
      c.fillStyle = '#102e2b';
      c.font = 'bold 34px sans-serif';
      c.fillText(title,28,92);
      c.drawImage(lake,(lake.naturalWidth-1120)*i/2,200,1120,560,28,120,w-56,h-148);
      c.translate(horizontal ? w : 0,horizontal ? 0 : h);
    }
    strip.width = page.width/4;
    strip.height = page.height/4;
    strip.getContext('2d').drawImage(page,0,0,strip.width,strip.height);
    reader.scrollTo(0,0);
    update();
  }
  new ResizeObserver(() => {
    if (horizontal===undefined) render();
    else if (reader.clientWidth) update();
  }).observe(stage);
  if (!lake.complete) lake.addEventListener('load',render,{once:true});
  direction.onchange = render;
  reader.onscroll = update;
  reader.onwheel = reader.onpointerdown = halt;
  $('[data-i=reset]',stage).onclick = () => { halt(); reader.scrollTo(0,0); };
  for (const b of all('[data-i=pin],[data-i=copy],[data-i=save]',stage))
    b.onclick = () => { halt(); exportImage(b.dataset.i,page,update()); };
  play.onclick = () => {
    if (rolling) return halt();
    const max = reader[length]-reader[extent];
    if (reader[axis] >= max-1) reader[axis] = 0;
    const start = performance.now(), origin = reader[axis];
    function step(now) {
      reader[axis] = origin + (now-start)*.095;
      if (reader[axis] >= max-1) halt();
      else rolling = requestAnimationFrame(step);
    }
    icon(play,'pause','暂停滚动');
    rolling = requestAnimationFrame(step);
  };
  return halt;
}

function pinDemo() {
  const stage = $('.pin'), photo = $('.photo'), opacity = $('input',stage);
  movable(photo,stage);
  // 从屏幕上的当前位置过渡到目标位置，快速滚动时接续上一次缩放。
  function settle(from) {
    if (reducedMotion.matches) return;
    for (const animation of photo.getAnimations()) animation.cancel();
    const to = photo.getBoundingClientRect();
    const dx = from.left - to.left + (from.width - to.width)/2;
    const dy = from.top - to.top + (from.height - to.height)/2;
    photo.animate([
      {translate:dx+'px '+dy+'px',scale:from.width/to.width},
      {translate:'0 0',scale:1}
    ],settleMotion);
  }
  function zoom(step) {
    const from = photo.getBoundingClientRect();
    const width = clamp((parseFloat(photo.style.width) || 40) + step,20,60);
    const cx = photo.offsetLeft + photo.offsetWidth/2, cy = photo.offsetTop + photo.offsetHeight/2;
    photo.style.width = width+'%';
    photo.style.left = clamp(cx-photo.offsetWidth/2,6,stage.clientWidth-photo.offsetWidth-6)+'px';
    photo.style.top = clamp(cy-photo.offsetHeight/2,6,stage.clientHeight-photo.offsetHeight-6)+'px';
    settle(from);
    toast('缩放至 '+width*2.5+'%');
  }
  opacity.oninput = () => {
    photo.style.opacity = opacity.value/100;
    $('output',stage).textContent = opacity.value+'%';
  };
  photo.onwheel = e => {
    e.preventDefault();
    const step = Math.sign(-e.deltaY);
    if (!e.ctrlKey) return zoom(step*4);
    opacity.value = +opacity.value + step*5;
    opacity.oninput();
  };
  $('[data-i=plus]',stage).onclick = () => zoom(4);
  $('[data-i=minus]',stage).onclick = () => zoom(-4);
  $('[data-i=reset]',stage).onclick = () => {
    const from = photo.getBoundingClientRect();
    photo.removeAttribute('style');
    opacity.value = 100;
    opacity.oninput();
    settle(from);
  };
  for (const b of all('[data-i=copy],[data-i=save]',stage)) b.onclick = () => {
    const lake = $('#lake'), h = lake.naturalHeight, w = Math.round(h*photo.clientWidth/photo.clientHeight);
    exportImage(b.dataset.i,lake,[(lake.naturalWidth-w)/2,0,w,h]);
  };
}

function ocrDemo() {
  const ticket = $('.ticket'), [eye,copy,close,scan] = all('.ocr button');
  const selected = () => {
    const s = getSelection();
    return ticket.contains(s.anchorNode) && ticket.contains(s.focusNode) ? s.toString().trim() : '';
  };
  ticket.onpointerup = () => copy.setAttribute('aria-label',selected() ? '复制选中文字' : '复制全部');
  copy.onpointerdown = e => e.preventDefault();
  eye.onclick = () => {
    const read = ticket.classList.toggle('read');
    eye.setAttribute('aria-pressed',read);
    eye.setAttribute('aria-label',read ? '查看原图' : '显示识别文字');
    copy.setAttribute('aria-label','复制全部');
    getSelection().removeAllRanges();
  };
  close.onclick = scan.onclick = e => {
    const scanning = e.currentTarget===scan;
    eye.hidden = copy.hidden = close.hidden = !scanning;
    scan.hidden = scanning;
    if (ticket.classList.contains('read') !== scanning) eye.click();
  };
  copy.onclick = async () => {
    try {
      await navigator.clipboard.writeText(selected() || ticket.innerText.trim());
      toast('识别文字已复制');
    } catch {
      if (!ticket.classList.contains('read')) eye.click();
      if (!selected()) getSelection().selectAllChildren(ticket);
      toast('已选中文字，请手动复制');
    }
  };
}

function recording() {
  const stage = $('.record'), movie = $('.movie'), mode = $('select',stage);
  const devices = all('[aria-pressed]',stage), status = $('output',movie);
  const start = $('#rec'), stop = $('#stop');
  let timer, seconds = 0;
  function lockSources(locked) {
    stop.disabled = !locked;
    for (const el of [mode,...devices]) el.disabled = locked;
  }
  function pause() {
    if (!timer) return;
    clearInterval(timer);
    timer = 0;
    movie.classList.remove('running');
    icon(start,'play','继续录制');
    status.textContent = '已暂停';
  }
  function tick() {
    $('.tools output',stage).textContent = '00:' + String(seconds).padStart(2,'0');
    $('.progress').style.width = (seconds/30*100)+'%';
    if (seconds === 30) stop.click();
  }
  function reset() {
    pause();
    lockSources(false);
    movie.classList.toggle('audio',mode.selectedIndex===1);
    status.textContent = '准备'+mode.value;
    icon(start,'dot','开始录制');
    seconds = 0;
    tick();
  }
  mode.onchange = $('[data-i=reset]',stage).onclick = reset;
  for (const b of devices) b.onclick = () => {
    const on = b.getAttribute('aria-pressed') === 'false';
    b.setAttribute('aria-pressed',on);
    toast(b.getAttribute('aria-label')+(on ? '已开启' : '已关闭'));
  };
  start.onclick = () => {
    if (timer) return pause();
    const sources = devices.filter(b => b.getAttribute('aria-pressed')==='true').map(b=>b.getAttribute('aria-label'));
    if (mode.selectedIndex && !sources.length) return toast('请先开启电脑音频或麦克风');
    if (stop.disabled) seconds = 0;
    lockSources(true);
    status.textContent = '● '+mode.value+'中 · '+(sources.join(' + ') || '静音');
    icon(start,'pause','暂停录制');
    movie.classList.add('running');
    tick();
    timer = setInterval(() => { seconds++; tick(); },1000);
  };
  stop.onclick = () => {
    pause();
    lockSources(false);
    status.textContent = '模拟'+mode.value+'完成 · '+seconds+' 秒';
    icon(start,'dot','重新录制');
  };
  return pause;
}

function modes(stage, select) {
  const buttons = all('.modes button',stage);
  buttons.forEach((button,index) => button.onclick = () => {
    for (const b of buttons) b.setAttribute('aria-pressed',b===button);
    select(button,index);
  });
}

function kvmDemo() {
  const stage = $('.kvm'), screens = $('.screens'), status = $('output',stage);
  const displays = all('.display',stage), [source,target] = all('.file',stage);
  const [copy,paste] = all('.clip',stage), prompt = status.textContent;
  const hint = $('.hint',stage.parentElement).lastChild, dragHint = hint.textContent;
  // 只命中屏幕内容，边框、底座和两屏之间的空隙不参与穿屏。
  function follow(e) {
    for (const display of displays) {
      const r = display.getBoundingClientRect();
      if (e.clientX<r.left || e.clientX>=r.right || e.clientY<r.top || e.clientY>=r.bottom) continue;
      display.style.setProperty('--x',100*(e.clientX-r.left)/r.width+'%');
      display.style.setProperty('--y',100*(e.clientY-r.top)/r.height+'%');
      for (const d of displays) d.parentElement.classList.toggle('active',d===display);
      return display;
    }
  }
  screens.onpointermove = screens.onpointerdown = follow;
  function finish(copied) {
    screens.classList.remove('dragging');
    target.classList.toggle('target',!copied);
    target.textContent = copied ? source.textContent : '拖到这里';
    status.textContent = copied ? '湖景.jpg 已复制到笔记本，原文件保留' : prompt;
  }
  source.onpointerdown = e => {
    if (e.button || !e.isPrimary) return;
    source.setPointerCapture(e.pointerId);
    finish(false);
    screens.classList.add('dragging');
    status.textContent = '在笔记本屏幕内松开，按 Esc 取消';
  };
  source.onpointerup = e => {
    if (!screens.classList.contains('dragging')) return;
    const screen = follow(e);
    finish(screen===displays[1] || document.elementFromPoint(e.clientX,e.clientY)===source);
  };
  source.onclick = e => { if (!e.detail) finish(true); };
  target.onclick = () => finish(true);
  function cancel() {
    if (screens.classList.contains('dragging')) finish(false);
  }
  source.onpointercancel = source.onlostpointercapture = cancel;
  document.addEventListener('keydown',e => { if (e.key==='Escape') cancel(); });

  copy.onclick = () => {
    paste.disabled = false;
    paste.textContent = '粘贴';
    status.textContent = '剪贴板已同步，在笔记本上粘贴';
  };
  paste.onclick = () => {
    paste.textContent = '湖畔随记';
    status.textContent = '已粘贴文字，也能同步图片和文件';
  };
  stage.onkeydown = e => {
    if (stage.dataset.mode!=='clip' || !e.ctrlKey || e.shiftKey || e.altKey) return;
    if (e.code!=='KeyC' && e.code!=='KeyV') return;
    e.preventDefault();
    (e.code==='KeyC' ? copy : paste).click();
  };

  const devices = all('.computer b',stage).map(b => b.textContent);
  const ports = displays.map(d => d.appendChild(document.createElement('div')));
  for (const lane of ['speaker','mic']) {
    const name = lane==='speaker' ? '扬声器' : '麦克风';
    const pair = ports.map(port => port.appendChild(document.createElement('button')));
    const roles = lane==='mic' ? ['关闭','关闭'] : ['出口','入口'];
    function render() {
      pair.forEach((button,j) => {
        button.dataset.role = roles[j];
        button.setAttribute('aria-label',devices[j]+name+' · '+roles[j]);
        button.lastChild.textContent = roles[j];
      });
    }
    function assign(i,role) {
      if (role==='出口' && roles[1-i]==='出口') roles[1-i]='关闭';
      roles[i] = role;
      render();
      const from = roles.indexOf('入口'), to = roles.indexOf('出口');
      let route = '已关闭';
      if (from>=0 && to>=0) route = devices[from]+' → '+devices[to];
      else if (from>=0) route = '请选择出口';
      else if (to>=0) route = '请选择入口';
      status.textContent = name+' · '+route;
    }
    pair.forEach((button,i) => {
      icon(button,lane);
      button.append(' ');
      button.onclick = () => assign(i,roles[i]==='入口' ? '出口' : '入口');
      button.oncontextmenu = e => { e.preventDefault(); assign(i,'关闭'); };
    });
    render();
  }
  modes(stage,button => {
    stage.dataset.mode = button.dataset.mode;
    finish(false);
    hint.textContent = dragHint;
    if (stage.dataset.mode==='clip') {
      paste.disabled = true;
      paste.textContent = '粘贴';
      hint.textContent = '点按屏幕内的按钮，或用 Ctrl+C 和 Ctrl+V 体验同步。';
      status.textContent = '在工作电脑上复制，再到笔记本粘贴';
    }
    if (stage.dataset.mode==='audio') {
      hint.textContent = '左键切换入口和出口，右键关闭。';
      status.textContent = '橙色入口发送，绿色出口接收';
    }
  });
  return cancel;
}

function hotkeyDemo() {
  const stage = $('.hotkey'), keys = $('.keycaps'), result = $('output',stage);
  let action = '文件管理器';
  modes(stage,(_,i) => {
    action = ['文件管理器','录音窗口','配置界面'][i];
    result.textContent = '点击上方按键，模拟打开'+action;
  });
  keys.onclick = () => {
    result.textContent = '已模拟打开'+action;
    if (!reducedMotion.matches) keys.animate([{transform:'translateY(5px)'},{}],settleMotion);
  };
  stage.onkeydown = e => {
    if (e.ctrlKey && e.altKey && !e.shiftKey && e.code==='KeyJ') {
      e.preventDefault();
      if (!e.repeat) keys.click();
    }
  };
}

function demos() {
  const sections = all('[data-demo]'), tabs = all('.tabs a');
  const halt = scrolling(), pause = recording(), cancel = kvmDemo();
  pinDemo();
  ocrDemo();
  hotkeyDemo();

  const pad = $('.pad'), trail = $('polyline',pad);
  pad.oncontextmenu = e => e.preventDefault();
  function direction(index) {
    const out = $('output',pad);
    out.textContent = ['← 后退','↑ 复制','↓ 粘贴','前进 →'][index];
    if (!reducedMotion.matches)
      out.animate([{opacity:.3,transform:'scale(.9)'},{opacity:1,transform:'scale(1)'}],{duration:200,easing:'ease-out'});
  }
  all('.directions button').forEach((btn,index) => btn.onclick = () => direction(index));
  drag(pad, e => {
    const r = pad.getBoundingClientRect();
    const x = e.clientX-r.left, y = e.clientY-r.top;
    return {r,x,y,path:x+','+y,dx:0,dy:0};
  }, (e,o) => {
    const x = e.clientX-o.r.left, y = e.clientY-o.r.top;
    o.dx = x-o.x; o.dy = y-o.y;
    o.path += ' '+x+','+y;
    trail.setAttribute('points',o.path);
  }, ({dx,dy}) => {
    trail.setAttribute('points','');
    if (Math.hypot(dx,dy) < 20) return toast('按住并向一个方向划动');
    direction(Math.abs(dx)>Math.abs(dy) ? (dx>0?3:0) : (dy>0?2:1));
  });
  function suspend() {
    halt();
    cancel();
    clearTimeout(toastTimer);
    $('#toast').classList.remove('show');
    pause();
  }
  document.addEventListener('visibilitychange', () => { if (document.hidden) suspend(); });
  new IntersectionObserver(([entry]) => { if (!entry.isIntersecting) suspend(); }).observe($('#demo'));
  function switchDemo() {
    suspend();
    const key = location.hash.slice(1);
    if (!sections.some(el => el.dataset.demo===key)) return;
    for (const el of sections) el.hidden = el.dataset.demo!==key;
    for (const tab of tabs) {
      if (tab.hash===location.hash) tab.setAttribute('aria-current','true');
      else tab.removeAttribute('aria-current');
    }
    $('#demo').scrollIntoView();
  }
  window.addEventListener('hashchange',switchDemo);
  document.addEventListener('click',e => {
    const a = e.target.closest('a');
    if (a?.hash && a.hash===location.hash && a.pathname===location.pathname) switchDemo();
  });
  switchDemo();
}

// GitHub 的 latest/download 跳过预发布版。先用已发布的附件直链，再按发布时间更新。
async function releases() {
  const repo = new URL($('.github').href).pathname;
  const platform = navigator.userAgentData?.platform || navigator.platform;
  const preferred = /^Win/i.test(platform) ? 'windows' : /^Linux/i.test(platform) ? 'linux' : /^Mac/i.test(platform) ? 'macos' : '';
  const badge = $('.release'), primary = $('.actions .primary'), linux = $('.linux-download');
  if (primary && preferred==='linux') {
    primary.href = linux.href;
    primary.lastChild.textContent = linux.lastChild.textContent;
  } else if (primary && preferred==='macos') {
    primary.lastChild.textContent = '获取桌雀源码';
    icon($('i',primary),'code');
  }
  const response = await fetch('https://api.github.com/repos'+repo+'/releases');
  if (!response.ok) return;
  const builds = (await response.json()).filter(b => !b.draft)
    .sort((a,b) => b.published_at.localeCompare(a.published_at));
  const project = repo.split('/').pop().toLowerCase();
  for (const [system,pattern] of [
    ['windows',/\.exe$/i],
    ['linux',/^$|^[-_.].*linux[\w-]*(?:\.AppImage|\.deb|\.rpm|\.tar\.gz)?$/i]
  ]) {
    if (!primary && system!=='linux') continue;
    const matches = a => a.state==='uploaded' && a.browser_download_url &&
      a.name.toLowerCase().startsWith(project) && pattern.test(a.name.slice(project.length));
    const build = builds.find(b => b.assets.some(matches));
    if (!build) continue;
    const files = build.assets.filter(matches);
    if (!primary) {
      linux.href = (files.find(f => f.name.toLowerCase()===project) || files[0]).browser_download_url;
      return;
    }
    const card = $('#'+system), button = $('.btn',card), name = system==='windows' ? 'Windows' : 'Linux';
    const version = build.tag_name+' '+(build.prerelease ? '预发布版' : '正式版');
    const standalone = system==='windows' || files.some(f => f.name.toLowerCase()===project);
    $('p',card).textContent = version + (standalone ? ' · 单文件免安装' : '');
    for (const file of files) {
      const link = file===files[0] ? button : button.cloneNode(true);
      const arch = file.name.match(/x86_64|amd64|arm64|aarch64|x64|x86/i)?.[0];
      link.href = file.browser_download_url;
      link.lastChild.textContent = '下载 '+(arch ? name+' '+arch : files.length>1 ? file.name : name+' 版');
      if (link!==button) $('.text-link',card).before(link);
    }
    if (system===preferred || (!badge.dataset.ready && preferred!=='macos')) {
      badge.dataset.ready = 'true';
      badge.href = build.html_url;
      $('span',badge).textContent = version;
    }
    if (system===preferred) {
      primary.href = files.length===1 ? button.href : '#download';
      primary.lastChild.textContent = files.length===1 ? '下载 '+name+' 版' : '选择 '+name+' 版本';
      icon($('i',primary),system==='windows' ? 'windows' : 'download');
    }
  }
}
if ($('#lake')) {
  const lake = $('#lake');
  if (lake.naturalWidth) capture();
  else lake.addEventListener('load',capture,{once:true});
  demos();
  trackSections(all('#capture,#demo,#download'),all('#nav a[href="#top"],#nav summary,#nav a[href="#download"]'));
} else {
  manual();
}
releases().catch(() => {});

function manual() {
  const search = $('.lookup input'), contents = $('#contents'), toggle = $('.lookup button');
  const chapters = all('.book section'), links = all('a',contents);
  const normalize = value => value.toLowerCase().replace(/\s/g,'');
  const text = chapters.map(section => normalize(section.textContent));
  function list(open) {
    contents.classList.toggle('open',open);
    toggle.setAttribute('aria-expanded',open);
  }
  toggle.onclick = () => list(!contents.classList.contains('open'));
  function filter() {
    const query = normalize(search.value);
    let count = 0;
    chapters.forEach((section,i) => {
      const match = text[i].includes(query);
      links[i].hidden = section.hidden = !match;
      if (match) count++;
    });
    const found = $('.found');
    found.hidden = !query;
    found.textContent = count ? '找到 '+count+' 个相关章节' : '暂未找到相关章节，请试试「截图」「配对」或「快捷键」。';
    list(false);
  }
  search.oninput = () => { filter(); window.scrollTo({top:0,behavior:'instant'}); };
  $('.guide').onclick = e => {
    // 从搜索结果跳到正文里的关联章节时，也要先恢复被筛掉的内容。
    if (!e.target.closest('a[href^="#"]')) return;
    search.value = '';
    filter();
  };
  document.addEventListener('keydown',e => {
    if (e.key==='/' && document.activeElement!==search) {
      e.preventDefault();
      search.focus();
    }
    if (e.key==='Escape') {
      list(false);
      if (search.value) { search.value = ''; filter(); }
    }
  });
  trackSections(chapters,links);
}
