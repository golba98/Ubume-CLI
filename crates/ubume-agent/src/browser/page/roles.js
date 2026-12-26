// Follows Playwright's injected script (Apache-2.0, https://github.com/microsoft/playwright).
// Which ARIA role an element has, whether it is hidden from ARIA, and its states.

const landmarkBlockers = "article:not([role]), aside:not([role]), main:not([role]), nav:not([role]), section:not([role]), [role=article], [role=complementary], [role=main], [role=navigation], [role=region]";

// Each global ARIA attribute with the roles that may not use it.
const unnameableRoles = ["caption", "code", "deletion", "emphasis", "generic", "insertion", "paragraph", "presentation", "strong", "subscript", "superscript"];
const globalAriaAttributes = [
  ["aria-atomic"], ["aria-busy"], ["aria-controls"], ["aria-current"], ["aria-describedby"],
  ["aria-details"], ["aria-dropeffect"], ["aria-flowto"], ["aria-grabbed"], ["aria-hidden"],
  ["aria-keyshortcuts"], ["aria-label", unnameableRoles], ["aria-labelledby", unnameableRoles],
  ["aria-live"], ["aria-owns"], ["aria-relevant"], ["aria-roledescription", ["generic"]],
];

const validRoles = [
  "alert", "alertdialog", "application", "article", "banner", "blockquote", "button", "caption",
  "cell", "checkbox", "code", "columnheader", "combobox", "complementary", "contentinfo",
  "definition", "deletion", "dialog", "directory", "document", "emphasis", "feed", "figure",
  "form", "generic", "grid", "gridcell", "group", "heading", "img", "insertion", "link", "list",
  "listbox", "listitem", "log", "main", "mark", "marquee", "math", "meter", "menu", "menubar",
  "menuitem", "menuitemcheckbox", "menuitemradio", "navigation", "none", "note", "option",
  "paragraph", "presentation", "progressbar", "radio", "radiogroup", "region", "row",
  "rowgroup", "rowheader", "scrollbar", "search", "searchbox", "separator", "slider",
  "spinbutton", "status", "strong", "subscript", "superscript", "switch", "tab", "table",
  "tablist", "tabpanel", "term", "textbox", "time", "timer", "toolbar", "tooltip", "tree",
  "treegrid", "treeitem",
];

const inputTypeToRole = {
  button: "button", checkbox: "checkbox", image: "button", number: "spinbutton",
  radio: "radio", range: "slider", reset: "button", submit: "button",
};

function hasExplicitAccessibleName(element) {
  return element.hasAttribute("aria-label") || element.hasAttribute("aria-labelledby");
}

function hasGlobalAriaAttribute(element, forRole) {
  return globalAriaAttributes.some(([name, prohibited]) =>
    !prohibited?.includes(forRole || "") && element.hasAttribute(name));
}

function hasTabIndex(element) {
  return !Number.isNaN(Number(String(element.getAttribute("tabindex"))));
}

function isFocusable(element) {
  if (isNativelyDisabled(element))
    return false;
  const tag = elementSafeTagName(element);
  if (["BUTTON", "DETAILS", "SELECT", "TEXTAREA"].includes(tag))
    return true;
  if ((tag === "A" || tag === "AREA") && element.hasAttribute("href"))
    return true;
  if (tag === "INPUT" && !element.hidden)
    return true;
  return hasTabIndex(element);
}

const isHeaderCell = (element) => !!element && elementSafeTagName(element) === "TH";
const isNonEmptyDataCell = (element) => !!element && elementSafeTagName(element) === "TD"
  && !!(element.textContent?.trim() || element.children.length > 0);

const linkRole = (e) => e.hasAttribute("href") ? "link" : null;
const landmarkRole = (role) => (e) => closestCrossShadow(e, landmarkBlockers) ? null : role;

