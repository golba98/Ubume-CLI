// Follows Playwright's injected script (Apache-2.0, https://github.com/microsoft/playwright).
// The ARIA snapshot in "ai" mode: a tree of roles and names, a reference for each element the
// pointer can reach, and the clean-up that drops wrappers which say nothing.

// The reference an element was given, kept so that it has the same one in the next snapshot.
const elementRefs = new WeakMap();
let lastRef = 0;

function truncateDataUrl(url) {
  const comma = url.indexOf(",");
  return url.startsWith("data:") && comma !== -1 ? url.slice(0, comma + 1) + "\u2026" : url;
}

function computeAriaRef(node, prefix) {
  if (!node.box.visible || !node.receivesPointerEvents)
    return;
  let known = elementRefs.get(node.element);
  if (!known || known.role !== node.role || known.name !== node.name) {
    known = { role: node.role, name: node.name, ref: prefix + "e" + ++lastRef };
    elementRefs.set(node.element, known);
  }
  node.ref = known.ref;
}

// The node for an element, or null when the element only passes its children on.
function toAriaNode(element, prefix, nameSources) {
  const active = element.ownerDocument.activeElement === element && element.ownerDocument.hasFocus();
  if (element.nodeName === "IFRAME" || element.nodeName === "FRAME") {
    const frame = { role: "iframe", name: "", children: [], props: {}, element, box: computeBox(element), receivesPointerEvents: true, active };
    computeAriaRef(frame, prefix);
    return frame;
  }
  const role = getAriaRole(element) ?? "generic";
  if (role === "presentation" || role === "none")
    return null;
  const name = getElementAccessibleName(element);
  const receives = receivesPointerEvents(element);
  const box = computeBox(element);
  if (role === "generic" && box.inline && element.childNodes.length === 1 && element.childNodes[0].nodeType === 3)
    return null;
  const node = { role, name: normalizeWhiteSpace(name.text), children: [], props: {}, element, box, receivesPointerEvents: receives, active };
  nameSources.set(node, name.elements);
  computeAriaRef(node, prefix);
  if (checkedRoles.includes(role)) {
    const checked = getChecked(element, true);
    node.checked = checked === "error" ? false : checked;
  }
  if (disabledRoles.includes(role))
    node.disabled = getAriaDisabled(element);
  if (expandedRoles.includes(role))
    node.expanded = getAriaExpanded(element);
  if (invalidRoles.includes(role)) {
    const invalid = getAriaInvalid(element);
    node.invalid = invalid === "false" ? false : invalid === "true" ? true : invalid;
  }
  if (levelRoles.includes(role))
    node.level = getAriaLevel(element);
  if (pressedRoles.includes(role))
    node.pressed = getAriaPressed(element);
  if (selectedRoles.includes(role))
    node.selected = getAriaSelected(element);
  if ((element instanceof HTMLInputElement || element instanceof HTMLTextAreaElement)
    && element.type !== "checkbox" && element.type !== "radio" && element.type !== "file")
    node.children = [element.value];
  return node;
}

