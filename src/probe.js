// kit probe's measurements of the page as it is now, a function of the --select selectors and
// the --style properties. The checks follow the page as drawn, open shadow roots included. The
// text checks skip text inside [role=img] and [inert], which is a picture or out of use, hidden
// text, and text in a clipped box under 2 px, which is for screen readers.
(({ selects, styles }) => {
  // Flags the page cannot use fail before any measuring.
  for (const property of styles) {
    if (!property.startsWith('--') && !CSS.supports(property, 'inherit')) {
      return { invalid: `--style ${property}: not a CSS property` };
    }
  }
  const matches = [];
  for (const selector of selects) {
    try {
      matches.push([selector, [...document.querySelectorAll(selector)]]);
    } catch {
      return { invalid: `--select ${selector}: not a valid CSS selector` };
    }
  }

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
  const readable = (element) => element.innerText ?? element.textContent;
  // The parent in the tree as drawn: a slotted node's slot, a shadow root's host.
  const up = (node) => node.assignedSlot || node.parentElement || node.parentNode?.host || null;
  // The children as drawn: a host's shadow tree, a slot's elements or its fallback.
  const kids = (element) => {
    if (element.shadowRoot) return [...element.shadowRoot.children];
    if (element.localName === 'slot') {
      const assigned = element.assignedElements({ flatten: true });
      if (assigned.length) return assigned;
    }
    return [...element.children];
  };
  // The document and every open shadow root, for the checks that read text.
  const scopes = [document];
  for (let index = 0; index < scopes.length; index++) {
    for (const element of scopes[index].querySelectorAll('*')) {
      if (element.shadowRoot) scopes.push(element.shadowRoot);
    }
  }
  const texts = function* (scope) {
    const walker = document.createTreeWalker(scope, NodeFilter.SHOW_TEXT);
    for (let node = walker.nextNode(); node; node = walker.nextNode()) {
      if (/\S/.test(node.data) && up(node)) yield node;
    }
  };
  const all = (selector) => scopes.flatMap((scope) => [...scope.querySelectorAll(selector)]);
  const tiny = (element) => {
    const box = element.getBoundingClientRect();
    return box.width < 2 || box.height < 2;
  };
  const shown = (element) =>
    element.checkVisibility({
      opacityProperty: true,
      visibilityProperty: true,
      checkOpacity: true,
      checkVisibilityCSS: true,
    });
  const clips = (style) =>
    style.overflowX !== 'visible' ||
    style.overflowY !== 'visible' ||
    style.clip !== 'auto' ||
    style.clipPath !== 'none';
  const pictured = (element) => {
    for (let node = element; node; node = up(node)) {
      if (node.matches('[role=img], [inert]')) return true;
    }
    return false;
  };
  // Screen-reader text: a clipped box under 2 px on the way up to `top`.
  const unread = (node, top) => {
    for (let element = up(node); element; element = up(element)) {
      if (tiny(element) && clips(getComputedStyle(element))) return true;
      if (element === top) break;
    }
    return false;
  };
  const rectsOf = (node, start = 0, end = node.data.length) => {
    range.setStart(node, start);
    range.setEnd(node, end);
    return [...range.getClientRects()].filter((rect) => rect.width > 0);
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
  const blockOf = (element) => {
    let block = element;
    while (up(block) && ['inline', 'contents'].includes(getComputedStyle(block).display)) {
      block = up(block);
    }
    return block;
  };

  // Overflow: the outermost boxes and runs of text past the end edge. Fixed boxes do not scroll
  // with the page, and a container that scrolls or clips sideways holds its content, except the
  // absolutely positioned boxes placed outside it. The body's overflow belongs to the viewport.
  const overflow = root.scrollWidth - root.clientWidth;
  let beyond = [];
  const past = (rect) => (rtl ? -rect.left : rect.right - width);
  const walk = (element, clip) => {
    if (!clip) {
      for (const node of element.childNodes) {
        if (node.nodeType !== Node.TEXT_NODE || !/\S/.test(node.data)) continue;
        const line = rectsOf(node).sort((a, b) => past(b) - past(a))[0];
        if (line && past(line) > 0.5) {
          beyond.push({ node: element, text: snippet(node.data), rect: line });
          break;
        }
      }
    }
    for (const child of kids(element)) {
      const style = getComputedStyle(child);
      if (style.display === 'none' || style.position === 'fixed') continue;
      let holder = clip;
      if (holder && style.position === 'absolute' && !holder.contains(child.offsetParent)) {
        holder = null;
      }
      if (!holder) {
        const box = child.getBoundingClientRect();
        if (box.width > 0 && box.height > 0 && past(box) > 0.5) {
          beyond.push({ node: child, rect: box });
          continue;
        }
      }
      walk(child, child !== body && style.overflowX !== 'visible' ? child : holder);
    }
  };
  walk(root, null);
  if (overflow <= 0) {
    // Without a sideways scroll, what is past the edge matters when overflow-x on both html and
    // body cuts it off: the visible boxes that hold text or media, not decoration.
    const media = 'img, video, canvas, svg, picture, iframe, input, button, select, textarea';
    const content = ({ node, text }) =>
      text !== undefined ||
      (shown(node) &&
        !node.closest('[aria-hidden=true]') &&
        (/\S/.test(readable(node)) || node.matches(media) || node.querySelector(media) !== null));
    const cut = body && [root, body].every((element) => getComputedStyle(element).overflowX !== 'visible');
    beyond = cut ? beyond.filter(content) : [];
  }
  const culprits = beyond
    .map(({ node, text, rect }) => ({
      element: name(node),
      text,
      x: round(rect.left),
      width: round(rect.width),
      out: round(past(rect)),
    }))
    .sort((a, b) => b.out - a.out);

  // Clipped text: text that runs past an edge of the nearest container that clips sideways,
  // partly shown. A box that moves between them, as the track of a carousel or a ticker does,
  // is cut on purpose, and so is text wholly outside the container.
  const clipped = [];
  const ellipsis = [];
  const clippers = new Map();
  const clipper = (element) => {
    const path = [];
    let found = null;
    for (let node = element; node && node !== body && node !== root; node = up(node)) {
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
  const moving = (element, box) => {
    for (let node = element; node && node !== box; node = up(node)) {
      const style = getComputedStyle(node);
      if (style.transform !== 'none' || style.willChange.includes('transform')) return true;
      if (node.getAnimations().length) return true;
    }
    return false;
  };
  const reported = new Set();
  for (const scope of scopes) {
    for (const node of texts(scope === document ? body || root : scope)) {
      const parent = up(node);
      const box = clipper(parent);
      if (!box || reported.has(box)) continue;
      const style = getComputedStyle(box);
      if (!['hidden', 'clip'].includes(style.overflowX) || tiny(box)) continue;
      const left = box.getBoundingClientRect().left + box.clientLeft;
      const right = left + box.clientWidth;
      let cut = 0;
      for (const line of rectsOf(node)) {
        if (line.left < right - 0.5 && line.right > right + 1) cut = Math.max(cut, line.right - right);
        if (line.right > left + 0.5 && line.left < left - 1) cut = Math.max(cut, left - line.left);
      }
      if (cut === 0 || !shown(parent) || pictured(parent) || moving(parent, box)) continue;
      reported.add(box);
      const finding = { element: name(box), text: snippet(node.data), cut: round(cut) };
      const dots = [box, blockOf(parent)].some((element) => getComputedStyle(element).textOverflow === 'ellipsis');
      (dots ? ellipsis : clipped).push(finding);
    }
  }

  // Buttons whose label wraps within one run of text: a button, a [role=button], or a link
  // drawn as one, with a background or a border all around. A label is up to five words: longer
  // text, as a question in a FAQ or a card that is a link, may wrap. A <br> breaks it on purpose.
  const wraps = [];
  const drawn = (style) => {
    const sides = ['Top', 'Right', 'Bottom', 'Left'];
    const border = sides.every(
      (side) => parseFloat(style[`border${side}Width`]) > 0 && style[`border${side}Style`] !== 'none',
    );
    return border || style.backgroundColor !== 'rgba(0, 0, 0, 0)' || style.backgroundImage !== 'none';
  };
  for (const element of all('button, [role=button], a')) {
    if (element.querySelector('br') || !shown(element) || pictured(element)) continue;
    const style = getComputedStyle(element);
    if (element.localName === 'a' && element.getAttribute('role') !== 'button') {
      if (style.display === 'inline' || !drawn(style)) continue;
    }
    const label = readable(element);
    if (label.split(/\s+/).filter(Boolean).length > 5) continue;
    let most = 0;
    for (const node of texts(element)) {
      if (!unread(node, element)) most = Math.max(most, linesOf(rectsOf(node)).length);
    }
    if (most > 1) wraps.push({ element: name(element), text: snippet(label), lines: most });
  }

  // Headings whose last line holds one word under a line of several: balancing the lines would
  // fix them, where a heading of two words on two lines is only narrow. Only the last word's
  // block counts, since a block inside the heading starts lines of its own, and a <br> breaks a
  // heading on purpose.
  const orphans = [];
  for (const heading of all('h1, h2, h3, h4, h5, h6')) {
    if (heading.querySelector('br') || !shown(heading) || pictured(heading)) continue;
    const words = [];
    for (const node of texts(heading)) {
      if (unread(node, heading)) continue;
      const block = blockOf(up(node));
      for (const match of node.data.matchAll(/\S+/g)) {
        const rects = rectsOf(node, match.index, match.index + match[0].length);
        // A word broken across lines ends on the last of them.
        if (rects.length) words.push({ word: match[0], block, rect: rects[rects.length - 1] });
      }
    }
    const block = words.length ? words[words.length - 1].block : null;
    const lines = linesOf(words.filter((word) => word.block === block), ({ rect }) => rect);
    const [above, last] = lines.slice(-2);
    if (lines.length > 1 && last.length === 1 && above.length > 1) {
      orphans.push({ element: name(heading), text: snippet(readable(heading)), word: last[0].word });
    }
  }

  // The elements --select names: their boxes in the page and the --style properties.
  const selected = matches.map(([selector, elements]) => ({
    selector,
    elements: elements.map((element) => {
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
    }),
  }));
  return { overflow, culprits, clipped, ellipsis, wraps, orphans, selected };
})
