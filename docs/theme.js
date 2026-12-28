// 在加载样式前确定配色，避免翻页时先闪出另一种主题。
(() => {
  const key = 'zhuoque-theme';
  const system = matchMedia('(prefers-color-scheme: dark)');
  const root = document.documentElement;
  const meta = document.querySelector('meta[name="theme-color"]');
  let mode = 'system';
  try {
    const saved = localStorage.getItem(key);
    if (saved === 'dark' || saved === 'light') mode = saved;
  } catch {} // 禁用本地存储时仍可在当前页面切换。

  function apply() {
    const dark = mode === 'system' ? system.matches : mode === 'dark';
    root.dataset.theme = dark ? 'dark' : 'light';
    meta.content = dark ? '#102321' : '#00a18a';
  }
  apply();
  system.addEventListener('change', apply);

  document.addEventListener('DOMContentLoaded', () => {
    const picker = document.querySelector('.theme');
    const trigger = picker.querySelector('summary');
    const options = picker.querySelectorAll('button');
    function reflect() {
      for (const button of options) {
        const active = button.dataset.mode === mode;
        button.setAttribute('aria-pressed', active);
        if (!active) continue;
        trigger.replaceChildren(button.querySelector('i').cloneNode(true));
        trigger.title = '切换主题，当前为' + button.textContent;
        trigger.setAttribute('aria-label', trigger.title);
      }
    }
    reflect();
    for (const button of options) button.onclick = () => {
      mode = button.dataset.mode;
      try { localStorage.setItem(key, mode); } catch {}
      apply();
      reflect();
      picker.open = false;
      trigger.focus({preventScroll:true});
    };
    picker.addEventListener('focusout', e => {
      if (e.relatedTarget && !picker.contains(e.relatedTarget)) picker.open = false;
    });
  });
})();