const implicitRoleByTagName = {
  A: linkRole,
  AREA: linkRole,
  ARTICLE: () => "article",
  ASIDE: () => "complementary",
  BLOCKQUOTE: () => "blockquote",
  BUTTON: () => "button",
  CAPTION: () => "caption",
  CODE: () => "code",
  DATALIST: () => "listbox",
  DD: () => "definition",
  DEL: () => "deletion",
  DETAILS: () => "group",
  DFN: () => "term",
  DIALOG: () => "dialog",
  DT: () => "term",
  EM: () => "emphasis",
  FIELDSET: () => "group",
  FIGURE: () => "figure",
  FOOTER: landmarkRole("contentinfo"),
  FORM: (e) => hasExplicitAccessibleName(e) ? "form" : null,
  H1: () => "heading",
  H2: () => "heading",
  H3: () => "heading",
  H4: () => "heading",
  H5: () => "heading",
  H6: () => "heading",
  HEADER: landmarkRole("banner"),
  HR: () => "separator",
  HTML: () => "document",
  IMG: (e) => e.getAttribute("alt") === "" && !e.getAttribute("title")
    && !hasGlobalAriaAttribute(e) && !hasTabIndex(e) ? "presentation" : "img",
  INPUT: (e) => {
    const type = e.type.toLowerCase();
    if (["email", "search", "tel", "text", "url", ""].includes(type)) {
      const list = getIdRefs(e, e.getAttribute("list"))[0];
      if (list && elementSafeTagName(list) === "DATALIST")
        return "combobox";
      return type === "search" ? "searchbox" : "textbox";
    }
    if (type === "hidden")
      return null;
    if (type === "file")
      return "button";
    return inputTypeToRole[type] || "textbox";
  },
  INS: () => "insertion",
  LI: () => "listitem",
  MAIN: () => "main",
  MARK: () => "mark",
  MATH: () => "math",
  MENU: () => "list",
  METER: () => "meter",
  NAV: () => "navigation",
  OL: () => "list",
  OPTGROUP: () => "group",
  OPTION: () => "option",
  OUTPUT: () => "status",
  P: () => "paragraph",
  PROGRESS: () => "progressbar",
  SEARCH: () => "search",
  SECTION: (e) => hasExplicitAccessibleName(e) ? "region" : null,
  SELECT: (e) => e.hasAttribute("multiple") || e.size > 1 ? "listbox" : "combobox",
  STRONG: () => "strong",
  SUB: () => "subscript",
  SUP: () => "superscript",
  SVG: () => "img",
  TABLE: () => "table",
  TBODY: () => "rowgroup",
  TD: (e) => {
    const table = closestCrossShadow(e, "table");
    const role = table ? getExplicitAriaRole(table) : "";
    return role === "grid" || role === "treegrid" ? "gridcell" : "cell";
  },
  TEXTAREA: () => "textbox",
  TFOOT: () => "rowgroup",
  TH: (e) => {
    const scope = e.getAttribute("scope");
    if (scope === "col" || scope === "colgroup")
      return "columnheader";
    if (scope === "row" || scope === "rowgroup")
      return "rowheader";
    const next = e.nextElementSibling;
    const previous = e.previousElementSibling;
    const row = !!e.parentElement && elementSafeTagName(e.parentElement) === "TR" ? e.parentElement : undefined;
    if (!next && !previous) {
      if (row) {
        const table = closestCrossShadow(row, "table");
        if (table && table.rows.length <= 1)
          return null;
      }
      return "columnheader";
    }
    if (isHeaderCell(next) && isHeaderCell(previous))
      return "columnheader";
    if (isNonEmptyDataCell(next) || isNonEmptyDataCell(previous))
      return "rowheader";
    return "columnheader";
  },
  THEAD: () => "rowgroup",
  TIME: () => "time",
  TR: () => "row",
  UL: () => "list",
};

// A child of a list or table with role="presentation" loses its role too.
const presentationInheritanceParents = {
  DD: ["DL", "DIV"], DIV: ["DL"], DT: ["DL", "DIV"], LI: ["OL", "UL"], TBODY: ["TABLE"],
  TD: ["TR"], TFOOT: ["TABLE"], TH: ["TR"], THEAD: ["TABLE"],
  TR: ["THEAD", "TBODY", "TFOOT", "TABLE"],
};

