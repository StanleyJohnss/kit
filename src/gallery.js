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
    for (const size of hero.closest('.pane').querySelectorAll('.sizes img')) size.src = hero.src;
  }
  // A video plays while it is on screen and is paused off screen: ten looping videos at once
  // would tire a phone, and phone browsers pause a video that left the screen anyway. An
  // avatar's large circle and its chat-row circles are videos of their own, each played while it
  // shows. A paused video shows its first frame until it has played and where it stopped after.
  // WebKit will not reliably play or seek an MP4 from a data address, so the one video of an
  // option holds its bytes in `data-src`, which the browser does not load, and every video of
  // the option loads and plays from a blob address made from them. Until then it shows its
  // poster, the first frame. A video is played only from the blob: play() on a video without
  // a source, or on the data address, would load the bytes a second time.
  const visible = new Set();
  const sync = (video) => {
    if (visible.has(video) && video.src.startsWith('blob:')) video.play().catch(() => {});
    else video.pause();
  };
  const videos = [...document.querySelectorAll('video')];
  if (videos.length) {
    const watching = new IntersectionObserver((entries) => {
      for (const { target, isIntersecting } of entries) {
        if (isIntersecting) visible.add(target);
        else visible.delete(target);
        sync(target);
      }
    });
    for (const video of videos) {
      video.muted = true;
      video.addEventListener('loadeddata', () => sync(video));
      watching.observe(video);
    }
  }
  for (const holder of document.querySelectorAll('video[data-src]')) {
    const avatar = holder.closest('.avatar');
    const all = avatar ? [...avatar.querySelectorAll('video')] : [holder];
    // An avatar's small circles show the large one's first frame too.
    if (holder.poster) for (const video of all) video.poster = holder.poster;
    (async () => {
      let src = holder.dataset.src;
      holder.removeAttribute('data-src');
      try {
        src = URL.createObjectURL(await (await fetch(src)).blob());
      } catch {
        // Without the blob the data address plays where the browser takes it.
      }
      // The time makes a browser that does not play the video yet show its first frame.
      for (const video of all) {
        video.autoplay = !src.startsWith('blob:');
        video.src = `${src}#t=0.001`;
      }
    })();
  }
  // An avatar's image is in its large circle once and is shown again in the small circles (an
  // SVG in the variant for the row's background).
  for (const avatar of document.querySelectorAll('.avatar')) {
    const source = avatar.querySelector('.source');
    if (source instanceof HTMLVideoElement) continue;
    // An SVG's first source is its light variant.
    const dark = avatar.querySelector('.ink-dark');
    for (const small of avatar.querySelectorAll('.chats .pic > *')) {
      small.src = ((small.closest('.night') && dark) || source).src;
    }
  }
  // An HTML option is as tall as its content: measured in a frame of no height, then shown at
  // that height. Content that grows or moves with the frame's height, as a 100vh hero or a bar
  // fixed to the bottom does, and content with a fixed box that is not hidden, as a header or an
  // open dialog, get a screen of 720 px to scroll in. A frame fits when it loads, once its fonts
  // have loaded and when the page's width changes.
  const SCREEN = 720;
  const PROBE = 100;
  // How each frame was fitted: whether it shows a screen and keeps it for good, how tall its
  // content may grow it, and the boxes that may be fixed.
  const fitted = new WeakMap();
  // Frames whose content changed since their boxes were listed.
  const changed = new WeakSet();
  // A horizontal scrollbar takes room from the page, so the frame grows by its height.
  const show = (frame, height) => {
    const [doc, border] = [frame.contentDocument, frame.offsetHeight - frame.clientHeight];
    const page = doc.documentElement;
    frame.style.height = `${height + border}px`;
    const bar = doc.compatMode === 'CSS1Compat' ? frame.clientHeight - page.clientHeight : 0;
    if (bar > 0) frame.style.height = `${height + border + bar}px`;
  };
  // Whether a box shows: not hidden, and not off the page sideways. A transparent box counts,
  // since it may be fading in.
  const seen = (box, width) => {
    const rect = box.getBoundingClientRect();
    const shown = box.checkVisibility?.({ visibilityProperty: true, checkVisibilityCSS: true });
    return shown !== false && rect.height > 0 && rect.right > 0 && rect.left < width;
  };
  // The fragment's elements, those in open shadow roots too.
  const elements = (root) => [...root.querySelectorAll('*')]
    .flatMap((box) => (box.shadowRoot ? [box, ...elements(box.shadowRoot)] : [box]));
  // A page's boxes: its elements but the body, so that a box a script puts into html counts.
  const boxesOf = (doc) => elements(doc.documentElement).filter((box) => box !== doc.body);
  // A fixed box has no offset parent, nor has a hidden one, one outside the body or one in the
  // top layer: these are the boxes that are or may become fixed boxes that show. A box in the
  // top layer counts only when it is fixed, as a dialog or a popover is unless styled: one
  // placed in the page, as a menu anchored with `position: absolute`, is content.
  const loose = (boxes) => boxes.filter((box) => box.offsetParent === null);
  const fixedShown = (boxes, width) => boxes.some((box) => box.offsetParent === null
    && getComputedStyle(box).position === 'fixed' && seen(box, width));
  const fit = (frame) => {
    const doc = frame.contentDocument;
    if (doc?.URL !== 'about:srcdoc' || !doc.body) return;
    if (fitted.get(frame)?.kept) {
      show(frame, SCREEN);
      return;
    }
    const page = doc.documentElement;
    const view = frame.contentWindow;
    const [x, y] = [view.scrollX, view.scrollY];
    // The lower edges of the content's boxes, fixed ones too.
    const boxes = boxesOf(doc);
    const bottoms = () => boxes.map((box) => box.getBoundingClientRect().bottom);
    // In a frame of no height the page would get a vertical scrollbar and wrap narrower than it
    // shows, so it is measured without one, unless it always shows one or keeps room for it.
    const style = getComputedStyle(page);
    const own = style.overflowY === 'visible' ? getComputedStyle(doc.body) : style;
    const scrollbar = page.style.scrollbarWidth;
    if (own.overflowY !== 'scroll' && !style.scrollbarGutter?.startsWith('stable')) {
      page.style.scrollbarWidth = 'none';
    }
    view.scrollTo({ left: 0, top: 0, behavior: 'instant' });
    show(frame, 0);
    const natural = page.scrollHeight;
    page.style.scrollbarWidth = scrollbar;
    // Taller than the content, a page that does not depend on its frame stays as it is.
    show(frame, natural + PROBE);
    const [grown, low] = [page.scrollHeight > natural + PROBE + 1, bottoms()];
    show(frame, natural);
    const moved = bottoms().some((bottom, index) => Math.abs(bottom - low[index]) > 1);
    const free = loose(boxes);
    const screen = grown || moved || fixedShown(free, page.clientWidth);
    if (screen) show(frame, SCREEN);
    fitted.set(frame, { screen, kept: false, most: natural + SCREEN, loose: free });
    view.scrollTo({ left: x, top: y, behavior: 'instant' });
  };
  // Between fits a frame changes only when its content needs more room: it grows to content
  // that outgrows it, as an answer that opens or a panel placed over the page does, and shows a
  // screen when a fixed box shows, as a dialog that opens does. It shrinks at its next fit.
  // Content that outgrows its fit by more than a screen, as content that follows its frame
  // through a transition or a script that reads the window's height does, would chase it
  // without end: it keeps a screen.
  const check = (frame, rescan) => {
    const [doc, state] = [frame.contentDocument, fitted.get(frame)];
    if (doc?.URL !== 'about:srcdoc' || !doc.body || !state || state.screen) return;
    const page = doc.documentElement;
    if (rescan && changed.delete(frame)) state.loose = loose(boxesOf(doc));
    if (fixedShown(state.loose, page.clientWidth)) state.screen = true;
    else if (page.scrollHeight <= page.clientHeight + 1) return;
    else if (page.scrollHeight > state.most) state.screen = state.kept = true;
    const height = state.screen ? SCREEN : page.scrollHeight;
    held(() => show(frame, height));
  };
  // While frames change, a spacer holds the page's height, so the scroll does not move. A change
  // on the body itself would stop the browser from keeping the content in view.
  const hold = document.body.appendChild(document.createElement('div'));
  hold.className = 'hold';
  const held = (work) => {
    hold.style.height = `${document.documentElement.scrollHeight}px`;
    work();
    hold.style.height = '';
  };
  const refit = (frames) => {
    if (frames.length) held(() => frames.forEach(fit));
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
    doc.fonts?.ready.then(() => refit([frame]));
    const view = frame.contentWindow;
    const content = new view.ResizeObserver(() => check(frame));
    for (const element of [doc.documentElement, doc.body]) if (element) content.observe(element);
    const changes = new view.MutationObserver(() => changed.add(frame));
    changes.observe(doc, { subtree: true, childList: true, attributes: true });
  };
  const iframes = [...document.querySelectorAll('iframe')];
  for (const frame of iframes) {
    frame.addEventListener('load', () => watch(frame));
    if (frame.contentDocument?.readyState === 'complete') watch(frame);
    resized.observe(frame);
  }
  // Content can outgrow its frame with no change in its page's size, as a panel placed over the
  // page or a menu shown on hover does, and a fixed box can show with no change at all, so each
  // frame is also checked four times a second; its boxes are listed again after a change.
  if (iframes.length) setInterval(() => iframes.forEach((frame) => check(frame, true)), 250);
  if (matchMedia('(prefers-color-scheme: dark)').matches) document.documentElement.dataset.theme = 'dark';
  render();
})();
