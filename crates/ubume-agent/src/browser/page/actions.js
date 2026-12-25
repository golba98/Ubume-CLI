// Follows Playwright's injected script (Apache-2.0, https://github.com/microsoft/playwright).
// Checking and changing one element, and seeing what a click would hit.

// The element an action is meant for: the control around a text, or behind its label.
function retarget(node, behavior) {
  let element = node.nodeType === 1 ? node : node.parentElement;
  if (!element || behavior === "none")
    return element ?? null;
  if (!element.matches("input, textarea, select") && !element.isContentEditable) {
    element = element.closest(behavior === "button-link"
      ? "button, [role=button], a, [role=link]" : "button, [role=button], [role=checkbox], [role=radio]") || element;
  }
  if (behavior === "follow-label"
    && !element.matches("a, input, textarea, button, select, [role=link], [role=button], [role=checkbox], [role=radio]")
    && !element.isContentEditable) {
    const label = element.closest("label");
    if (label && label.control)
      element = label.control;
  }
  return element;
}

function elementState(node, state) {
  const element = retarget(node, state === "visible" || state === "hidden" ? "none" : "follow-label");
  if (!element || !element.isConnected) {
    return state === "hidden" ? { matches: true, received: "hidden" }
      : { matches: false, received: "error:notconnected" };
  }
  if (state === "visible" || state === "hidden") {
    const visible = isElementVisible(element);
    return { matches: state === "visible" ? visible : !visible, received: visible ? "visible" : "hidden" };
  }
  if (state === "disabled" || state === "enabled") {
    const disabled = getAriaDisabled(element);
    return { matches: state === "disabled" ? disabled : !disabled, received: disabled ? "disabled" : "enabled" };
  }
  if (state === "editable") {
    const disabled = getAriaDisabled(element);
    const readonly = getReadonly(element);
    if (readonly === "error")
      throw new Error("Element is not an <input>, <textarea>, <select> or [contenteditable] and does not have a role allowing [aria-readonly]");
    return { matches: !disabled && !readonly, received: disabled ? "disabled" : readonly ? "readOnly" : "editable" };
  }
  if (state === "checked" || state === "unchecked") {
    const checked = getChecked(element, false);
    if (checked === "error")
      throw new Error("Not a checkbox or radio button");
    const isRadio = element.nodeName === "INPUT" && element.type === "radio";
    return { matches: (state === "checked") === checked, received: checked ? "checked" : "unchecked", isRadio };
  }
  if (state === "indeterminate") {
    const checked = getChecked(element, true);
    if (checked === "error")
      throw new Error("Not a checkbox or radio button");
    return { matches: checked === "mixed", received: checked === true ? "checked" : checked === false ? "unchecked" : "mixed" };
  }
  throw new Error(`Unexpected element state "${state}"`);
}

// Waits until the box is the same in two frames running. `nextFrame` is requestAnimationFrame.
function isStable(node, nextFrame) {
  return new Promise((resolve, reject) => {
    let last;
    const check = () => {
      try {
        const element = retarget(node, "no-follow-label");
        if (!element)
          return resolve("error:notconnected");
        const rect = element.getBoundingClientRect();
        const box = [rect.top, rect.left, rect.width, rect.height];
        if (last)
          return resolve(box.every((value, i) => value === last[i]));
        last = box;
        nextFrame(check);
      } catch (error) {
        reject(error);
      }
    };
    nextFrame(check);
  });
}

function selectText(node) {
  const element = retarget(node, "follow-label");
  if (!element)
    return "error:notconnected";
  const tag = element.nodeName.toLowerCase();
  if (tag === "input") {
    element.select();
    element.focus();
  } else if (tag === "textarea") {
    element.selectionStart = 0;
    element.selectionEnd = element.value.length;
    element.focus();
  } else {
    element.focus();
    const range = element.ownerDocument.createRange();
    range.selectNodeContents(element);
    const selection = element.ownerDocument.defaultView.getSelection();
    if (selection) {
      selection.removeAllRanges();
      selection.addRange(range);
    }
  }
  return "done";
}

function changed(element) {
  element.dispatchEvent(new Event("input", { bubbles: true, composed: true }));
  element.dispatchEvent(new Event("change", { bubbles: true }));
}

// "needsinput" asks the engine to type the value over the selection this leaves.
function fill(node, value) {
  const element = retarget(node, "follow-label");
  if (!element)
    return "error:notconnected";
  const tag = element.nodeName.toLowerCase();
  if (tag === "input") {
    const type = element.type.toLowerCase();
    const setsValue = ["color", "date", "time", "datetime-local", "month", "range", "week"].includes(type);
    if (!setsValue && !["", "email", "number", "password", "search", "tel", "text", "url"].includes(type))
      throw new Error(`Input of type "${type}" cannot be filled`);
    if (type === "number") {
      value = value.trim();
      if (isNaN(Number(value)))
        throw new Error("Cannot type text into input[type=number]");
    }
    if (type === "color")
      value = value.toLowerCase();
    if (setsValue) {
      value = value.trim();
      element.focus();
      element.value = value;
      if (element.value !== value)
        throw new Error("Malformed value");
      changed(element);
      return "done";
    }
  } else if (tag !== "textarea" && !element.isContentEditable) {
    throw new Error("Element is not an <input>, <textarea> or [contenteditable] element");
  }
  selectText(element);
  return "needsinput";
}

