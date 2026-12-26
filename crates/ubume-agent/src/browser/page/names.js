// Follows Playwright's injected script (Apache-2.0, https://github.com/microsoft/playwright).
// The accessible name, after https://w3c.github.io/accname, as Playwright computes it.
// A result is `{ text, elements }`: the elements are those whose content made up the text.

const namedByContentRoles = ["button", "cell", "checkbox", "columnheader", "gridcell", "heading", "link", "menuitem", "menuitemcheckbox", "menuitemradio", "option", "radio", "row", "rowheader", "switch", "tab", "tooltip", "treeitem"];
const namedByContentWhenInsideRoles = ["", "caption", "code", "contentinfo", "definition", "deletion", "emphasis", "insertion", "list", "listitem", "mark", "none", "paragraph", "presentation", "region", "row", "rowgroup", "section", "strong", "subscript", "superscript", "table", "term", "time"];
const namingProhibitedRoles = ["caption", "code", "definition", "deletion", "emphasis", "generic", "insertion", "mark", "paragraph", "presentation", "strong", "subscript", "suggestion", "superscript", "term", "time"];

function emptyName() {
  return { text: "" };
}

function nameFrom(text, element) {
  return { text: text || "", elements: text ? new Set([element]) : undefined };
}

function joinNames(parts, separator) {
  const elements = new Set();
  for (const part of parts) {
    for (const element of part.elements || [])
      elements.add(element);
  }
  return { text: parts.map((part) => part.text).join(separator), elements };
}

function asFlatString(text) {
  return text.split("\u00a0")
    .map((chunk) => chunk.replace(/\r\n/g, "\n").replace(/[\u200b\u00ad]/g, "").replace(/\s\s*/g, " "))
    .join("\u00a0").trim();
}

function getElementAccessibleName(element) {
  return memo("name", element, () => {
    if (namingProhibitedRoles.includes(getAriaRole(element) || ""))
      return emptyName();
    const result = textAlternative(element, { visited: new Set(), target: "self" });
    return { text: asFlatString(result.text), elements: result.elements };
  });
}

function queryInAriaOwned(element, selector) {
  const result = [...element.querySelectorAll(selector)];
  for (const owned of getIdRefs(element, element.getAttribute("aria-owns"))) {
    if (owned.matches(selector))
      result.push(owned);
    result.push(...owned.querySelectorAll(selector));
  }
  return result;
}

// The text a `content` property adds, or undefined when it adds nothing that can be read.
function getCSSContent(element, pseudo) {
  const kind = pseudo === "::before" ? "contentBefore" : pseudo === "::after" ? "contentAfter" : "content";
  return memo(kind, element, () => {
    const style = getElementComputedStyle(element, pseudo);
    let content;
    if (style && style.content && style.content !== "none" && style.content !== "normal"
      && style.display !== "none" && style.visibility !== "hidden")
      content = parseContentValue(element, style.content, !!pseudo);
    if (pseudo && content !== undefined && (style.display || "inline") !== "inline")
      content = " " + content + " ";
    return content;
  });
}

function parseContentValue(element, content, isPseudo) {
  try {
    let tokens = tokenizeCSS(content).filter((token) => token.type !== "ws");
    const slash = tokens.findIndex((token) => token.type === "delim" && token.value === "/");
    if (slash !== -1)
      tokens = tokens.slice(slash + 1);
    else if (!isPseudo)
      return;
    const parts = [];
    for (let i = 0; i < tokens.length; i++) {
      if (tokens[i].type === "string") {
        parts.push(tokens[i].value);
      } else if (tokens[i].type === "function" && tokens[i].value === "attr"
        && tokens[i + 1]?.type === "ident" && tokens[i + 2]?.type === ")") {
        parts.push(element.getAttribute(tokens[i + 1].value) || "");
        i += 2;
      } else {
        return;
      }
    }
    return parts.join("");
  } catch {
    // Content that cannot be read adds nothing.
  }
}

function getAriaLabelledByElements(element) {
  const ref = element.getAttribute("aria-labelledby");
  if (ref === null)
    return null;
  const refs = getIdRefs(element, ref);
  return refs.length ? refs : null;
}

// What `visit` of an element found by a reference (label, caption, ...) starts from.
function reference(element) {
  return { hidden: isElementHiddenForAria(element) };
}

