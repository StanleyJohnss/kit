// Whether an element is the box of screen-reader text, as an sr-only class draws it, for kit
// probe and kit site check: it clips its content and shows none of it, being under 2 px, cut to
// no area by `clip: rect(...)`, or by a `clip-path: inset(...)` of 50% or more. Padding can make
// the box larger than 2 px. <html> and <body> never are, as an app shell's of no height with
// `overflow: hidden`, whose content is a fixed box.
(element) => {
  if (element === document.documentElement || element === document.body) return false;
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
