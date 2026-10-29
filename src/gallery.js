(() => {
  const key = `kit-gallery:${document.title}`;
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
  // An HTML option is as tall as its content, as it loads and as it reflows.
  for (const frame of document.querySelectorAll('iframe')) {
    const fit = () => {
      const page = frame.contentDocument?.documentElement;
      if (page) frame.style.height = `${page.offsetHeight}px`;
    };
    frame.addEventListener('load', () => {
      fit();
      const page = frame.contentDocument?.documentElement;
      if (page) new ResizeObserver(fit).observe(page);
    });
  }
  if (matchMedia('(prefers-color-scheme: dark)').matches) document.documentElement.dataset.theme = 'dark';
  render();
})();