function nameFromLabels(labels, options) {
  return joinNames([...labels].map((label) => textAlternative(label, {
    visited: options.visited,
    label: reference(label),
    labelledBy: undefined,
    native: undefined,
    target: undefined,
  })).filter((name) => !!name.text), " ");
}

// `options.target` says whether the walk is still on or inside the element being named.
// `labelledBy`, `label` and `native` say how it got here, and whether that start was hidden.
function textAlternative(element, options) {
  if (options.visited.has(element))
    return emptyName();
  const childOptions = { ...options, target: options.target === "self" ? "descendant" : options.target };

  const fromHidden = options.labelledBy?.hidden || options.native?.hidden || options.label?.hidden;
  if (isElementIgnoredForAria(element) || (!fromHidden && isElementHiddenForAria(element))) {
    options.visited.add(element);
    return emptyName();
  }

  // aria-labelledby
  const labelledBy = getAriaLabelledByElements(element);
  if (!options.labelledBy) {
    const name = joinNames((labelledBy || []).map((ref) => textAlternative(ref, {
      ...options,
      labelledBy: reference(ref),
      target: undefined,
      label: undefined,
      native: undefined,
    })), " ");
    if (name.text)
      return name;
  }

  const role = getAriaRole(element) || "";
  const tag = elementSafeTagName(element);
  const done = (text) => nameFrom(text, element);
  const visitSelf = () => options.visited.add(element);
  const attribute = (name) => element.getAttribute(name) || "";

  // A control inside a label or a name contributes its value, not its own name.
  if (options.label || options.labelledBy || options.target === "descendant") {
    const isOwnLabel = [...element.labels || []].includes(element);
    const isOwnLabelledBy = (labelledBy || []).includes(element);
    if (!isOwnLabel && !isOwnLabelledBy) {
      if (role === "textbox" || role === "searchbox") {
        visitSelf();
        return done(tag === "INPUT" || tag === "TEXTAREA" ? element.value : element.textContent);
      }
      if (role === "combobox" || role === "listbox") {
        visitSelf();
        let selected;
        if (tag === "SELECT") {
          selected = [...element.selectedOptions];
          if (!selected.length && element.options.length)
            selected.push(element.options[0]);
        } else {
          const listbox = role === "combobox"
            ? queryInAriaOwned(element, "*").find((e) => getAriaRole(e) === "listbox") : element;
          selected = listbox
            ? queryInAriaOwned(listbox, '[aria-selected="true"]').filter((e) => getAriaRole(e) === "option") : [];
        }
        if (!selected.length && tag === "INPUT")
          return done(element.value);
        return joinNames(selected.map((option) => textAlternative(option, childOptions)), " ");
      }
      if (["progressbar", "scrollbar", "slider", "spinbutton", "meter"].includes(role)) {
        visitSelf();
        if (element.hasAttribute("aria-valuetext"))
          return done(element.getAttribute("aria-valuetext"));
        if (element.hasAttribute("aria-valuenow"))
          return done(element.getAttribute("aria-valuenow"));
        return done(element.getAttribute("value"));
      }
      if (role === "menu") {
        visitSelf();
        return emptyName();
      }
    }
  }

  const ariaLabel = attribute("aria-label");
  if (ariaLabel.trim()) {
    visitSelf();
    return done(ariaLabel);
  }

  // The names HTML itself gives.
  if (role !== "presentation" && role !== "none") {
    if (tag === "INPUT" && ["button", "submit", "reset"].includes(element.type)) {
      visitSelf();
      const value = element.value || "";
      if (value.trim())
        return done(value);
      if (element.type === "submit")
        return done("Submit");
      if (element.type === "reset")
        return done("Reset");
      return done(attribute("title"));
    }
    if (tag === "INPUT" && element.type === "file") {
      visitSelf();
      const labels = element.labels || [];
      if (labels.length && !options.labelledBy)
        return nameFromLabels(labels, options);
      return done("Choose File");
    }
    if (tag === "INPUT" && element.type === "image") {
      visitSelf();
      const labels = element.labels || [];
      if (labels.length && !options.labelledBy)
        return nameFromLabels(labels, options);
      if (attribute("alt").trim())
        return done(attribute("alt"));
      if (attribute("title").trim())
        return done(attribute("title"));
      return done("Submit");
    }
    if (!labelledBy && tag === "BUTTON") {
      visitSelf();
      const labels = element.labels || [];
      if (labels.length)
        return nameFromLabels(labels, options);
    }
    if (!labelledBy && tag === "OUTPUT") {
      visitSelf();
      const labels = element.labels || [];
      if (labels.length)
        return nameFromLabels(labels, options);
      return done(attribute("title"));
    }
    if (!labelledBy && ["TEXTAREA", "SELECT", "INPUT", "METER", "PROGRESS"].includes(tag)) {
      visitSelf();
      const labels = element.labels || [];
      if (labels.length)
        return nameFromLabels(labels, options);
      const usePlaceholder = tag === "TEXTAREA"
        || (tag === "INPUT" && ["text", "password", "number", "search", "tel", "email", "url"].includes(element.type));
      const title = attribute("title");
      return done(!usePlaceholder || title ? title : attribute("placeholder"));
    }
    const captionTag = { FIELDSET: "LEGEND", FIGURE: "FIGCAPTION", TABLE: "CAPTION" }[tag];
    if (captionTag && (tag === "TABLE" || !labelledBy)) {
      visitSelf();
      for (let child = element.firstElementChild; child; child = child.nextElementSibling) {
        if (elementSafeTagName(child) === captionTag)
          return textAlternative(child, { ...childOptions, native: reference(child) });
      }
      // A table without a caption or summary goes on to the rules below.
      if (tag !== "TABLE")
        return done(attribute("title"));
      if (attribute("summary"))
        return done(attribute("summary"));
    }
    if (tag === "IMG" || tag === "AREA") {
      visitSelf();
      return done(attribute("alt").trim() ? attribute("alt") : attribute("title"));
    }
    if (tag === "SVG" || element.ownerSVGElement) {
      visitSelf();
      for (let child = element.firstElementChild; child; child = child.nextElementSibling) {
        if (elementSafeTagName(child) === "TITLE" && child.ownerSVGElement)
          return textAlternative(child, { ...childOptions, labelledBy: reference(child) });
      }
    }
    if (element.ownerSVGElement && tag === "A" && attribute("xlink:title").trim()) {
      visitSelf();
      return done(attribute("xlink:title"));
    }
  }

  const summary = tag === "SUMMARY" && role !== "presentation" && role !== "none";
  if (namedByContentRoles.includes(role)
    || (options.target === "descendant" && namedByContentWhenInsideRoles.includes(role))
    || summary || options.labelledBy || options.label || options.native) {
    visitSelf();
    const name = textFromContent(element, childOptions);
    if (options.target === "self" ? name.text.trim() : name.text) {
      name.elements.add(element);
      return name;
    }
  }

  // The tooltip.
  if ((role !== "presentation" && role !== "none") || tag === "IFRAME" || tag === "FRAME") {
    visitSelf();
    if (attribute("title").trim())
      return done(attribute("title"));
  }

  visitSelf();
  return emptyName();
}

