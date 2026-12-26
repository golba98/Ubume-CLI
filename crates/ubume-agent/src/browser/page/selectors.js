// Follows Playwright's injected script (Apache-2.0, https://github.com/microsoft/playwright).
// Finding elements: by text, by role and name, and by a `css=` selector with its `>>` chains.

function shouldSkipForTextMatching(element) {
  const head = element.ownerDocument.head;
  return element.nodeName === "SCRIPT" || element.nodeName === "NOSCRIPT" || element.nodeName === "STYLE"
    || (head && head.contains(element));
}

// `full` is all the text below a node; `immediate` the runs of its own text nodes.
function elementText(texts, root) {
  let value = texts.get(root);
  if (value !== undefined)
    return value;
  value = { full: "", normalized: "", immediate: [] };
  if (!shouldSkipForTextMatching(root)) {
    if (root instanceof HTMLInputElement && (root.type === "submit" || root.type === "button" || root.type === "reset")) {
      value = { full: root.value, normalized: normalizeWhiteSpace(root.value), immediate: [root.value] };
    } else {
      let own = "";
      for (let child = root.firstChild; child; child = child.nextSibling) {
        if (child.nodeType === 3) {
          value.full += child.nodeValue || "";
          own += child.nodeValue || "";
        } else if (child.nodeType !== 8) {
          if (own)
            value.immediate.push(own);
          own = "";
          if (child.nodeType === 1)
            value.full += elementText(texts, child).full;
        }
      }
      if (own)
        value.immediate.push(own);
      if (root.shadowRoot)
        value.full += elementText(texts, root.shadowRoot).full;
      if (value.full)
        value.normalized = normalizeWhiteSpace(value.full);
    }
  }
  texts.set(root, value);
  return value;
}

// "self" is an element that matches while none of its children does on its own.
function elementMatchesText(texts, element, matcher) {
  if (shouldSkipForTextMatching(element) || !matcher(elementText(texts, element)))
    return "none";
  for (let child = element.firstChild; child; child = child.nextSibling) {
    if (child.nodeType === 1 && matcher(elementText(texts, child)))
      return "selfAndChildren";
  }
  if (element.shadowRoot && matcher(elementText(texts, element.shadowRoot)))
    return "selfAndChildren";
  return "self";
}

function exactTextNode(wanted) {
  return (text) => (!wanted && !text.immediate.length)
    || text.immediate.some((s) => normalizeWhiteSpace(s) === wanted);
}

// The elements `matcher` picks, the deepest ones. `lax` is a substring search, which skips
// the inside of an element that did not match; `whole` also takes an element whose child matches.
function queryText(texts, root, matcher, { shadow = true, lax = false, whole = false } = {}) {
  const result = [];
  let missed = null;
  const consider = (element) => {
    if (lax && missed && missed.contains(element))
      return;
    const found = elementMatchesText(texts, element, matcher);
    if (found === "none")
      missed = element;
    if (found === "self" || (found === "selfAndChildren" && whole))
      result.push(element);
  };
  if (root.nodeType === 1)
    consider(root);
  queryShadowing(root, "*", shadow).forEach(consider);
  return result;
}

// `text=` in a chain: /regex/, "exact", 'exact' or a substring of any case.
function queryTextSelector(texts, root, selector, shadow) {
  if (selector[0] === "/" && selector.lastIndexOf("/") > 0) {
    const slash = selector.lastIndexOf("/");
    const pattern = new RegExp(selector.substring(1, slash), selector.substring(slash + 1));
    return queryText(texts, root, (text) => pattern.test(text.full), { shadow });
  }
  const quote = selector[0];
  if (selector.length > 1 && (quote === '"' || quote === "'") && selector.endsWith(quote)) {
    const wanted = normalizeWhiteSpace(selector.slice(1, -1).replace(/\\([\s\S])/g, "$1"));
    return queryText(texts, root, exactTextNode(wanted), { shadow, whole: true });
  }
  const wanted = normalizeWhiteSpace(selector).toLowerCase();
  return queryText(texts, root, (text) => text.normalized.toLowerCase().includes(wanted), { shadow, lax: true });
}

// As `getByRole(role, { name, exact: true })`.
function queryRole(scope, role, name) {
  // Playwright reads the role as the start of an attribute selector.
  const wantedRole = /^\s*([-_0-9a-zA-Z\u0080-\uffff]+)\s*$/.exec(role.toLowerCase())?.[1];
  if (!wantedRole)
    throw new Error(`Malformed role "${role}"`);
  const wantedName = normalizeWhiteSpace(name);
  const result = [];
  const query = (root) => {
    const shadows = [];
    if (root.shadowRoot)
      shadows.push(root.shadowRoot);
    for (const element of root.querySelectorAll("*")) {
      if (getAriaRole(element) === wantedRole && !isElementHiddenForAria(element)
        && normalizeWhiteSpace(getElementAccessibleName(element).text) === wantedName)
        result.push(element);
      if (element.shadowRoot)
        shadows.push(element.shadowRoot);
    }
    shadows.forEach(query);
  };
  withCaches(() => query(scope));
  return result;
}