// Each wanted option is an element, or `{ valueOrLabel, value, label, index }`.
function selectOptions(node, wanted) {
  const select = retarget(node, "follow-label");
  if (!select)
    return "error:notconnected";
  if (select.nodeName.toLowerCase() !== "select")
    throw new Error("Element is not a <select> element");
  const options = [...select.options];
  const selected = [];
  let remaining = wanted.slice();
  for (let index = 0; index < options.length; index++) {
    const option = options[index];
    const normalized = normalizeWhiteSpace(option.label);
    const sameLabel = (label) => label === option.label || normalizeWhiteSpace(label) === normalized;
    const fits = (want) => want instanceof Node ? option === want
      : (want.valueOrLabel === undefined || want.valueOrLabel === option.value || sameLabel(want.valueOrLabel))
        && (want.value === undefined || want.value === option.value)
        && (want.label === undefined || sameLabel(want.label))
        && (want.index === undefined || want.index === index);
    if (!remaining.some(fits))
      continue;
    if (!elementState(option, "enabled").matches)
      return "error:optionnotenabled";
    selected.push(option);
    if (!select.multiple) {
      remaining = [];
      break;
    }
    remaining = remaining.filter((want) => !fits(want));
  }
  if (remaining.length)
    return "error:optionsnotfound";
  select.value = undefined;
  selected.forEach((option) => option.selected = true);
  changed(select);
  return selected.map((option) => option.value);
}

function focusNode(node, resetSelectionIfNotFocused) {
  if (!node.isConnected)
    return "error:notconnected";
  if (node.nodeType !== 1)
    throw new Error("Node is not an element");
  const active = node.getRootNode().activeElement;
  const wasFocused = active === node && !!node.ownerDocument && node.ownerDocument.hasFocus();
  if (node.isContentEditable && !wasFocused && active && active.blur)
    active.blur();
  // Twice on purpose: the first call does not always take.
  node.focus();
  node.focus();
  if (resetSelectionIfNotFocused && !wasFocused && node.nodeName.toLowerCase() === "input") {
    try {
      node.setSelectionRange(0, 0);
    } catch {
      // Some input types have no selection.
    }
  }
  return "done";
}

const oneLine = (text) => text.replace(/\n/g, "\u21b5").replace(/\t/g, "\u21c6");

function trimWithEllipsis(text, cap) {
  if (text.length <= cap)
    return text;
  const chars = [...text];
  return chars.length > cap ? chars.slice(0, cap - 1).join("") + "\u2026" : text;
}

const voidTags = ["AREA", "BASE", "BR", "COL", "COMMAND", "EMBED", "HR", "IMG", "INPUT", "KEYGEN", "LINK", "MENUITEM", "META", "PARAM", "SOURCE", "TRACK", "WBR"];
const booleanAttributes = ["checked", "selected", "disabled", "readonly", "multiple"];

// A short description of an element, for the message about what is in the way.
function previewNode(node) {
  if (node.nodeType === 3)
    return oneLine(`#text=${node.nodeValue || ""}`);
  if (node.nodeType !== 1)
    return oneLine(`<${node.nodeName.toLowerCase()} />`);
  const attributes = [];
  for (let i = 0; i < node.attributes.length; i++) {
    const { name, value } = node.attributes[i];
    if (name !== "style")
      attributes.push(!value && booleanAttributes.includes(name) ? ` ${name}` : ` ${name}="${value}"`);
  }
  attributes.sort((a, b) => a.length - b.length);
  const tag = node.nodeName.toLowerCase();
  const attributeText = trimWithEllipsis(attributes.join(""), 500);
  if (voidTags.includes(node.nodeName))
    return oneLine(`<${tag}${attributeText}/>`);
  const children = node.childNodes;
  let onlyText = children.length <= 5;
  for (let i = 0; onlyText && i < children.length; i++)
    onlyText = children[i].nodeType === 3;
  const text = onlyText ? node.textContent || "" : children.length ? "\u2026" : "";
  return oneLine(`<${tag}${attributeText}>${trimWithEllipsis(text, 50)}</${tag}>`);
}