function textFromContent(element, options) {
  const texts = [];
  const elements = new Set();
  const visit = (node, skipSlotted) => {
    if (skipSlotted && node.assignedSlot)
      return;
    if (node.nodeType === 1) {
      const display = getElementComputedStyle(node)?.display || "inline";
      const child = textAlternative(node, options);
      for (const contributor of child.elements || [])
        elements.add(contributor);
      texts.push(display !== "inline" || node.nodeName === "BR" ? " " + child.text + " " : child.text);
    } else if (node.nodeType === 3) {
      texts.push(node.textContent || "");
    }
  };
  texts.push(getCSSContent(element, "::before") || "");
  const content = getCSSContent(element);
  if (content !== undefined) {
    texts.push(content);
  } else {
    const assigned = element.nodeName === "SLOT" ? element.assignedNodes() : [];
    if (assigned.length) {
      for (const child of assigned)
        visit(child, false);
    } else {
      for (let child = element.firstChild; child; child = child.nextSibling)
        visit(child, true);
      if (element.shadowRoot) {
        for (let child = element.shadowRoot.firstChild; child; child = child.nextSibling)
          visit(child, true);
      }
      for (const owned of getIdRefs(element, element.getAttribute("aria-owns")))
        visit(owned, true);
    }
  }
  texts.push(getCSSContent(element, "::after") || "");
  return { text: texts.join(""), elements };
}