// Splits `a >> b >> c`, leaving `>>` inside quotes alone, and names the engine of each part.
function parseChain(selector) {
  const parts = [];
  let index = 0;
  let start = 0;
  let quote;
  const append = () => {
    const part = selector.substring(start, index).trim();
    const equals = part.indexOf("=");
    const prefix = equals === -1 ? "" : part.substring(0, equals).trim();
    if (/^[a-zA-Z_0-9-+:*]+$/.test(prefix))
      parts.push({ name: prefix, body: part.substring(equals + 1) });
    else if (part.length > 1 && (part[0] === '"' || part[0] === "'") && part.endsWith(part[0]))
      parts.push({ name: "text", body: part });
    else if (/^\(*\/\//.test(part) || part.startsWith(".."))
      parts.push({ name: "xpath", body: part });
    else
      parts.push({ name: "css", body: part });
  };
  if (!selector.includes(">>")) {
    index = selector.length;
    append();
    return parts;
  }
  // A quote inside an unquoted `text=` is part of the text.
  const quoteIsText = () => !!selector.substring(start, index).match(/^\s*text\s*=(.*)$/)?.[1];
  while (index < selector.length) {
    const c = selector[index];
    if (c === "\\" && index + 1 < selector.length) {
      index += 2;
    } else if (c === quote) {
      quote = undefined;
      index++;
    } else if (!quote && (c === '"' || c === "'" || c === "`") && !quoteIsText()) {
      quote = c;
      index++;
    } else if (!quote && c === ">" && selector[index + 1] === ">") {
      append();
      index += 2;
      start = index;
    } else {
      index++;
    }
  }
  append();
  return parts;
}

function queryXPath(root, selector) {
  if (selector.startsWith("/") && root.nodeType !== 9)
    selector = "." + selector;
  const result = [];
  const found = (root.ownerDocument || root).evaluate(selector, root, null, XPathResult.ORDERED_NODE_ITERATOR_TYPE);
  for (let node = found.iterateNext(); node; node = found.iterateNext()) {
    if (node.nodeType === 1)
      result.push(node);
  }
  return result;
}

// What each engine name of a chain does; `aria-ref` and `nth` are handled by the caller.
function chainEngine(name, body) {
  if (name === "css" || name === "css:light") {
    const parsed = parseCSS(name === "css" ? body : `:light(${body})`);
    return (root, evaluator) => evaluator.query({ scope: root, pierceShadow: true }, parsed);
  }
  const [engine, light] = name.split(/:(?=light$)/);
  if (engine === "text")
    return (root, evaluator) => queryTextSelector(evaluator.texts, root, body, !light);
  if (engine === "xpath")
    return (root) => queryXPath(root, body);
  if (["id", "data-testid", "data-test-id", "data-test"].includes(engine))
    return (root) => queryShadowing(root, `[${engine}=${JSON.stringify(body)}]`, !light);
  if (name === "visible")
    return (root) => root.nodeType === 1 && isElementVisible(root) === (body === "true") ? [root] : [];
}

// Playwright still runs these, then refuses the query if it found anything.
const deprecatedEngines = ["xpath:light", "text:light", "id:light", "data-testid:light", "data-test-id:light", "data-test:light"];

// `ariaRef` looks an `aria-ref=` part up in the last snapshot.
function queryChain(selector, root, ariaRef) {
  // Every part is parsed before any of them runs, so a broken one never half-works.
  const parts = parseChain(selector);
  const steps = parts.map(({ name, body }) => {
    if (name === "nth") {
      return (roots) => {
        const list = [...roots];
        const index = +body === -1 ? list.length - 1 : +body;
        return new Set(list.slice(index, index + 1));
      };
    }
    const engine = name === "aria-ref" ? () => ariaRef(body) : chainEngine(name, body);
    if (!engine)
      throw new Error(`Unknown engine "${name}" while parsing selector ${selector}`);
    return (roots, evaluator) => {
      const next = new Set();
      for (const one of roots) {
        for (const found of engine(one, evaluator))
          next.add(found);
      }
      return next;
    };
  });
  const evaluator = cssEvaluator();
  const found = [...steps.reduce((roots, step) => step(roots, evaluator), new Set([root]))];
  const deprecated = found.length && parts.find((part) => deprecatedEngines.includes(part.name));
  if (deprecated)
    throw new Error(`"${deprecated.name}" selector is not supported`);
  return found;
}
