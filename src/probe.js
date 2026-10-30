// kit probe's measurements of the page as it is now, a function of the --select selectors, the
// --style properties, the --contrast selectors, whether the width is a phone's (for the tap
// target and tiny text notes), how many findings of a kind get a --crops picture (none by
// default) and the --ax selector, which only has to parse here, and of sronly.js's test. The
// checks follow the page as drawn, open shadow roots and slots included. The text checks skip
// text inside [role=img] and [inert], which is a picture or out of use, hidden text, and text in
// an sr-only box, which is for screen readers; --contrast measures the text inside [role=img]
// too.
(({ selects, styles, contrasts = [], phone = false, crops = 0, ax = null }, sronly) => {
  // Flags the page cannot use fail before any measuring.
  for (const property of styles) {
    if (!property.startsWith('--') && !CSS.supports(property, 'inherit')) {
      return { invalid: `--style ${property}: not a CSS property` };
    }
  }
  const query = (flag, selectors) => {
    const found = [];
    for (const selector of selectors) {
      try {
        found.push([selector, [...document.querySelectorAll(selector)]]);
      } catch {
        return { invalid: `${flag} ${selector}: not a valid CSS selector` };
      }
    }
    return found;
  };
  const matches = query('--select', selects);
  if (matches.invalid) return matches;
  // The --contrast selectors match in open shadow roots too, once all() can look there.
  const parsed = query('--contrast', contrasts);
  if (parsed.invalid) return parsed;
  const axed = query('--ax', ax ? [ax] : []);
  if (axed.invalid) return axed;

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
  // The parent in the tree as drawn: a slotted node's slot, a shadow root's host.
  const up = (node) => node.assignedSlot || node.parentElement || node.parentNode?.host || null;
  // The child nodes as drawn: a host's shadow tree, a slot's nodes or its fallback.
  const flat = (element) => {
    if (element.shadowRoot) return [...element.shadowRoot.childNodes];
    if (element.localName === 'slot') {
      const assigned = element.assignedNodes({ flatten: true });
      if (assigned.length) return assigned;
    }
    return [...element.childNodes];
  };
  const kids = (element) => flat(element).filter((node) => node.nodeType === Node.ELEMENT_NODE);
  // An element and the nodes under it as drawn, in order. Scripts and styles hold no text.
  const silent = ['script', 'style', 'template', 'noscript'];
  const tree = (element) => {
    const nodes = [];
    const stack = [element];
    while (stack.length) {
      const node = stack.pop();
      nodes.push(node);
      if (node.nodeType === Node.ELEMENT_NODE && !silent.includes(node.localName)) {
        stack.push(...flat(node).reverse());
      }
    }
    return nodes;
  };
  const texts = (element) =>
    tree(element).filter((node) => node.nodeType === Node.TEXT_NODE && /\S/.test(node.data));
  // innerText leaves out the text a slot shows. Without it the shown text as drawn stands in,
  // with a space where it moves to the lines of another box.
  const readable = (element) => {
    const text = element.innerText ?? '';
    if (/\S/.test(text)) return text;
    let joined = '';
    let last = null;
    for (const node of texts(element)) {
      const parent = boxOf(node);
      if (!parent || !rectsOf(node).length || !shown(parent)) continue;
      const block = blockOf(parent);
      joined += (last !== null && block !== last ? ' ' : '') + node.data;
      last = block;
    }
    return joined;
  };
  // The document and every open shadow root, for the checks that look for elements.
  const scopes = [document];
  for (let index = 0; index < scopes.length; index++) {
    for (const element of scopes[index].querySelectorAll('*')) {
      if (element.shadowRoot) scopes.push(element.shadowRoot);
    }
  }
  const all = (selector) => scopes.flatMap((scope) => [...scope.querySelectorAll(selector)]);
  const within = (element, selector) => {
    for (let node = element; node; node = up(node)) {
      if (node.matches(selector)) return true;
    }
    return false;
  };
  const pictured = (element) => within(element, '[role=img], [inert]');
  const breaks = (element) => tree(element).some((node) => node.localName === 'br');
  const shown = (element) =>
    element.checkVisibility({
      opacityProperty: true,
      visibilityProperty: true,
      checkOpacity: true,
      checkVisibilityCSS: true,
    });
  // A box that clips its content sideways. Overflow does not apply to an inline box, and an <svg>
  // clips what it draws.
  const clipping = (element, style) =>
    style.overflowX !== 'visible' &&
    (!['inline', 'contents'].includes(style.display) || element.localName === 'svg');
  const absolute = (style) => style.position === 'absolute' && style.display !== 'contents';
  // The containing block of an absolutely positioned box. offsetParent skips the boxes of the
  // shadow tree that a slotted box is drawn in, so those are told by their style.
  const transforms = ['transform', 'translate', 'rotate', 'scale', 'perspective'];
  const anchors = (style) =>
    style.position !== 'static' ||
    transforms.some((property) => style[property] !== 'none') ||
    style.transformStyle === 'preserve-3d' ||
    style.filter !== 'none' ||
    style.backdropFilter !== 'none' ||
    style.contentVisibility !== 'visible' ||
    /layout|paint|strict|content/.test(style.contain) ||
    /transform|translate|rotate|scale|perspective|filter/.test(style.willChange);
  const anchorOf = (element) => {
    const parent = element.offsetParent;
    for (let node = up(element); node && node !== parent; node = up(node)) {
      if (node.getRootNode() !== element.getRootNode() && anchors(getComputedStyle(node))) return node;
    }
    return parent;
  };
  // The part of an element's `rect` that its scrolling and clipping containers show, in page
  // pixels for --crops, with the x that a crop narrower than it keeps; null when none of it
  // shows, as for an item scrolled out of view in a list. The body's overflow belongs to the
  // viewport, and no container clips a fixed box. A finding keeps it as a `spot` to compute
  // until `place` knows the finding gets a crop.
  const area = (element, rect, focus) => {
    let [left, top, right, bottom] = [rect.left, rect.top, rect.right, rect.bottom];
    for (let node = element; node; ) {
      const style = getComputedStyle(node);
      if (style.position === 'fixed') break;
      node = absolute(style) ? anchorOf(node) : up(node);
      if (!node || node === body || node === root) break;
      const outer = getComputedStyle(node);
      if (['inline', 'contents'].includes(outer.display)) continue;
      const box = node.getBoundingClientRect();
      const [x, y] = [box.left + node.clientLeft, box.top + node.clientTop];
      if (outer.overflowX !== 'visible') {
        [left, right] = [Math.max(left, x), Math.min(right, x + node.clientWidth)];
      }
      if (outer.overflowY !== 'visible') {
        [top, bottom] = [Math.max(top, y), Math.min(bottom, y + node.clientHeight)];
      }
    }
    if (right < left || bottom < top) return null;
    return { x: left + scrollX, y: top + scrollY, width: right - left, height: bottom - top, focus };
  };
  // The nearest element with a box above a node: a slot and display: contents have none.
  const boxOf = (node) => {
    let element = up(node);
    while (element && getComputedStyle(element).display === 'contents') element = up(element);
    return element;
  };
  // Screen-reader text: an sr-only box (sronly.js) on the way up to `top`.
  const unread = (node, top) => {
    for (let element = up(node); element; element = up(element)) {
      if (sronly(element)) return true;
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
  // The box whose lines hold an element, up to `top`: an inline box sits on the lines of the box
  // around it, and so does an inline block that `atom` lets through.
  const blockOf = (element, atom = () => false, top = null) => {
    let block = element;
    while (block !== top && up(block)) {
      const display = getComputedStyle(block).display;
      const through = display === 'contents' || display.startsWith('inline');
      if (!through || (display.startsWith('inline-') && !atom(block))) break;
      block = up(block);
    }
    return block;
  };
  const oneLine = (element) => linesOf(texts(element).flatMap((node) => rectsOf(node))).length < 2;

  // Overflow: the outermost boxes and runs of text past the end edge. Fixed boxes do not scroll
  // with the page, and a container that scrolls or clips sideways holds its content, except the
  // absolutely positioned boxes whose containing block is outside it. The body's overflow belongs
  // to the viewport. With overflow-x on both html and body there is no sideways scroll, and body
  // cuts off what is past the edge.
  const overflow = root.scrollWidth - root.clientWidth;
  const cutOff =
    body !== null && [root, body].every((element) => getComputedStyle(element).overflowX !== 'visible');
  const beyond = [];
  const past = (rect) => (rtl ? -rect.left : rect.right - width);
  // Whether a container holds each walked element's content.
  const kept = new Map();
  const walk = (element, inside) => {
    kept.set(element, inside);
    let listed = inside;
    for (const node of flat(element)) {
      if (node.nodeType === Node.TEXT_NODE) {
        if (listed || !/\S/.test(node.data)) continue;
        const line = rectsOf(node).sort((a, b) => past(b) - past(a))[0];
        if (line && past(line) > 0.5) {
          beyond.push({ node: boxOf(node) ?? element, text: snippet(node.data), rect: line });
          listed = true;
        }
        continue;
      }
      if (node.nodeType !== Node.ELEMENT_NODE) continue;
      const style = getComputedStyle(node);
      if (style.display === 'none' || style.position === 'fixed') continue;
      const held = absolute(style) ? (kept.get(anchorOf(node)) ?? false) : inside;
      const box = held ? null : node.getBoundingClientRect();
      if (box && box.width > 0 && box.height > 0 && past(box) > 0.5) {
        beyond.push({ node, rect: box });
        continue;
      }
      const count = beyond.length;
      const holds = node !== body && clipping(node, style);
      walk(node, held || holds);
      if (held || holds || beyond.length > count || !(node instanceof HTMLElement)) continue;
      // What runs past the edge from a box inside it with no child past it is its ::before or
      // ::after, which no walk reaches: the box's scroll extent, towards the end of its own
      // direction, tells, and the box gets the crop. An SVG element's scroll extent is not its
      // drawing's.
      const extent = extentOf(node, box, style);
      if (past(extent) > 0.5) {
        const pseudos = pseudosOf(node);
        // With both drawn, the one past the edge is the one whose removal brings the extent
        // back; when neither alone does, both are named.
        const alone = (pseudo) => !passesWithout(node, pseudo, box, style);
        const passing = pseudos.length > 1 ? pseudos.filter(alone) : pseudos;
        const named = passing.length ? passing : pseudos;
        // Whether the pseudo-element past the edge shows content, for what overflow-x on html
        // and body cuts off: an empty string or a hidden one is decoration.
        const says = named.length
          ? named.some((pseudo) => {
              const look = getComputedStyle(node, pseudo);
              return look.visibility !== 'hidden' && /[^"\s]/.test(look.content);
            })
          : undefined;
        beyond.push({ node, pseudo: named.join('/'), says, rect: extent, box });
      }
    }
  };
  // An element's scroll extent from its own box. Scroll sizes are whole pixels, measured from
  // the box's edges snapped to pixels, so the start is snapped too: what passes the edge by
  // more than half a pixel, and so scrolls the page by 1 px, shows past it by 1 px.
  const extentOf = (node, box, style) => {
    const start = Math.round(box.left) + node.clientLeft;
    return style.direction === 'rtl'
      ? new DOMRect(start + node.clientWidth - node.scrollWidth, box.top, node.scrollWidth, box.height)
      : new DOMRect(box.left, box.top, start + node.scrollWidth - box.left, box.height);
  };
  // The pseudo-elements of an element that make a box.
  const pseudosOf = (node) =>
    ['::before', '::after'].filter((pseudo) => {
      const look = getComputedStyle(node, pseudo);
      return !['none', 'normal'].includes(look.content) && look.display !== 'none';
    });
  // Whether the element's extent still passes the edge without one of its pseudo-elements, for a
  // moment and for the element alone: a constructed stylesheet, which no mutation observer
  // sees, hides it by the element's path. In a shadow root, which the path does not reach, it
  // answers yes.
  const passesWithout = (node, pseudo, box, style) => {
    if (node.getRootNode() !== document) return true;
    let path = '';
    for (let element = node; element !== root; element = element.parentElement) {
      path = ` > :nth-child(${[...element.parentElement.children].indexOf(element) + 1})${path}`;
    }
    const sheet = new CSSStyleSheet();
    sheet.replaceSync(`:root${path}${pseudo} { display: none !important; }`);
    const sheets = [...document.adoptedStyleSheets];
    document.adoptedStyleSheets = [...sheets, sheet];
    const passes = past(extentOf(node, box, style)) > 0.5;
    document.adoptedStyleSheets = sheets;
    return passes;
  };
  if (overflow > 0 || cutOff) walk(root, false);
  // What body cuts off matters when it is content: a visible box that holds text or media, not
  // decoration. A pseudo-element counts by its own content, not its box's.
  const media =
    'img:not([alt=""]), video, iframe, input, select, textarea, button, [role=img], svg[aria-label]';
  const content = ({ node, text, says }) =>
    shown(node) &&
    !within(node, '[aria-hidden=true]') &&
    (text !== undefined ||
      (says ??
        (/\S/.test(readable(node)) ||
          tree(node).some((item) => item.nodeType === Node.ELEMENT_NODE && item.matches(media)))));
  const culprits = (overflow > 0 ? beyond : beyond.filter(content))
    .map(({ node, pseudo = '', text, rect, box = rect }) => ({
      element: name(node) + pseudo,
      text,
      x: round(rect.left),
      width: round(rect.width),
      out: round(past(rect)),
      spot: () => area(node, box, (rtl ? 0 : width) + scrollX),
    }))
    .sort((a, b) => b.out - a.out);

  // Clipped text: text that runs past an edge of the nearest container that clips it sideways,
  // partly shown. A box that moves between them is cut on purpose, as a ticker's text or the
  // next slide of a carousel are, and so is text wholly outside the container.
  const clipped = [];
  const ellipsis = [];
  // The nearest container that clips an element's content. An absolutely positioned box answers
  // to its containing block, and no container holds a fixed one.
  const clippers = new Map();
  const clipper = (element) => {
    const path = [];
    let found = null;
    for (let node = element; node && node !== body && node !== root; ) {
      if (clippers.has(node)) {
        found = clippers.get(node);
        break;
      }
      path.push(node);
      const style = getComputedStyle(node);
      if (clipping(node, style)) {
        found = node;
        break;
      }
      if (style.position === 'fixed') break;
      node = absolute(style) ? anchorOf(node) : up(node);
    }
    for (const node of path) clippers.set(node, found);
    return found;
  };
  // A box moves when an animation of its place runs, as a ticker's does, or when it is a
  // transformed track of items side by side that holds more than the container shows, as a
  // carousel's does: an item lies wholly outside the container.
  const slides = (animation) =>
    ['running', 'paused'].includes(animation.playState) &&
    (animation.effect?.getKeyframes() ?? []).some((frame) =>
      ['transform', 'translate', 'left', 'marginLeft'].some((property) => property in frame),
    );
  // The child boxes as drawn: a slot or a display: contents child gives its own.
  const boxesOf = (element) =>
    kids(element).flatMap((kid) => (getComputedStyle(kid).display === 'contents' ? boxesOf(kid) : [kid]));
  const track = (element, left, right) => {
    const rects = boxesOf(element)
      .map((kid) => kid.getBoundingClientRect())
      .filter((rect) => rect.width > 0 && rect.height > 0);
    const [first, second] = rects;
    const row =
      second !== undefined &&
      second.top < first.bottom &&
      second.bottom > first.top &&
      (second.left >= first.right - 1 || second.right <= first.left + 1);
    return row && rects.some((rect) => rect.right <= left + 0.5 || rect.left >= right - 0.5);
  };
  const moving = (element, box, left, right) => {
    for (let node = element; node && node !== box; node = up(node)) {
      const style = getComputedStyle(node);
      if (['inline', 'contents'].includes(style.display)) continue;
      if (node.getAnimations().some(slides)) return true;
      const transformed = style.transform !== 'none' || style.willChange.includes('transform');
      if (transformed && track(node, left, right)) return true;
    }
    return false;
  };
  // Tiny text, at a phone's width: shown text drawn under 12 px, one finding per box, taken in
  // the clipped text pass. The drawn size is the computed font-size scaled by the transforms and
  // scale of the box and the boxes around it. Text inside an <svg>, which its viewBox scales,
  // is left out.
  const tiny = [];
  const small = new Set();
  const scales = new Map();
  // The horizontal and vertical scale of an element's drawing. An inline box, which is not
  // replaced, takes no transform.
  const scaleOf = (element) => {
    if (!element) return [1, 1];
    if (!scales.has(element)) {
      const style = getComputedStyle(element);
      let [x, y] = scaleOf(up(element));
      if (!['inline', 'contents'].includes(style.display)) {
        if (style.transform !== 'none') {
          const matrix = new DOMMatrixReadOnly(style.transform);
          [x, y] = [x * Math.hypot(matrix.a, matrix.b), y * Math.hypot(matrix.c, matrix.d)];
        }
        if (style.scale !== 'none') {
          const [sx, sy = sx] = style.scale.split(' ').map(parseFloat);
          [x, y] = [x * sx, y * sy];
        }
      }
      scales.set(element, [x, y]);
    }
    return scales.get(element);
  };
  const noteTiny = (node, parent) => {
    if (!phone || !parent || small.has(parent) || parent instanceof SVGElement) return;
    const size = parseFloat(getComputedStyle(parent).fontSize) * Math.min(...scaleOf(parent));
    if (!(size < 12) || !rectsOf(node).length || !shown(parent)) return;
    if (pictured(parent) || unread(node)) return;
    small.add(parent);
    tiny.push({
      element: name(parent),
      text: snippet(node.data),
      size: round(size),
      spot: () => area(parent, parent.getBoundingClientRect()),
    });
  };

  const reported = new Set();
  for (const node of texts(body || root)) {
    const parent = boxOf(node);
    noteTiny(node, parent);
    const box = parent && clipper(parent);
    if (!box || reported.has(box)) continue;
    const style = getComputedStyle(box);
    if (!['hidden', 'clip'].includes(style.overflowX) || sronly(box)) continue;
    const left = box.getBoundingClientRect().left + box.clientLeft;
    const right = left + box.clientWidth;
    let cut = 0;
    let edge = right;
    for (const line of rectsOf(node)) {
      if (line.left < right - 0.5 && line.right > right + 1 && line.right - right > cut) {
        [cut, edge] = [line.right - right, right];
      }
      if (line.right > left + 0.5 && line.left < left - 1 && left - line.left > cut) {
        [cut, edge] = [left - line.left, left];
      }
    }
    if (cut === 0 || !shown(parent) || pictured(parent) || moving(parent, box, left, right)) continue;
    reported.add(box);
    const finding = {
      element: name(box),
      text: snippet(node.data),
      cut: round(cut),
      spot: () => area(box, box.getBoundingClientRect(), edge + scrollX),
    };
    // The container draws an ellipsis on its own lines, not in a flex item or a block inside it.
    const dots = style.textOverflow === 'ellipsis' && blockOf(parent, () => true, box) === box;
    (dots ? ellipsis : clipped).push(finding);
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
    if (!shown(element) || pictured(element) || breaks(element)) continue;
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
    if (most > 1) {
      const found = { element: name(element), text: snippet(label), lines: most };
      wraps.push({ ...found, spot: () => area(element, element.getBoundingClientRect()) });
    }
  }

  // Headings whose last line holds one word under a line of several: balancing the lines would
  // fix them, where a heading of two words on two lines is only narrow. Only the last word's
  // block counts, since a block inside the heading starts lines of its own, and a <br> breaks a
  // heading on purpose.
  const orphans = [];
  for (const heading of all('h1, h2, h3, h4, h5, h6')) {
    if (!shown(heading) || pictured(heading) || breaks(heading)) continue;
    const words = [];
    for (const node of texts(heading)) {
      if (unread(node, heading)) continue;
      // An inline block of one line sits on the heading's lines; one that wraps has its own.
      const block = blockOf(up(node), oneLine);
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
      orphans.push({
        element: name(heading),
        text: snippet(readable(heading)),
        word: last[0].word,
        spot: () => area(heading, heading.getBoundingClientRect()),
      });
    }
  }

  // Tap targets under 24×24 CSS px (WCAG 2.5.8), at a phone's width: shown interactive
  // elements, except an inline one inside a run of text, whose lines hold words outside any
  // target. A checkbox or radio button takes in the boxes of its labels.
  const targets = [];
  const interactive =
    'a[href], button, input:not([type=hidden]), select, textarea, summary, [role=button], ' +
    '[role=link], [role=checkbox], [role=tab], [role=menuitem]';
  const target = (element) =>
    element.matches(interactive) || parseInt(element.getAttribute('tabindex'), 10) >= 0;
  // The rects of the words on a block's own lines outside any target, once per block: text in
  // an inline block or a block inside it has lines of its own.
  const words = new Map();
  const wordsOf = (block) => {
    if (!words.has(block)) {
      const rects = [];
      for (const node of texts(block)) {
        let inside = false;
        for (let at = up(node); at && at !== block && !inside; at = up(at)) {
          inside = target(at) || !['inline', 'contents'].includes(getComputedStyle(at).display);
        }
        if (inside) continue;
        for (const match of node.data.matchAll(/[\p{L}\p{N}]+/gu)) {
          rects.push(...rectsOf(node, match.index, match.index + match[0].length));
        }
      }
      words.set(block, rects);
    }
    return words.get(block);
  };
  // Whether two rects sit on one line: the middle of each is within the other's height.
  const level = (a, b) => {
    const [middleA, middleB] = [(a.top + a.bottom) / 2, (b.top + b.bottom) / 2];
    return (middleA > b.top && middleA < b.bottom) || (middleB > a.top && middleB < a.bottom);
  };
  // A target in a run of text: words outside any target sit on its lines, or on the line just
  // before or after it, closer than a line's height, as when only punctuation follows a link
  // that wraps.
  const inRun = (element) => {
    if (getComputedStyle(element).display !== 'inline') return false;
    const lines = [...element.getClientRects()].filter((rect) => rect.height > 0);
    if (!lines.length) return false;
    const [first, last] = [lines[0], lines[lines.length - 1]];
    return wordsOf(blockOf(element)).some(
      (word) =>
        lines.some((line) => level(word, line)) ||
        (word.bottom <= first.top + 0.5 && first.top - word.bottom < first.height) ||
        (word.top >= last.bottom - 0.5 && word.top - last.bottom < last.height),
    );
  };
  // The box a target takes: the largest of a checkbox's or radio button's and its shown labels'.
  const reach = (element) => {
    let box = element.getBoundingClientRect();
    if (!['checkbox', 'radio'].includes(element.type) || !element.labels) return box;
    for (const label of element.labels) {
      const rect = label.getBoundingClientRect();
      if (shown(label) && rect.width * rect.height > box.width * box.height) box = rect;
    }
    return box;
  };
  if (phone) {
    for (const element of all(`${interactive}, [tabindex]`)) {
      if (!target(element) || !shown(element) || pictured(element)) continue;
      if (sronly(element) || unread(element)) continue;
      const box = reach(element);
      if (box.width === 0 || box.height === 0 || (box.width >= 24 && box.height >= 24)) continue;
      if (inRun(element)) continue;
      targets.push({
        element: name(element),
        text: snippet(readable(element) || element.getAttribute('aria-label') || ''),
        width: round(box.width),
        height: round(box.height),
        spot: () => area(element, box),
      });
    }
  }

  // --contrast: the shown text inside the matches, [role=img] included, one finding per box
  // over all the selectors. The text's colour (an SVG text's fill) and the background colours of
  // its box and the boxes around it are painted over the canvas colour, each box's opacity
  // fading what it holds, and so is the background alone. Text over a background image or
  // gradient, drawn with a transparent colour (a gradient clipped to the text) or with what is
  // not a plain colour (an SVG fill of a gradient) is counted, not measured. Colours go through
  // a canvas, which reads any colour space as sRGB bytes; null is one it rejects.
  const paint = document.createElement('canvas').getContext('2d', { willReadFrequently: true });
  const colors = new Map();
  const rgba = (color) => {
    if (!colors.has(color)) {
      paint.fillStyle = '#000';
      paint.fillStyle = color;
      const first = paint.fillStyle;
      paint.fillStyle = '#fff';
      paint.fillStyle = color;
      let value = null;
      if (paint.fillStyle === first) {
        paint.clearRect(0, 0, 1, 1);
        paint.fillRect(0, 0, 1, 1);
        const [r, g, b, a] = paint.getImageData(0, 0, 1, 1).data;
        value = [r, g, b, a / 255];
      }
      colors.set(color, value);
    }
    return colors.get(color);
  };
  const over = ([r, g, b, a], under) => [r, g, b].map((value, index) => value * a + under[index] * (1 - a));
  // The canvas colour: white, or dark under color-scheme: dark, from the Canvas system colour.
  let canvas = [255, 255, 255];
  if (contrasts.length) {
    const probe = document.createElement('div');
    probe.style.cssText = 'display: none; background-color: Canvas';
    root.append(probe);
    canvas = rgba(getComputedStyle(probe).backgroundColor) ?? canvas;
    probe.remove();
  }
  // The background layers of a box and the boxes around it, outermost first; null over a
  // background image, or a colour the canvas rejects, below which no layer is opaque.
  const layersOf = (element) => {
    const layers = [];
    let opaque = false;
    for (let node = element; node; node = up(node)) {
      const style = getComputedStyle(node);
      if (style.display === 'contents') continue;
      if (style.backgroundImage !== 'none' && !opaque) return null;
      const color = rgba(style.backgroundColor);
      if (!color && !opaque) return null;
      layers.unshift({ color: color ?? [0, 0, 0, 0], opacity: parseFloat(style.opacity) });
      opaque ||= color?.[3] === 1;
    }
    return layers;
  };
  // The colour of the text, `ink`, or of the background alone without it, as drawn.
  const composite = (layers, ink, under = canvas, index = 0) => {
    if (index === layers.length) return ink ? over(ink, under) : under;
    const { color, opacity } = layers[index];
    const inside = composite(layers, ink, over(color, under), index + 1);
    return inside.map((value, channel) => under[channel] + (value - under[channel]) * opacity);
  };
  const luminance = (rgb) => {
    const [r, g, b] = rgb.map((value) => {
      const channel = value / 255;
      return channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4;
    });
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
  };
  const seen = new Set();
  const contrast = contrasts.map((selector) => {
    const elements = all(selector);
    const low = [];
    let unmeasured = 0;
    for (const node of elements.flatMap(texts)) {
      const parent = boxOf(node);
      if (!parent || seen.has(parent) || !rectsOf(node).length || !shown(parent)) continue;
      if (unread(node) || within(parent, '[inert]')) continue;
      seen.add(parent);
      const style = getComputedStyle(parent);
      const svg = parent instanceof SVGElement;
      let ink = rgba(svg ? style.fill : style.webkitTextFillColor || style.color);
      if (ink && svg) ink = [...ink.slice(0, 3), ink[3] * parseFloat(style.fillOpacity)];
      const layers = layersOf(parent);
      if (!layers || !ink || ink[3] === 0) {
        unmeasured++;
        continue;
      }
      const [text, back] = [luminance(composite(layers, ink)), luminance(composite(layers, null))];
      const ratio = (Math.max(text, back) + 0.05) / (Math.min(text, back) + 0.05);
      const size = parseFloat(style.fontSize);
      const needs = size >= 24 || (size >= 18.66 && parseInt(style.fontWeight, 10) >= 700) ? 3 : 4.5;
      if (ratio < needs) {
        low.push({
          element: name(parent),
          text: snippet(node.data),
          ratio: Math.floor(ratio * 10) / 10,
          needs,
          spot: () => area(parent, parent.getBoundingClientRect()),
        });
      }
    }
    return { selector, matched: elements.length, low, unmeasured };
  });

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
        spot: () => area(element, box),
      };
    }),
  }));
  // The page's size and scroll, where --crops are taken. The body's own scroll size counts
  // what overflow-x on html and body cuts off, which no capture shows.
  const frame = [root.scrollWidth, root.scrollHeight, scrollX, scrollY];
  // The areas of the first `crops` findings of a kind, and of the first of the first `crops`
  // culprits that the page shows, which the overflow line gets: what overflow-x on html and body
  // cuts off may lie wholly past the edge, and a translated box above the page.
  const place = (found, count) => {
    found.forEach((item, index) => {
      if (index < count) item.area = item.spot();
      delete item.spot;
    });
  };
  for (const found of [clipped, ellipsis, wraps, orphans, targets, tiny]) place(found, crops);
  for (const { elements } of selected) place(elements, crops);
  // The low contrast findings of all the selectors are one kind.
  place(contrast.flatMap(({ low }) => low), crops);
  const inPage = (start, size, end) => start < end && start + size > 0;
  let tries = crops;
  for (const item of culprits) {
    const spot = tries-- > 0 ? item.spot() : null;
    delete item.spot;
    if (spot && inPage(spot.x, spot.width, frame[0]) && inPage(spot.y, spot.height, frame[1])) {
      [item.area, tries] = [spot, 0];
    }
  }
  return { overflow, culprits, clipped, ellipsis, wraps, orphans, targets, tiny, contrast, selected, frame };
})