function generateAriaTree(rootElement, prefix, depthLimit) {
  const visited = new Set();
  const nameSources = new Map();
  const snapshot = {
    root: { role: "fragment", name: "", children: [], props: {}, element: rootElement },
    // ref -> { element, nameFromContentRefs }
    info: new Map(),
    refs: new Map(),
    iframeRefs: [],
  };

  const visit = (parent, node, parentVisible) => {
    if (visited.has(node))
      return;
    visited.add(node);
    if (node.nodeType === 3 && node.nodeValue) {
      if (parentVisible && parent.role !== "textbox")
        parent.children.push(node.nodeValue);
      return;
    }
    if (node.nodeType !== 1)
      return;
    const element = node;
    // What a sighted person or a screen reader can see.
    const visible = !isElementHiddenForAria(element) || isElementVisible(element);
    const owned = [];
    if (element.hasAttribute("aria-owns")) {
      for (const id of element.getAttribute("aria-owns").split(/\s+/)) {
        const found = rootElement.ownerDocument.getElementById(id);
        if (found)
          owned.push(found);
      }
    }
    const child = visible ? toAriaNode(element, prefix, nameSources) : null;
    if (child && element.getAttribute("aria-hidden")?.toLowerCase() === "true")
      child.props["aria-hidden"] = "true";
    let info;
    if (child) {
      if (child.ref) {
        info = { element, nameFromContentRefs: [] };
        snapshot.info.set(child.ref, info);
        snapshot.refs.set(element, child.ref);
        if (child.role === "iframe")
          snapshot.iframeRefs.push(child.ref);
      }
      parent.children.push(child);
    }
    processElement(child || parent, element, owned, visible);
    if (info) {
      for (const contributor of nameSources.get(child) || []) {
        const ref = snapshot.refs.get(contributor);
        if (ref && ref !== child.ref)
          info.nameFromContentRefs.push(ref);
      }
    }
  };

  const processElement = (node, element, owned, parentVisible) => {
    const display = getElementComputedStyle(element)?.display || "inline";
    const spacing = display !== "inline" || element.nodeName === "BR" ? " " : "";
    if (spacing)
      node.children.push(spacing);
    node.children.push(getCSSContent(element, "::before") || "");
    const assigned = element.nodeName === "SLOT" ? element.assignedNodes() : [];
    if (assigned.length) {
      for (const child of assigned)
        visit(node, child, parentVisible);
    } else {
      for (let child = element.firstChild; child; child = child.nextSibling) {
        if (!child.assignedSlot)
          visit(node, child, parentVisible);
      }
      if (element.shadowRoot) {
        for (let child = element.shadowRoot.firstChild; child; child = child.nextSibling)
          visit(node, child, parentVisible);
      }
    }
    for (const child of owned)
      visit(node, child, parentVisible);
    node.children.push(getCSSContent(element, "::after") || "");
    if (spacing)
      node.children.push(spacing);
    if (node.children.length === 1 && node.name === node.children[0])
      node.children = [];
    if (node.role === "link" && element.hasAttribute("href"))
      node.props.url = truncateDataUrl(element.getAttribute("href"));
    if (node.role === "textbox" && element.hasAttribute("placeholder") && element.getAttribute("placeholder") !== node.name)
      node.props.placeholder = element.getAttribute("placeholder");
  };

  withCaches(() => visit(snapshot.root, rootElement, true));
  distill(snapshot, depthLimit);
  return snapshot;
}

const hasPointerCursor = (node) => node.box.cursor === "pointer";
const noProps = (node) => !Object.keys(node.props).length;
const soleText = (node) => node.children.length === 1 && typeof node.children[0] === "string" ? node.children[0] : undefined;

function mergeStringChildren(node) {
  const children = [];
  let buffer = [];
  const flush = () => {
    const text = normalizeWhiteSpace(buffer.join(""));
    if (text)
      children.push(text);
    buffer = [];
  };
  for (const child of node.children) {
    if (typeof child === "string") {
      buffer.push(child);
    } else {
      flush();
      children.push(child);
    }
  }
  flush();
  node.children = children.length === 1 && children[0] === node.name ? [] : children;
}

