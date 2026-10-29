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
  // that height. Content that grows or moves with the frame's height, as a 100vh hero or a bar
  // fixed to the bottom does, gets a screen of 720 px to scroll in, and so does a visible fixed
  // layer that reaches below the content. A frame fits again when its width changes, and when
  // its content changes size and then keeps still for 200 ms.
  const SCREEN = 720;
  const PROBE = 100;
  const screens = new WeakSet();
  // How each frame was last fitted: when, at which width, its page's sizes then, and in how
  // many fits in a row the content answered by changing size.
  const fits = new WeakMap();
  const sizes = (doc) => [doc.documentElement, doc.body]
    .map((element) => element.getBoundingClientRect())
    .map((box) => `${box.width}x${box.height}`).join(' ');
  // Whether a box shows: not hidden or transparent, and not off the page sideways.
  const seen = (element, width) => {
    const box = element.getBoundingClientRect();
    const shown = element.checkVisibility?.({
      opacityProperty: true, visibilityProperty: true, checkOpacity: true, checkVisibilityCSS: true,
    }) ?? true;
    return shown && box.height > 0 && box.right > 0 && box.left < width;
  };
  const fit = (frame) => {
    const doc = frame.contentDocument;
    if (doc?.URL !== 'about:srcdoc' || !doc.body) return;
    const page = doc.documentElement;
    const view = frame.contentWindow;
    const [x, y] = [view.scrollX, view.scrollY];
    const border = frame.offsetHeight - frame.clientHeight;
    // A horizontal scrollbar takes room from the page, so the frame grows by its height.
    const show = (height) => {
      frame.style.height = `${height + border}px`;
      const bar = doc.compatMode === 'CSS1Compat' ? frame.clientHeight - page.clientHeight : 0;
      if (bar > 0) frame.style.height = `${height + border + bar}px`;
    };
    if (screens.has(frame)) {
      show(SCREEN);
    } else {
      // The lower edges of the content's boxes, fixed ones too.
      const boxes = [...doc.body.querySelectorAll('*')];
      const bottoms = () => boxes.map((element) => element.getBoundingClientRect().bottom);
      // In a frame of no height the page would get a vertical scrollbar and wrap narrower than
      // it shows, so it is measured without one, unless it always shows one or keeps room for
      // it.
      const style = getComputedStyle(page);
      const own = style.overflowY === 'visible' ? getComputedStyle(doc.body) : style;
      const scrollbar = page.style.scrollbarWidth;
      if (own.overflowY !== 'scroll' && !style.scrollbarGutter?.startsWith('stable')) {
        page.style.scrollbarWidth = 'none';
      }
      view.scrollTo({ left: 0, top: 0, behavior: 'instant' });
      show(0);
      const natural = page.scrollHeight;
      page.style.scrollbarWidth = scrollbar;
      // Taller than the content, a page that does not depend on its frame stays as it is.
      show(natural + PROBE);
      const [grown, low] = [page.scrollHeight > natural + PROBE + 1, bottoms()];
      show(natural);
      const moved = bottoms().some((bottom, index) => Math.abs(bottom - low[index]) > 1);
      // A fixed layer has no offset parent; one that shows, as a header with an open menu,
      // needs room for all it holds.
      const width = page.clientWidth;
      const layers = boxes.filter((box) => box.offsetParent === null && seen(box, width));
      const fixed = layers.some((layer) => [layer, ...layer.querySelectorAll('*')].some(
        (box) => seen(box, width) && box.getBoundingClientRect().bottom > natural + 1));
      if (grown || moved || fixed) show(SCREEN);
      view.scrollTo({ left: x, top: y, behavior: 'instant' });
    }
    const last = fits.get(frame);
    fits.set(frame, {
      time: performance.now(), width: frame.clientWidth, sizes: sizes(doc),
      strikes: last?.answered ? last.strikes : 0, answered: false,
    });
  };
  // Content that changed is fitted again once it keeps still for 200 ms. Content that changes
  // within 300 ms of three fits in a row at one width follows its frame, as a transition or a
  // script that reads the window's height does, and would chase it without end: it keeps the
  // screen. A change that only shows the fit itself counts for nothing.
  const timers = new WeakMap();
  const changed = (frame, doc) => {
    const last = fits.get(frame);
    if (last?.sizes === sizes(doc)) return;
    const answer = last && frame.clientWidth === last.width && performance.now() - last.time < 300;
    if (answer && !last.answered) {
      last.answered = true;
      last.strikes += 1;
      if (last.strikes >= 3) screens.add(frame);
    }
    clearTimeout(timers.get(frame));
    timers.set(frame, setTimeout(() => refit([frame]), 200));
  };
  // While frames fit, a spacer holds the page's height, so the scroll does not move. A change
  // on the body itself would stop the browser from keeping the content in view.
  const hold = document.body.appendChild(document.createElement('div'));
  hold.className = 'hold';
  const refit = (frames) => {
    if (!frames.length) return;
    hold.style.height = `${document.documentElement.scrollHeight}px`;
    frames.forEach(fit);
    hold.style.height = '';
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
    const content = new frame.contentWindow.ResizeObserver(() => changed(frame, doc));
    for (const element of [doc.documentElement, doc.body]) if (element) content.observe(element);
  };
  for (const frame of document.querySelectorAll('iframe')) {
    frame.addEventListener('load', () => watch(frame));
    if (frame.contentDocument?.readyState === 'complete') watch(frame);
    resized.observe(frame);
  }
  if (matchMedia('(prefers-color-scheme: dark)').matches) document.documentElement.dataset.theme = 'dark';
  render();
})();
