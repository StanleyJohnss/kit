// kit probe's measurements of the page as it is now, a function of the --select selectors and
// the --style properties. Text inside [role=img] and [inert] is a picture or out of use, and
// text in a box under 2 px is for screen readers, so the text checks skip both.
(({ selects, styles }) => {
  const root = document.documentElement;
  const body = document.body;
  const width = root.clientWidth;
  // The page scrolls towards its end edge: the right one, the left one in a right-to-left page.
  const rtl = getComputedStyle(body || root).direction === 'rtl';
  const range = document.createRange();
  const round = (value) => Math.round(value * 10) / 10;

  // An element as tag#id.class, with up to three classes.
  const name = (element) => {
    let text = element.localName;
    if (element.id) text += `#${element.id}`;
    for (const name of [...element.classList].slice(0, 3)) text += `.${name}`;
    return text;
  };
  // Text on one line, cut to 40 characters.
  const snippet = (text) => {
    const line = text.replace(/\s+/g, ' ').trim();
    return line.length > 40 ? `${line.slice(0, 39)}…` : line;
  };
  const tiny = (element) => {
    const box = element.getBoundingClientRect();
    return box.width < 2 || box.height < 2;
  };
  const skipped = (element) =>
    element.closest('[role=img], [inert]') !== null ||
    tiny(element) ||
    !element.checkVisibility({
      opacityProperty: true,
      visibilityProperty: true,
      checkOpacity: true,
      checkVisibilityCSS: true,
    });
  // The text nodes under an element that have something to read.
  const texts = function* (element) {
    const walker = document.createTreeWalker(element, NodeFilter.SHOW_TEXT);
    for (let node = walker.nextNode(); node; node = walker.nextNode()) {
      if (/\S/.test(node.data)) yield node;
    }
  };
  // Items in reading order grouped into lines by their rects: one whose middle is below the
  // line so far starts the next, so a word in a larger type stays on its line.
  const linesOf = (items, rectOf = (item) => item) => {
    const lines = [];
    let bottom = -Infinity;
    for (const item of items) {
      const rect = rectOf(item);
      if ((rect.top + rect.bottom) / 2 > bottom) {
        lines.push([]);
        bottom = rect.bottom;
      } else {
        bottom = Math.max(bottom, rect.bottom);
      }
      lines[lines.length - 1].push(item);
    }
    return lines;
  };
  const rectsOf = (node, start = 0, end = node.data.length) => {
    range.setStart(node, start);
    range.setEnd(node, end);
    return [...range.getClientRects()].filter((rect) => rect.width > 0);
  };
  // The padding box of an element, where its content shows.
  const inside = (element) => {
    const left = element.getBoundingClientRect().left + element.clientLeft;
    return { left, right: left + element.clientWidth };
  };

  // Horizontal overflow, and the outermost boxes past the end edge outside the containers that
  // scroll or clip their content. Fixed boxes do not scroll with the page.
  const overflow = root.scrollWidth - root.clientWidth;
  const culprits = [];
  const walk = (element) => {
    const children = element.shadowRoot
      ? [...element.shadowRoot.children, ...element.children]
      : [...element.children];
    for (const child of children) {
      const style = getComputedStyle(child);
      if (style.display === 'none' || style.position === 'fixed') continue;
      const box = child.getBoundingClientRect();
      const out = rtl ? -box.left : box.right - width;
      if (box.width > 0 && box.height > 0 && out > 0.5) {
        culprits.push({ element: name(child), x: round(box.left), width: round(box.width), out: round(out) });
        continue;
      }
      // The body's overflow belongs to the viewport.
      if (child !== body && style.overflowX !== 'visible') continue;
      walk(child);
    }
  };
  if (overflow > 0) walk(root);
  culprits.sort((a, b) => b.out - a.out);

  // Clipped text: text that runs out of its block and past an edge of the nearest container
  // that clips sideways. Text that fits its block is cut only as part of a box, as the next
  // slide of a carousel is, and text wholly outside is hidden on purpose.
  const clipped = [];
  const ellipsis = [];
  const clippers = new Map();
  const clipper = (element) => {
    const path = [];
    let found = null;
    for (let node = element; node && node !== body && node !== root; node = node.parentElement) {
      if (clippers.has(node)) {
        found = clippers.get(node);
        break;
      }
      path.push(node);
      if (getComputedStyle(node).overflowX !== 'visible') {
        found = node;
        break;
      }
    }
    for (const node of path) clippers.set(node, found);
    return found;
  };
  const blockOf = (element) => {
    let block = element;
    while (block.parentElement && ['inline', 'contents'].includes(getComputedStyle(block).display)) {
      block = block.parentElement;
    }
    return block;
  };
  const reported = new Set();
  for (const node of texts(body || root)) {
    const parent = node.parentElement;
    const box = parent && clipper(parent);
    if (!box || reported.has(box)) continue;
    const style = getComputedStyle(box);
    if (style.overflowX !== 'hidden' && style.overflowX !== 'clip') continue;
    if (skipped(parent) || tiny(box)) continue;
    const edges = inside(box);
    const block = inside(blockOf(parent));
    let cut = 0;
    for (const line of rectsOf(node)) {
      const past = line.right > block.right + 1 || line.left < block.left - 1;
      if (!past) continue;
      if (line.left < edges.right - 0.5 && line.right > edges.right + 1) {
        cut = Math.max(cut, line.right - edges.right);
      }
      if (line.right > edges.left + 0.5 && line.left < edges.left - 1) {
        cut = Math.max(cut, edges.left - line.left);
      }
    }
    if (cut === 0) continue;
    reported.add(box);
    const finding = { element: name(box), text: snippet(node.data), cut: round(cut) };
    const dots = [style, getComputedStyle(blockOf(parent))].some((s) => s.textOverflow === 'ellipsis');
    (dots ? ellipsis : clipped).push(finding);
  }

  // Buttons whose label wraps within one run of text: a button, a [role=button], or a link
  // drawn as one, with a background or a border all around. A <br> breaks a label on purpose.
  const wraps = [];
  const drawn = (style) => {
    const sides = ['Top', 'Right', 'Bottom', 'Left'];
    const border = sides.every(
      (side) => parseFloat(style[`border${side}Width`]) > 0 && style[`border${side}Style`] !== 'none',
    );
    return border || style.backgroundColor !== 'rgba(0, 0, 0, 0)' || style.backgroundImage !== 'none';
  };
  for (const element of document.querySelectorAll('button, [role=button], a')) {
    if (skipped(element) || element.querySelector('br')) continue;
    const style = getComputedStyle(element);
    if (element.localName === 'a' && element.getAttribute('role') !== 'button') {
      if (style.display === 'inline' || !drawn(style)) continue;
    }
    let most = 0;
    for (const node of texts(element)) {
      if (!skipped(node.parentElement)) most = Math.max(most, linesOf(rectsOf(node)).length);
    }
    if (most > 1) wraps.push({ element: name(element), text: snippet(element.textContent), lines: most });
  }

  // Headings whose last line holds one word under a line of several: balancing the lines would
  // fix them, where a heading of two words on two lines is only narrow.
  const orphans = [];
  for (const heading of document.querySelectorAll('h1, h2, h3, h4, h5, h6')) {
    if (skipped(heading)) continue;
    const words = [];
    for (const node of texts(heading)) {
      if (skipped(node.parentElement)) continue;
      for (const match of node.data.matchAll(/\S+/g)) {
        const rects = rectsOf(node, match.index, match.index + match[0].length);
        // A word broken across lines ends on the last of them.
        if (rects.length) words.push({ word: match[0], rect: rects[rects.length - 1] });
      }
    }
    const lines = linesOf(words, ({ rect }) => rect);
    const [above, last] = lines.slice(-2);
    if (lines.length > 1 && last.length === 1 && above.length > 1) {
      orphans.push({ element: name(heading), text: snippet(heading.textContent), word: last[0].word });
    }
  }

  // The elements --select names: their boxes in the page and the --style properties.
  for (const property of styles) {
    if (!property.startsWith('--') && !CSS.supports(property, 'inherit')) {
      return { invalid: `--style ${property}: not a CSS property` };
    }
  }
  const selected = [];
  for (const selector of selects) {
    let found;
    try {
      found = [...document.querySelectorAll(selector)];
    } catch {
      return { invalid: `--select ${selector}: not a valid CSS selector` };
    }
    const elements = found.map((element) => {
      const box = element.getBoundingClientRect();
      const style = getComputedStyle(element);
      return {
        element: name(element),
        x: round(box.left + scrollX),
        y: round(box.top + scrollY),
        width: round(box.width),
        height: round(box.height),
        styles: Object.fromEntries(styles.map((property) => [property, style.getPropertyValue(property)])),
      };
    });
    selected.push({ selector, elements });
  }
  return { overflow, culprits, clipped, ellipsis, wraps, orphans, selected };
})
