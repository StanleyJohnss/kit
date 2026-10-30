// kit site check's checks of the page as it is now, a function of the forbidden words and
// whether dashes are problems, and of sronly.js's test. It returns the response status (0 when
// the browser does not know it, as for file://), the URL the page ended at after redirects,
// without its fragment, and one line per problem. The text checks read visible text only:
// hidden and screen-reader text, [role=img] mockups, [inert] and aria-hidden boxes are left out.
(({ forbidden, dashes }, sronly) => {
  // Playwright's clock (--clock) fakes performance, whose entries are then empty; kit's clock
  // script keeps the native one under this symbol.
  const timing = globalThis[Symbol.for('kit.performance')] ?? performance;
  const status = timing.getEntriesByType('navigation')[0]?.responseStatus ?? 0;
  const problems = [];

  // An element as tag#id.class, with up to three classes, as kit probe names it.
  const name = (element) => {
    let text = element.localName;
    if (element.id) text += `#${element.id}`;
    for (const name of [...element.classList].slice(0, 3)) text += `.${name}`;
    return text;
  };
  const line = (text) => text.replace(/\s+/g, ' ').trim();
  // Up to 40 characters of text around `at`.
  const around = (text, at) => {
    const start = Math.max(0, at - 20);
    const cut = text.slice(start, start + 40);
    return (start > 0 ? '…' : '') + cut + (start + 40 < text.length ? '…' : '');
  };
  const quoted = (text) => JSON.stringify(text);
  const silent = 'script, style, noscript, template, [role=img], [inert], [aria-hidden=true]';
  // Whether an element or a box around it is sr-only (sronly.js), kept per element.
  const spoken = new Map();
  const spokenOnly = (element) => {
    if (!element) return false;
    if (!spoken.has(element)) spoken.set(element, sronly(element) || spokenOnly(element.parentElement));
    return spoken.get(element);
  };
  const visible = (element) => {
    if (element.closest(silent) || spokenOnly(element)) return false;
    const box = element.getBoundingClientRect();
    return (
      box.width >= 2 &&
      box.height >= 2 &&
      element.checkVisibility({ opacityProperty: true, visibilityProperty: true })
    );
  };

  // Dashes and forbidden words in the text nodes, each finding once.
  const words = forbidden.map((word) => [
    word,
    new RegExp(`(?<![\\p{L}\\p{N}_])${word.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}(?![\\p{L}\\p{N}_])`, 'iu'),
  ]);
  const seen = new Set();
  const add = (found) => {
    if (!seen.has(found)) problems.push(found);
    seen.add(found);
  };
  const walker = document.createTreeWalker(document.body ?? document.documentElement, NodeFilter.SHOW_TEXT);
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    const element = node.parentElement;
    const text = line(node.data);
    if (!text || !element || !visible(element)) continue;
    const dash = text.search(/[–—]/);
    if (dashes && dash >= 0) add(`dash: ${name(element)} ${quoted(around(text, dash))}`);
    for (const [word, pattern] of words) {
      const match = pattern.exec(text);
      if (match) add(`forbidden ${quoted(word)}: ${name(element)} ${quoted(around(text, match.index))}`);
    }
  }

  // Identical blocks of text: the innermost paragraphs, headings and quotes of 40 characters
  // or more that the page shows more than once.
  const blocks = 'p, h1, h2, h3, h4, h5, h6, blockquote, figcaption, dd';
  const counts = new Map();
  for (const element of document.querySelectorAll(blocks)) {
    if (element.querySelector(blocks) || !visible(element)) continue;
    const text = line(element.innerText);
    if (text.length < 40) continue;
    const [first, count] = counts.get(text) ?? [element, 0];
    counts.set(text, [first, count + 1]);
  }
  for (const [text, [element, count]] of counts) {
    if (count > 1) problems.push(`duplicate: ${name(element)} ${quoted(around(text, 0))} ${count} times`);
  }

  // Header and menu links to an anchor on this page that no element has, shown or not.
  // A URL without its fragment, and without the user name and password, which links resolved
  // against the page keep and its location leaves out.
  const page = (href) => {
    const url = URL.parse(href);
    if (!url) return '';
    url.username = url.password = url.hash = '';
    return url.href;
  };
  const here = page(location.href);
  const links = 'header a[href], nav a[href], [role=banner] a[href], [role=navigation] a[href]';
  const checked = new Set();
  for (const link of document.querySelectorAll(links)) {
    // An SVG link's href is an SVGAnimatedString, so the attribute is resolved by hand.
    const href = URL.parse(link.getAttribute('href'), document.baseURI)?.href ?? '';
    const hash = href.split('#')[1];
    if (page(href) !== here || !hash || checked.has(hash) || link.closest('[role=img]')) continue;
    checked.add(hash);
    let id = hash;
    try {
      id = decodeURIComponent(hash);
    } catch {}
    // Browsers scroll to an id or an <a name>, not to a form field's name.
    const named = [...document.getElementsByName(id)].some((element) => element.localName === 'a');
    if (id.toLowerCase() === 'top' || document.getElementById(id) || named) continue;
    problems.push(`anchor: ${name(link)} ${quoted(line(link.textContent))} -> #${hash}: no such element`);
  }
  return { status, url: here, problems };
})
