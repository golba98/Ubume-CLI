// Follows Playwright's injected script (Apache-2.0, https://github.com/microsoft/playwright).
// DOM walking, visibility and boxes, and the caches that live for one call.

// Computed styles, roles and names are expensive and recursive. They are kept while one call
// runs, never between calls, so a changed page is always read again.
let cache = null;

function withCaches(work) {
  if (cache)
    return work();
  cache = {
    style: new Map(), before: new Map(), after: new Map(), visibility: new Map(),
    role: new Map(), ariaDisabled: new Map(), name: new Map(), hidden: new Map(),
    content: new Map(), contentBefore: new Map(), contentAfter: new Map(), pointer: new Map(),
  };
  try {
    return work();
  } finally {
    cache = null;
  }
}

function memo(kind, key, compute) {
  if (!cache)
    return compute();
  const map = cache[kind];
  if (map.has(key))
    return map.get(key);
  const value = compute();
  map.set(key, value);
  return value;
}

function parentElementOrShadowHost(element) {
  if (element.parentElement)
    return element.parentElement;
  if (!element.parentNode)
    return;
  if (element.parentNode.nodeType === 11 && element.parentNode.host)
    return element.parentNode.host;
}

function enclosingShadowRootOrDocument(element) {
  let node = element;
  while (node.parentNode)
    node = node.parentNode;
  if (node.nodeType === 11 || node.nodeType === 9)
    return node;
}

function closestCrossShadow(element, css) {
  while (element) {
    const closest = element.closest(css);
    if (closest)
      return closest;
    while (element.parentElement)
      element = element.parentElement;
    element = parentElementOrShadowHost(element);
  }
}

// A <form> or <select> can have a child named "tagName" that hides the real property.
function elementSafeTagName(element) {
  const tagName = element.tagName;
  if (typeof tagName === "string") {
    const first = tagName.charCodeAt(0);
    return first >= 97 && first <= 122 ? tagName.toUpperCase() : tagName;
  }
  if (element instanceof HTMLFormElement)
    return "FORM";
  return element.tagName.toUpperCase();
}

function getElementComputedStyle(element, pseudo) {
  const kind = pseudo === "::before" ? "before" : pseudo === "::after" ? "after" : "style";
  return memo(kind, element, () => element.ownerDocument && element.ownerDocument.defaultView
    ? element.ownerDocument.defaultView.getComputedStyle(element, pseudo) : undefined);
}

function isElementStyleVisibilityVisible(element, style) {
  return memo("visibility", element, () => {
    style = style ?? getElementComputedStyle(element);
    if (!style)
      return true;
    // Covers content of a closed <details> and `content-visibility`.
    if (!element.checkVisibility())
      return false;
    return style.visibility === "visible";
  });
}

function computeBox(element) {
  const style = getElementComputedStyle(element);
  if (!style)
    return { visible: true, inline: false };
  const cursor = style.cursor;
  if (style.display === "contents") {
    for (let child = element.firstChild; child; child = child.nextSibling) {
      if (child.nodeType === 1 && isElementVisible(child))
        return { visible: true, inline: false, cursor };
      if (child.nodeType === 3 && isVisibleTextNode(child))
        return { visible: true, inline: true, cursor };
    }
    return { visible: false, inline: false, cursor };
  }
  if (!isElementStyleVisibilityVisible(element, style))
    return { cursor, visible: false, inline: false };
  const rect = element.getBoundingClientRect();
  return { cursor, visible: rect.width > 0 && rect.height > 0, inline: style.display === "inline" };
}

function isElementVisible(element) {
  return computeBox(element).visible;
}

function isVisibleTextNode(node) {
  const range = node.ownerDocument.createRange();
  range.selectNode(node);
  const rect = range.getBoundingClientRect();
  return rect.width > 0 && rect.height > 0;
}

function receivesPointerEvents(element) {
  let e = element;
  let result;
  const passed = [];
  for (; e; e = parentElementOrShadowHost(e)) {
    const known = cache.pointer.get(e);
    if (known !== undefined) {
      result = known;
      break;
    }
    passed.push(e);
    const style = getElementComputedStyle(e);
    if (!style) {
      result = true;
      break;
    }
    if (style.pointerEvents) {
      result = style.pointerEvents !== "none";
      break;
    }
  }
  result = result ?? true;
  for (const one of passed)
    cache.pointer.set(one, result);
  return result;
}

function normalizeWhiteSpace(text) {
  return text.replace(/[\u200b\u00ad]/g, "").trim().replace(/\s+/g, " ");
}