function getImplicitAriaRole(element) {
  const implicitRole = implicitRoleByTagName[elementSafeTagName(element)]?.(element) || "";
  if (!implicitRole)
    return null;
  let ancestor = element;
  while (ancestor) {
    const parent = parentElementOrShadowHost(ancestor);
    const parents = presentationInheritanceParents[elementSafeTagName(ancestor)];
    if (!parents || !parent || !parents.includes(elementSafeTagName(parent)))
      break;
    const parentRole = getExplicitAriaRole(parent);
    if ((parentRole === "none" || parentRole === "presentation") && !hasPresentationConflictResolution(parent, parentRole))
      return parentRole;
    ancestor = parent;
  }
  return implicitRole;
}

function getExplicitAriaRole(element) {
  const roles = (element.getAttribute("role") || "").split(" ").map((role) => role.trim());
  return roles.find((role) => validRoles.includes(role)) || null;
}

function hasPresentationConflictResolution(element, role) {
  return hasGlobalAriaAttribute(element, role) || isFocusable(element);
}

function getAriaRole(element) {
  return memo("role", element, () => {
    const explicitRole = getExplicitAriaRole(element);
    if (!explicitRole)
      return getImplicitAriaRole(element);
    if (explicitRole === "none" || explicitRole === "presentation") {
      const implicitRole = getImplicitAriaRole(element);
      if (hasPresentationConflictResolution(element, implicitRole))
        return implicitRole;
    }
    return explicitRole;
  });
}

function isElementIgnoredForAria(element) {
  return ["STYLE", "SCRIPT", "NOSCRIPT", "TEMPLATE"].includes(elementSafeTagName(element));
}

function isElementHiddenForAria(element) {
  if (isElementIgnoredForAria(element))
    return true;
  const style = getElementComputedStyle(element);
  const isSlot = element.nodeName === "SLOT";
  if (style?.display === "contents" && !isSlot) {
    for (let child = element.firstChild; child; child = child.nextSibling) {
      if (child.nodeType === 1 && !isElementHiddenForAria(child))
        return false;
      if (child.nodeType === 3 && isVisibleTextNode(child))
        return false;
    }
    return true;
  }
  const isOptionInsideSelect = element.nodeName === "OPTION" && !!element.closest("select");
  if (!isOptionInsideSelect && !isSlot && !isElementStyleVisibilityVisible(element, style))
    return true;
  return belongsToDisplayNoneOrAriaHiddenOrNonSlotted(element);
}

function belongsToDisplayNoneOrAriaHiddenOrNonSlotted(element) {
  return memo("hidden", element, () => {
    if (element.parentElement && element.parentElement.shadowRoot && !element.assignedSlot)
      return true;
    const style = getElementComputedStyle(element);
    if (!style || style.display === "none" || element.getAttribute("aria-hidden")?.toLowerCase() === "true")
      return true;
    const parent = parentElementOrShadowHost(element);
    return parent ? belongsToDisplayNoneOrAriaHiddenOrNonSlotted(parent) : false;
  });
}

function getIdRefs(element, ref) {
  if (!ref)
    return [];
  const root = enclosingShadowRootOrDocument(element);
  if (!root)
    return [];
  try {
    const result = [];
    for (const id of ref.split(" ").filter((id) => !!id)) {
      const found = root.querySelector("#" + CSS.escape(id));
      if (found && !result.includes(found))
        result.push(found);
    }
    return result;
  } catch {
    return [];
  }
}

const selectedRoles = ["gridcell", "option", "row", "tab", "rowheader", "columnheader", "treeitem"];
const checkedRoles = ["checkbox", "menuitemcheckbox", "option", "radio", "switch", "menuitemradio", "treeitem"];
const readonlyRoles = ["checkbox", "combobox", "grid", "gridcell", "listbox", "radiogroup", "slider", "spinbutton", "textbox", "columnheader", "rowheader", "searchbox", "switch", "treegrid"];
const pressedRoles = ["button"];
const expandedRoles = ["application", "button", "checkbox", "combobox", "gridcell", "link", "listbox", "menuitem", "row", "rowheader", "tab", "treeitem", "columnheader", "menuitemcheckbox", "menuitemradio", "switch"];
const levelRoles = ["heading", "listitem", "row", "treeitem"];
const invalidRoles = ["application", "checkbox", "columnheader", "combobox", "gridcell", "listbox", "radiogroup", "rowheader", "searchbox", "slider", "spinbutton", "switch", "textbox", "tree"];
const disabledRoles = ["application", "button", "composite", "gridcell", "group", "input", "link", "menuitem", "scrollbar", "separator", "tab", "checkbox", "columnheader", "combobox", "grid", "listbox", "menu", "menubar", "menuitemcheckbox", "menuitemradio", "option", "radio", "radiogroup", "row", "rowheader", "searchbox", "select", "slider", "spinbutton", "switch", "tablist", "textbox", "toolbar", "tree", "treegrid", "treeitem"];

