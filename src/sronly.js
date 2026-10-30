// Whether an element is the box of screen-reader text, as an sr-only class draws it, for kit
// probe and kit site check: it clips its content and shows none of it, being under 2 px, cut to
// no area by `clip: rect(...)`, or by a `clip-path: inset(...)` of 50% or more. Padding can make
// the box larger than 2 px. The root is never one, nor is a body whose overflow belongs to the
// viewport, as an app shell's `overflow: hidden` on a body of no height.
(element) => {
  const root = document.documentElement;
  if (element === root) return false;
  if (element === document.body) {
    const outer = getComputedStyle(root);
    if (outer.overflowX === 'visible' && outer.overflowY === 'visible') return false;
  }
  const style = getComputedStyle(element);
  const clips =
    style.overflowX !== 'visible' ||
    style.overflowY !== 'visible' ||
    style.clip !== 'auto' ||
    style.clipPath !== 'none';
  if (!clips) return false;
  const box = element.getBoundingClientRect();
  if (box.width < 2 || box.height < 2) return true;
  // An auto edge of the clip is the box's own.
  const rect = /^rect\((.*)\)$/.exec(style.clip);
  if (rect && ['absolute', 'fixed'].includes(style.position)) {
    const edges = rect[1].split(/[\s,]+/).map(parseFloat);
    const [top, right, bottom, left] = edges.map((edge, index) =>
      Number.isNaN(edge) ? [0, box.width, box.height, 0][index] : edge,
    );
    if (right <= left || bottom <= top) return true;
  }
  const inset = /^inset\((.*)\)$/.exec(style.clipPath);
  if (inset) {
    const [top, right = top, bottom = top, left = right] = inset[1].split(' round ')[0].trim().split(/\s+/);
    const length = (value, size) =>
      (value.endsWith('%') ? (parseFloat(value) * size) / 100 : parseFloat(value)) || 0;
    const tall = length(top, box.height) + length(bottom, box.height);
    return tall >= box.height || length(left, box.width) + length(right, box.width) >= box.width;
  }
  return false;
}
