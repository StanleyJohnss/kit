// kit probe --cls: the layout shifts the observer of OBSERVE has seen since the last read, each
// with the scroll it was read at (none at load), sources largest first, then one step of the
// scroll: `down` one viewport, `top` back to the top. Shifts after recent input are left out.
// Gives null when the page has no observer, else `{shifts, y, height, moved}`.
(({ step }) => {
  const take = globalThis[Symbol.for('kit.cls')];
  if (typeof take !== 'function') return null;
  const root = document.scrollingElement || document.documentElement;
  const y = Math.round(scrollY);
  // An element as tag#id.class, with up to three classes, as probe.js names it.
  const name = (node) => {
    const element = node?.nodeType === Node.ELEMENT_NODE ? node : node?.parentElement;
    if (!element) return '(removed)';
    let text = element.localName;
    if (element.id) text += `#${element.id}`;
    for (const name of [...element.classList].slice(0, 3)) text += `.${name}`;
    return text;
  };
  const area = (source) =>
    Math.max(
      source.previousRect.width * source.previousRect.height,
      source.currentRect.width * source.currentRect.height,
    );
  const shifts = take()
    .filter((entry) => !entry.hadRecentInput)
    .map((entry) => ({
      value: entry.value,
      at: Math.round(entry.startTime),
      scroll: step === 'load' ? null : y,
      sources: [...entry.sources].sort((a, b) => area(b) - area(a)).map((source) => name(source.node)),
    }));
  if (step === 'down') scrollTo({ top: y + innerHeight, behavior: 'instant' });
  if (step === 'top') scrollTo({ top: 0, behavior: 'instant' });
  const now = Math.round(scrollY);
  return { shifts, y: now, height: root.scrollHeight, moved: now !== y };
})