function getAriaSelected(element) {
  if (elementSafeTagName(element) === "OPTION")
    return element.selected;
  if (selectedRoles.includes(getAriaRole(element) || ""))
    return element.getAttribute("aria-selected")?.toLowerCase() === "true";
  return false;
}

// "error" means the element has no checked state at all.
function getChecked(element, allowMixed) {
  const tag = elementSafeTagName(element);
  if (allowMixed && tag === "INPUT" && element.indeterminate)
    return "mixed";
  if (tag === "INPUT" && ["checkbox", "radio"].includes(element.type))
    return element.checked;
  if (checkedRoles.includes(getAriaRole(element) || "")) {
    const checked = element.getAttribute("aria-checked");
    if (checked === "true")
      return true;
    if (allowMixed && checked === "mixed")
      return "mixed";
    return false;
  }
  return "error";
}

function getReadonly(element) {
  if (["INPUT", "TEXTAREA", "SELECT"].includes(elementSafeTagName(element)))
    return element.hasAttribute("readonly");
  if (readonlyRoles.includes(getAriaRole(element) || ""))
    return element.getAttribute("aria-readonly") === "true";
  if (element.isContentEditable)
    return false;
  return "error";
}

function getAriaPressed(element) {
  if (pressedRoles.includes(getAriaRole(element) || "")) {
    const pressed = element.getAttribute("aria-pressed");
    if (pressed === "true")
      return true;
    if (pressed === "mixed")
      return "mixed";
  }
  return false;
}

function getAriaExpanded(element) {
  if (elementSafeTagName(element) === "DETAILS")
    return element.open;
  if (expandedRoles.includes(getAriaRole(element) || "")) {
    const expanded = element.getAttribute("aria-expanded");
    return expanded === null ? undefined : expanded === "true";
  }
}

function getAriaLevel(element) {
  const native = { H1: 1, H2: 2, H3: 3, H4: 4, H5: 5, H6: 6 }[elementSafeTagName(element)];
  if (native)
    return native;
  if (levelRoles.includes(getAriaRole(element) || "")) {
    const value = Number(element.getAttribute("aria-level") ?? NaN);
    if (Number.isInteger(value) && value >= 1)
      return value;
  }
  return 0;
}

function getAriaInvalid(element) {
  const invalid = element.getAttribute("aria-invalid");
  if (!invalid || invalid.trim() === "" || invalid.toLocaleLowerCase() === "false")
    return "false";
  if (invalid === "true" || invalid === "grammar" || invalid === "spelling")
    return invalid;
  return "true";
}

function getAriaDisabled(element) {
  return isNativelyDisabled(element)
    || (disabledRoles.includes(getAriaRole(element) || "") && hasAriaDisabledInChain(element));
}

function isNativelyDisabled(element) {
  const tag = elementSafeTagName(element);
  if (!["BUTTON", "INPUT", "SELECT", "TEXTAREA", "OPTION", "OPTGROUP"].includes(tag))
    return false;
  if (element.hasAttribute("disabled"))
    return true;
  if (tag === "OPTION" && element.closest("OPTGROUP[DISABLED]"))
    return true;
  const fieldset = element.closest("FIELDSET[DISABLED]");
  if (!fieldset)
    return false;
  const legend = fieldset.querySelector(":scope > LEGEND");
  return !legend || !legend.contains(element);
}

function hasAriaDisabledInChain(element) {
  return memo("ariaDisabled", element, () => {
    const attribute = (element.getAttribute("aria-disabled") || "").toLowerCase();
    if (attribute === "true" || attribute === "false")
      return attribute === "true";
    const parent = parentElementOrShadowHost(element);
    return parent ? hasAriaDisabledInChain(parent) : false;
  });
}
