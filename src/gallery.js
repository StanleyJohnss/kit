(() => {
  // The choice is kept per set of options: another page with the same title starts afresh.
  const key = `kit-gallery:${document.documentElement.dataset.key}`;
  const read = () => { try { return localStorage.getItem(key) || ''; } catch { return ''; } };
  const write = (value) => { try { localStorage.setItem(key, value); } catch {} };
  const cards = [...document.querySelectorAll('.card')];
  const line = document.getElementById('choice');
  const copy = document.getElementById('copy');
  let choice = read();
  const render = () => {
    for (const card of cards) {
      const on = card.dataset.label === choice;
      card.classList.toggle('picked', on);
      const button = card.querySelector('.pick');
      button.setAttribute('aria-pressed', String(on));
      button.textContent = on ? button.dataset.on : button.dataset.off;
    }
    const card = cards.find((card) => card.dataset.label === choice);
    line.textContent = card ? `${line.dataset.prefix} ${card.dataset.label} · ${card.dataset.name}` : line.dataset.empty;
    copy.disabled = !card;
  };
  for (const card of cards) {
    card.querySelector('.pick').addEventListener('click', () => {
      choice = choice === card.dataset.label ? '' : card.dataset.label;
      write(choice);
      render();
    });
  }
  copy.addEventListener('click', async () => {
    try {
      await navigator.clipboard.writeText(line.textContent);
      copy.textContent = copy.dataset.done;
      setTimeout(() => { copy.textContent = copy.dataset.idle; }, 1600);
    } catch {
      // Without the clipboard the line is selected to copy by hand.
      getSelection().selectAllChildren(line);
    }
  });
  document.getElementById('theme').addEventListener('click', () => {
    const root = document.documentElement;
    root.dataset.theme = root.dataset.theme === 'dark' ? 'light' : 'dark';
  });
  // An icon's image is in its pane once, in the large view, and the sizes show the same image.
  for (const hero of document.querySelectorAll('.hero')) {
    for (const size of hero.parentElement.querySelectorAll('.sizes img')) size.src = hero.src;
  }
  // An HTML option is as tall as its content: measured in a frame of no height, then shown at
  // that height. Content that grows with the frame, as a 100vh hero does, gets a screen of
  // 720 px to scroll in. A frame fits again when its width changes, as when the page's
  // scrollbar appears, and when its content changes size; the page keeps its height meanwhile,
  // so the scroll position stays.
  const SCREEN = 720;
  const fit = (frame) => {
    const doc = frame.contentDocument;
    if (doc?.URL !== 'about:srcdoc' || !doc.documentElement) return;
    const page = doc.documentElement;
    const border = frame.offsetHeight - frame.clientHeight;
    // A horizontal scrollbar takes room from the page, so the frame grows by its height.
    const show = (height) => {
      frame.style.height = `${height + border}px`;
      const bar = doc.compatMode === 'CSS1Compat' ? frame.clientHeight - page.clientHeight : 0;
      if (bar > 0) frame.style.height = `${height + border + bar}px`;
    };
    show(0);
    const natural = page.scrollHeight;
    show(natural);
    if (page.scrollHeight > natural + 1) show(Math.max(natural, SCREEN));
  };
  const refit = (frames) => {
    if (!frames.length) return;
    document.body.style.minHeight = `${document.body.scrollHeight}px`;
    frames.forEach(fit);
    document.body.style.minHeight = '';
  };
  const widths = new WeakMap();
  const resized = new ResizeObserver((entries) => {
    const frames = entries.map((entry) => entry.target);
    const wider = frames.filter((frame) => widths.get(frame) !== frame.clientWidth);
    for (const frame of wider) widths.set(frame, frame.clientWidth);
    refit(wider);
  });
  const watched = new WeakSet();
  const watch = (frame) => {
    const doc = frame.contentDocument;
    if (doc?.URL !== 'about:srcdoc' || watched.has(doc)) return;
    watched.add(doc);
    refit([frame]);
    const changed = new frame.contentWindow.ResizeObserver(() => refit([frame]));
    for (const element of [doc.documentElement, doc.body]) if (element) changed.observe(element);
  };
  for (const frame of document.querySelectorAll('iframe')) {
    frame.addEventListener('load', () => watch(frame));
    if (frame.contentDocument?.readyState === 'complete') watch(frame);
    resized.observe(frame);
  }
  if (matchMedia('(prefers-color-scheme: dark)').matches) document.documentElement.dataset.theme = 'dark';
  render();
})();
