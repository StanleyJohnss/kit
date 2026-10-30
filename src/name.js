// An element as tag#id.class, with up to three classes: how kit probe's scripts name elements.
(element) => {
  let text = element.localName;
  if (element.id) text += `#${element.id}`;
  for (const name of [...element.classList].slice(0, 3)) text += `.${name}`;
  return text;
}
