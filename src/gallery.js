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
  // An HTML option is as tall as its content once it loads and when the page's width changes.
  // It is measured in a frame of no height, so that content sized by the frame, as 100vh or
  // height: 100%, cannot grow it. A frame that loaded before this script is fitted at once.
  const frames = [...document.querySelectorAll('iframe')];
  const fit = (frame) => {
    const page = frame.contentDocument?.documentElement;
    if (!page || frame.contentDocument.URL !== 'about:srcdoc') return;
    frame.style.height = '0px';
    const border = frame.offsetHeight - frame.clientHeight;
    frame.style.height = `${page.scrollHeight + border}px`;
  };
  for (const frame of frames) {
    frame.addEventListener('load', () => fit(frame));
    if (frame.contentDocument?.readyState === 'complete') fit(frame);
  }
  addEventListener('resize', () => frames.forEach(fit));
  if (matchMedia('(prefers-color-scheme: dark)').matches) document.documentElement.dataset.theme = 'dark';
  render();
})();
