// kit site check's checks of the page as it is now, a function of the forbidden words (a
// `/…/flags` entry is a regular expression), the allowed phrases, the excluded selectors and
// whether dashes are problems, the checks `[site] skip` turns off, and of sronly.js's test. It
// returns the response status (0 when the browser does not know it, as for file://), the URL the
// page ended at after redirects, without its fragment, one line per problem, the page's
// same-origin links as [href, link] and its Open Graph image ('' for none), which kit fetches
// afterwards, or `{invalid}` for a setting it cannot use, which kit asks about on a blank page
// first. The text checks read visible text only: hidden and screen-reader text, [role=img]
// mockups, [inert] and aria-hidden boxes and the excluded selectors are left out.
(({ forbidden, allow, exclude, dashes, skip }, sronly) => {
  const excluded = exclude.join(', ');
  const silent = ['script, style, noscript, template, [role=img], [inert], [aria-hidden=true]', ...exclude].join(', ');
  // Each selector alone names the bad one; the whole list catches one that breaks its neighbours.
  for (const selector of [...exclude, silent]) {
    try {
      document.querySelector(selector);
    } catch {
      const what = selector === silent ? `${JSON.stringify(exclude)} together` : selector;
      return { invalid: `[site] exclude ${what}: not a valid CSS selector` };
    }
  }
  // A word or phrase matched whole and in any case; a space in a phrase matches any white space.
  const whole = (word) => {
    const escaped = word.replace(/[.*+?^${}()|[\]\\]/g, '\\$&').replace(/\s+/g, '\\s+');
    return new RegExp(`(?<![\\p{L}\\p{N}_])${escaped}(?![\\p{L}\\p{N}_])`, 'giu');
  };
  const words = [];
  for (const word of forbidden) {
    const entry = word.trim();
    // Anything else, such as /admin/login, is a plain word.
    const regex = /^\/(.+)\/([imsu]*)$/s.exec(entry);
    if (!regex) {
      words.push([word, whole(entry)]);
      continue;
    }
    const [, source, flags] = regex;
    let pattern;
    try {
      pattern = new RegExp(source, [...new Set(`${flags}giu`)].join(''));
    } catch (error) {
      return { invalid: `[site] forbidden ${word}: ${error.message}` };
    }
    // One that matches nothing at all would match everywhere.
    if (new RegExp(pattern.source, pattern.flags.replace('g', '')).test('')) {
      return { invalid: `[site] forbidden ${word}: matches the empty string` };
    }
    words.push([word, pattern]);
  }
  const allowed = allow.map((phrase) => whole(phrase.trim()));
  // Every match of a global regex in `text` as [start, end], overlapping ones too. The next
  // search starts a code point on: a `u` regex moves a start inside a surrogate pair back.
  function* occurrences(pattern, text) {
    pattern.lastIndex = 0;
    for (let found; (found = pattern.exec(text)); ) {
      yield [found.index, found.index + found[0].length];
      pattern.lastIndex = found.index + (text.codePointAt(found.index) > 0xffff ? 2 : 1);
    }
  }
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

  // Dashes and forbidden words in the text nodes, each finding once. A forbidden match inside
  // an allowed phrase of the same text node is fine.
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
    // The allowed phrases' spans, found when a forbidden word first matches in the node.
    let spans;
    const inside = (start, end) => {
      spans ??= allowed.flatMap((phrase) => [...occurrences(phrase, text)]);
      return spans.some(([from, to]) => from <= start && end <= to);
    };
    for (const [word, pattern] of words) {
      for (const [start, end] of occurrences(pattern, text)) {
        if (start === end || inside(start, end)) continue;
        add(`forbidden ${quoted(word)}: ${name(element)} ${quoted(around(text, start))}`);
        break;
      }
    }
  }

  // Identical blocks of text: the innermost paragraphs, headings and quotes of 40 characters
  // or more that the page shows more than once. A block with excluded elements inside is read
  // from a copy without them, as text content, which a detached copy has in place of innerText.
  const blocks = 'p, h1, h2, h3, h4, h5, h6, blockquote, figcaption, dd';
  const shown = (element) => {
    if (!excluded || !element.querySelector(excluded)) return element.innerText;
    const copy = element.cloneNode(true);
    for (const inner of copy.querySelectorAll(excluded)) inner.remove();
    return copy.textContent;
  };
  const counts = new Map();
  for (const element of document.querySelectorAll(blocks)) {
    if (element.querySelector(blocks) || !visible(element)) continue;
    const text = line(shown(element));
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

  // The smoke checks of an HTML page: one rendered h1 outside [role=img] mockups (a
  // screen-reader h1 counts, a form's hidden states do not), a description, and images whose
  // current source failed to load, which kit's FAILED_IMAGES script records: an SVG with only a
  // viewBox loads with no natural width. A path stands for a URL on this origin.
  const html = ['text/html', 'application/xhtml+xml'].includes(document.contentType);
  const shortened = (href) => {
    const url = URL.parse(href);
    return url?.origin === location.origin ? url.pathname + url.search : href;
  };
  if (html && !skip.includes('h1')) {
    const headings = [...document.querySelectorAll('h1')].filter(
      (h1) => !h1.closest('[role=img]') && h1.checkVisibility({ visibilityProperty: true }),
    );
    const named = headings.slice(0, 3).map((h1) => `${name(h1)} ${quoted(around(line(h1.textContent), 0))}`);
    if (headings.length > 3) named.push(`${headings.length - 3} more`);
    if (!headings.length) problems.push('h1: none');
    if (headings.length > 1) problems.push(`h1: ${headings.length} (${named.join(', ')})`);
  }
  const description = document.querySelector('meta[name="description" i]')?.content.trim();
  if (html && !skip.includes('description') && !description) problems.push('description: none');
  if (html && !skip.includes('images')) {
    const failed = globalThis[Symbol.for('kit.failed-images')];
    // Without kit's record, as when the page replaced it, an image that finished with no width
    // counts unless it is an SVG.
    const svg = (src) => /^data:image\/svg/i.test(src) || /\.svg$/i.test(URL.parse(src)?.pathname ?? '');
    const broken = (image) => (failed ? failed.has(image) : !svg(image.currentSrc));
    for (const image of document.images) {
      if (!image.currentSrc || !image.complete || image.naturalWidth > 0 || !broken(image)) continue;
      problems.push(`img: ${name(image)} ${shortened(image.currentSrc)} did not load`);
    }
  }
  // Links in [role=img] mockups go nowhere on purpose.
  const targets = [];
  if (html && !skip.includes('links')) {
    const found = new Set();
    for (const link of document.querySelectorAll('a[href], area[href]')) {
      const url = URL.parse(link.getAttribute('href'), document.baseURI);
      if (!url || url.origin !== location.origin || link.closest('[role=img]')) continue;
      const href = page(url.href);
      if (found.has(href)) continue;
      found.add(href);
      targets.push([href, `${name(link)} ${quoted(around(line(link.textContent), 0))}`]);
    }
  }
  // The Open Graph image, and the origins the page names as its production site (canonical
  // and og:url), whose images kit moves onto the site checked.
  let og = null;
  const home = [];
  if (html && !skip.includes('og-image')) {
    const content = document.querySelector('meta[property="og:image" i]')?.content.trim() ?? '';
    og = content && (URL.parse(content, document.baseURI)?.href ?? content);
    const canonical = document.querySelector('link[rel~="canonical" i]')?.href;
    const site = document.querySelector('meta[property="og:url" i]')?.content.trim();
    for (const href of [canonical, site]) {
      const origin = href && URL.parse(href, document.baseURI)?.origin;
      if (origin && origin !== 'null') home.push(origin);
    }
  }
  return { status, url: here, problems, links: targets, og, home };
})