// "done" when the point lands on the target or inside it; otherwise what is there instead.
function expectHitTarget(hitPoint, targetElement) {
  // The document and shadow roots between the target and the top.
  const roots = [];
  for (let inside = targetElement; inside;) {
    const root = enclosingShadowRootOrDocument(inside);
    if (!root)
      break;
    roots.push(root);
    if (root.nodeType === 9)
      break;
    inside = root.host;
  }
  let hit;
  for (let index = roots.length - 1; index >= 0; index--) {
    const root = roots[index];
    const elements = root.elementsFromPoint(hitPoint.x, hitPoint.y);
    const single = root.elementFromPoint(hitPoint.x, hitPoint.y);
    // Chromium leaves a `display: contents` element out of the list.
    if (single && elements[0] && parentElementOrShadowHost(single) === elements[0]
      && window.getComputedStyle(single)?.display === "contents")
      elements.unshift(single);
    if (elements[0] && elements[0].shadowRoot === root && elements[1] === single)
      elements.shift();
    if (!elements[0])
      break;
    hit = elements[0];
    if (index && hit !== roots[index - 1].host)
      break;
  }
  const passed = [];
  while (hit && hit !== targetElement) {
    passed.push(hit);
    hit = hit.assignedSlot ?? parentElementOrShadowHost(hit);
  }
  if (hit === targetElement)
    return "done";
  const description = previewNode(passed[0] || document.documentElement);
  for (let element = targetElement; element; element = parentElementOrShadowHost(element)) {
    const index = passed.indexOf(element);
    if (index !== -1) {
      if (index > 1)
        return { hitTargetDescription: `${description} from ${previewNode(passed[index - 1])} subtree` };
      break;
    }
  }
  return { hitTargetDescription: description };
}

// The events of each kind of pointer action.
const hitTargetEvents = {
  hover: ["mousemove"],
  tap: ["pointerdown", "pointerup", "touchstart", "touchend", "touchcancel"],
  mouse: ["mousedown", "mouseup", "pointerdown", "pointerup", "click", "auxclick", "dblclick", "contextmenu"],
};

// One capturing listener per event, put on the window as soon as the script loads: ahead of
// every listener the page adds later.
function hitTargetWatcher() {
  let current;
  const listener = (event) => current?.(event);
  const listen = () => {
    for (const event of new Set(Object.values(hitTargetEvents).flat()))
      window.addEventListener(event, listener, { capture: true, passive: false });
  };
  listen();

  // `document.open()` drops every window listener without saying so.
  // The page can listen for any name, so this one says nothing about who is here.
  const probe = "_" + Math.random().toString(36).slice(2);
  let seen = false;
  const onProbe = () => seen = true;
  window.addEventListener(probe, onProbe);
  new MutationObserver((entries) => {
    if (!entries.some((entry) => Array.from(entry.addedNodes).includes(document.documentElement)))
      return;
    seen = false;
    window.dispatchEvent(new CustomEvent(probe));
    if (seen)
      return;
    window.addEventListener(probe, onProbe);
    listen();
  }).observe(document, { childList: true });

  // Watches the events of one action. `stop()` says whether they went to the target.
  return (node, action, hitPoint, blockAllEvents) => {
    const element = retarget(node, "button-link");
    if (!element || !element.isConnected)
      return "error:notconnected";
    if (hitPoint) {
      const before = expectHitTarget(hitPoint, element);
      if (before !== "done")
        return before.hitTargetDescription;
    }
    if (action === "drag")
      return { stop: () => "done" };
    let result;
    const watch = (event) => {
      if (!hitTargetEvents[action].includes(event.type) || !event.isTrusted)
        return;
      const point = !!window.TouchEvent && event instanceof window.TouchEvent ? event.touches[0] : event;
      if (result === undefined && point)
        result = expectHitTarget({ x: point.clientX, y: point.clientY }, element);
      // The wrong element must not get the click, nor any event after it.
      if (blockAllEvents || (result !== "done" && result !== undefined)) {
        event.preventDefault();
        event.stopPropagation();
        event.stopImmediatePropagation();
      }
    };
    current = watch;
    return {
      stop: () => {
        if (current === watch)
          current = undefined;
        return result || "done";
      },
    };
  };
}

// Where the content of an <iframe> starts inside its box, for hit tests from the outer page.
function describeIFrameStyle(iframe) {
  if (!iframe.ownerDocument || !iframe.ownerDocument.defaultView)
    return "error:notconnected";
  const view = iframe.ownerDocument.defaultView;
  for (let e = iframe; e; e = parentElementOrShadowHost(e)) {
    if (view.getComputedStyle(e).transform !== "none")
      return "transformed";
  }
  const style = view.getComputedStyle(iframe);
  return {
    left: parseInt(style.borderLeftWidth || "", 10) + parseInt(style.paddingLeft || "", 10),
    top: parseInt(style.borderTopWidth || "", 10) + parseInt(style.paddingTop || "", 10),
  };
}