// Rewrites the tree bottom-up. The order of the rules is part of the result.
function distill(snapshot, maxDepth) {
  // Elements whose text is part of a name, and which have not yet shown up on their own.
  const pending = new Set();
  const namedFrom = (node) => node.ref ? snapshot.info.get(node.ref)?.nameFromContentRefs || [] : [];

  const isClickTarget = (node, ancestors) => !!node.ref && hasPointerCursor(node)
    && !ancestors.some((ancestor) => !!ancestor.ref && hasPointerCursor(ancestor));

  // Returns "remove", "unwrap" or nothing.
  const leave = (node, ancestors) => {
    mergeStringChildren(node);
    // A picture without a name.
    if (node.role === "img" && !node.name && !node.children.length && !isClickTarget(node, ancestors))
      return "remove";
    // A name that only repeats what the children say.
    const sources = namedFrom(node);
    if (sources.length) {
      if (sources.every((ref) => !pending.has(ref)))
        node.name = "";
      else
        sources.forEach((ref) => pending.delete(ref));
    }
    // A generic around one generic with text.
    if (node.role === "generic" && noProps(node) && node.children.length === 1) {
      const child = node.children[0];
      if (typeof child !== "string" && child.role === "generic" && !child.name && !child.active
        && noProps(child) && soleText(child) !== undefined)
        node.children = [child.children[0]];
    }
    // A generic that repeats its parent's name.
    const parent = ancestors[ancestors.length - 1];
    if (parent?.name && node.role === "generic" && !node.active && noProps(node)) {
      const text = node.name ? (node.children.length ? undefined : node.name) : soleText(node);
      if (text && text === parent.name) {
        if (node.ref)
          pending.add(node.ref);
        return "remove";
      }
    }
    // A generic around at most one element the pointer can reach.
    if (node.role === "generic" && !node.name && node.children.length <= 1
      && node.children.every((child) => typeof child !== "string" && !!child.ref)
      && (node.children.length || !isClickTarget(node, ancestors)))
      return "unwrap";
  };

  const ancestors = [];
  const traverse = (node, depth) => {
    const children = [];
    ancestors.push(node);
    for (const child of node.children) {
      if (typeof child === "string") {
        children.push(child);
        continue;
      }
      if (child.ref) {
        for (const ref of namedFrom(child))
          pending.add(ref);
        const beyondDepth = !!maxDepth && depth + 1 > maxDepth;
        const leafGeneric = child.role === "generic" && child.children.every((c) => typeof c === "string");
        if (!beyondDepth && !leafGeneric)
          pending.delete(child.ref);
      }
      traverse(child, depth + 1);
      const verdict = leave(child, ancestors);
      if (verdict === "unwrap")
        children.push(...child.children);
      else if (verdict !== "remove")
        children.push(child);
    }
    ancestors.pop();
    node.children = children;
  };
  traverse(snapshot.root, -1);
  mergeStringChildren(snapshot.root);
}

function renderAriaTree(snapshot, depthLimit) {
  const iframeDepths = {};
  const visit = (ariaNode, depth, renderCursor) => {
    if (ariaNode.role === "iframe" && ariaNode.ref)
      iframeDepths[ariaNode.ref] = depth;
    const node = { role: ariaNode.role };
    if (ariaNode.name)
      node.name = ariaNode.name;
    if (ariaNode.checked === "mixed" || ariaNode.checked === true)
      node.checked = ariaNode.checked;
    if (ariaNode.disabled)
      node.disabled = true;
    if (ariaNode.expanded)
      node.expanded = true;
    if (ariaNode.active)
      node.active = true;
    if (ariaNode.invalid)
      node.invalid = ariaNode.invalid;
    if (ariaNode.level)
      node.level = ariaNode.level;
    if (ariaNode.pressed === "mixed" || ariaNode.pressed === true)
      node.pressed = ariaNode.pressed;
    if (ariaNode.selected === true)
      node.selected = true;
    const pointer = !!ariaNode.ref && renderCursor && hasPointerCursor(ariaNode);
    if (ariaNode.ref) {
      node.ref = ariaNode.ref;
      if (pointer)
        node.cursor = "pointer";
    }
    if (ariaNode.props.url !== undefined)
      node.url = ariaNode.props.url;
    if (ariaNode.props.placeholder !== undefined)
      node.placeholder = ariaNode.props.placeholder;
    if (ariaNode.props["aria-hidden"] !== undefined)
      node.ariaHidden = true;
    const text = soleText(ariaNode);
    if (text !== undefined) {
      node.text = text;
    } else if (!(depthLimit && depth === depthLimit) && ariaNode.children.length) {
      // Only the outermost of nested clickable nodes says so.
      node.children = ariaNode.children.map((child) =>
        typeof child === "string" ? child : visit(child, depth + 1, renderCursor && !pointer));
    }
    return node;
  };
  const json = snapshot.root.children.map((child) =>
    typeof child === "string" ? { role: "text", text: child } : visit(child, 0, true));
  return { json, iframeDepths };
}
