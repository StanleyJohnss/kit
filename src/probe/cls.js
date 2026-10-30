// kit probe --cls, run before the page's own scripts in the top frame: a PerformanceObserver keeps
// the page's layout shifts from its start, and a reader under Symbol.for('kit.cls') gives the
// shifts since its last call, then takes one step of the scroll. A function of name.js's names.
// An engine without layout-shift entries gets no reader.
((name) => {
  const key = Symbol.for('kit.cls');
  if (window !== window.top || globalThis[key]) return;
  if (!globalThis.PerformanceObserver?.supportedEntryTypes?.includes('layout-shift')) return;
  const entries = [];
  const observer = new PerformanceObserver((list) => entries.push(...list.getEntries()));
  observer.observe({ type: 'layout-shift', buffered: true });
  // The source's largest box, before or after the shift.
  const area = (source) =>
    Math.max(
      source.previousRect.width * source.previousRect.height,
      source.currentRect.width * source.currentRect.height,
    );
  const label = (node) => {
    const element = node?.nodeType === Node.ELEMENT_NODE ? node : node?.parentElement;
    return element ? name(element) : '(removed)';
  };
  // `step` names the phase of the shifts read and the scroll after the read: `start` (load) and
  // `top` scroll to the top, `down` one viewport down, `load`, `stay` (scroll) and `back` (after
  // the scroll back to the top) do not scroll. Shifts after recent input are left out.
  const read = (step) => {
    entries.push(...observer.takeRecords());
    const y = Math.round(scrollY);
    const phase = { load: 'load', start: 'load', back: 'back' }[step] ?? 'scroll';
    const shifts = entries
      .splice(0)
      .filter((entry) => !entry.hadRecentInput)
      .map((entry) => ({
        value: entry.value,
        at: Math.round(entry.startTime),
        phase,
        scroll: phase === 'load' ? null : y,
        sources: [...entry.sources].sort((a, b) => area(b) - area(a)).map((source) => label(source.node)),
      }));
    if (step === 'down') scrollTo({ top: y + innerHeight, behavior: 'instant' });
    if (step === 'start' || step === 'top') scrollTo({ top: 0, behavior: 'instant' });
    const now = Math.round(scrollY);
    const root = document.scrollingElement || document.documentElement;
    return { shifts, y: now, height: root.scrollHeight, moved: now !== y };
  };
  Object.defineProperty(globalThis, key, { value: read });
})
