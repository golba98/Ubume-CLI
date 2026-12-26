// Follows Playwright's injected script (Apache-2.0, https://github.com/microsoft/playwright).
// The CSS engine. Plain compounds go to the browser; combinators and selector lists are matched
// here, so that they reach through open shadow roots. The pseudo-classes Playwright adds are
// matched here too.

const customCSSNames = new Set(["not", "is", "where", "has", "scope", "light", "visible", "text", "text-matches", "text-is", "has-text", "above", "below", "right-of", "left-of", "near", "nth-match"]);
const unsupportedCSSTokens = new Set(["at", "badstring", "url", "percentage", "cdo", "||", ";", "{", "}"]);

// A list of complex selectors, each `[{ css, functions, combinator }, ...]`.
function parseCSS(source) {
  const tokens = tokenizeCSS(source);
  const take = () => cssSource(tokens[at++]);
  const isStar = () => type() === "delim" && tokens[at].value === "*";
  let at = 0;
  const fail = () => {
    throw new Error(`Unexpected token in css selector "${source}"`);
  };
  if (tokens.some((token) => unsupportedCSSTokens.has(token.type)))
    fail();
  const type = () => tokens[at]?.type;
  const isCombinator = () => type() === "delim" && [">", "+", "~"].includes(tokens[at].value);
  const isClauseEnd = () => [undefined, ",", ")", "ws"].includes(type()) || isCombinator();
  const skipSpace = () => {
    while (type() === "ws")
      at++;
  };

  const list = () => {
    const result = [argument()];
    for (skipSpace(); type() === ","; skipSpace()) {
      at++;
      result.push(argument());
    }
    return result;
  };

  const argument = () => {
    skipSpace();
    if (type() === "number" || type() === "string")
      return tokens[at++].value;
    return complex();
  };

  const complex = () => {
    skipSpace();
    // `:has(> a)` is relative to the element itself.
    const parts = [isCombinator() ? { functions: [{ name: "scope", args: [] }] } : compound()];
    for (;;) {
      skipSpace();
      if (isCombinator()) {
        parts[parts.length - 1].combinator = tokens[at++].value;
        skipSpace();
      } else if (isClauseEnd()) {
        return parts;
      }
      parts.push(compound());
    }
  };

  const compound = () => {
    let css = "";
    const functions = [];
    while (!isClauseEnd()) {
      const token = tokens[at];
      if (token.type === "ident" || token.type === "hash" || isStar()) {
        css += take();
      } else if (type() === "delim" && token.value === ".") {
        at++;
        if (type() !== "ident")
          fail();
        css += "." + take();
      } else if (token.type === ":") {
        at++;
        const name = tokens[at]?.value;
        if (type() === "ident") {
          if (customCSSNames.has(name.toLowerCase()))
            functions.push({ name: name.toLowerCase(), args: [] });
          else
            css += ":" + cssSource(tokens[at]);
          at++;
        } else if (type() === "function") {
          at++;
          if (customCSSNames.has(name.toLowerCase()))
            functions.push({ name: name.toLowerCase(), args: list() });
          else
            css += `:${name.toLowerCase()}(${builtinArguments()})`;
          skipSpace();
          if (type() !== ")")
            fail();
          at++;
        } else {
          fail();
        }
      } else if (token.type === "[") {
        while (type() !== undefined && type() !== "]")
          css += take();
        if (type() !== "]")
          fail();
        css += take();
      } else {
        fail();
      }
    }
    if (!css && !functions.length)
      fail();
    return { css: css || undefined, functions };
  };

  const builtinArguments = () => {
    let text = "";
    for (let open = 1; at < tokens.length; at++) {
      if (type() === "(" || type() === "function")
        open++;
      if (type() === ")" && !--open)
        break;
      text += cssSource(tokens[at]);
    }
    return text;
  };

  const result = list();
  if (at < tokens.length || result.some((one) => !Array.isArray(one)))
    fail();
  return result;
}

function parentInContext(element, context) {
  if (element === context.scope)
    return;
  return context.pierceShadow ? parentElementOrShadowHost(element) : element.parentElement || undefined;
}

function siblingInContext(element, context) {
  return element === context.scope ? undefined : element.previousElementSibling || undefined;
}

function sortInDOMOrder(elements) {
  const entries = new Map();
  const roots = [];
  const append = (element) => {
    let entry = entries.get(element);
    if (entry)
      return entry;
    const parent = parentElementOrShadowHost(element);
    if (parent)
      append(parent).children.push(element);
    else
      roots.push(element);
    entry = { children: [], taken: false };
    entries.set(element, entry);
    return entry;
  };
  for (const element of elements)
    append(element).taken = true;
  const result = [];
  const visit = (element) => {
    const entry = entries.get(element);
    if (entry.taken)
      result.push(element);
    if (entry.children.length > 1) {
      const wanted = new Set(entry.children);
      entry.children = [];
      for (const first of [element.firstElementChild, element.shadowRoot?.firstElementChild]) {
        for (let child = first; child && entry.children.length < wanted.size; child = child.nextElementSibling) {
          if (wanted.has(child))
            entry.children.push(child);
        }
      }
    }
    entry.children.forEach(visit);
  };
  roots.forEach(visit);
  return result;
}

function queryShadowing(scope, css, pierceShadow) {
  let result = [];
  const query = (root) => {
    result = result.concat([...root.querySelectorAll(css)]);
    if (!pierceShadow)
      return;
    if (root.shadowRoot)
      query(root.shadowRoot);
    for (const element of root.querySelectorAll("*")) {
      if (element.shadowRoot)
        query(element.shadowRoot);
    }
  };
  query(scope);
  return result;
}

const layoutNames = ["left-of", "right-of", "above", "below", "near"];

// How far `a` is from `b` in the named direction, or undefined when it is not in it.
function layoutDistance(name, a, b, maxDistance) {
  if (name === "near") {
    const gaps = [a.left - b.right, b.left - a.right, b.top - a.bottom, a.top - b.bottom];
    const score = gaps.reduce((sum, gap) => gap >= 0 ? sum + gap : sum, 0);
    return score > (maxDistance === undefined ? 50 : maxDistance) ? undefined : score;
  }
  const distance = { "right-of": a.left - b.right, "left-of": b.left - a.right, above: b.top - a.bottom, below: a.top - b.bottom }[name];
  if (distance < 0 || (maxDistance !== undefined && distance > maxDistance))
    return;
  return name === "right-of" || name === "left-of"
    ? distance + Math.max(b.bottom - a.bottom, 0) + Math.max(a.top - b.top, 0)
    : distance + Math.max(a.left - b.left, 0) + Math.max(b.right - a.right, 0);
}

// One evaluator serves one query: it remembers element texts, the layout scores and, as
// Playwright does, every answer, so that a long chain or a layout selector stays fast.
function cssEvaluator() {
  const texts = new Map();
  let scores;
  const caches = { matches: new Map(), query: new Map(), compound: new Map(), ancestors: new Map(), engineMatches: new Map(), engineQuery: new Map(), css: new Map() };
  const cached = (cache, main, rest, compute) => {
    let entries = cache.get(main);
    if (!entries)
      cache.set(main, entries = []);
    let entry = entries.find((one) => rest.every((value, i) => one.rest[i] === value));
    if (!entry)
      entries.push(entry = { rest, result: compute() });
    return entry.result;
  };
  const within = (context) => [context.scope, context.pierceShadow, context.originalScope];

  const stringArgument = (name, args) => {
    if (args.length !== 1 || typeof args[0] !== "string")
      throw new Error(`"${name}" engine expects a single string`);
    return args[0];
  };
  const requireArguments = (name, args) => {
    if (!args.length)
      throw new Error(`"${name}" engine expects non-empty selector list`);
  };
  const noArguments = (name, args) => {
    if (args.length)
      throw new Error(`"${name}" engine expects no arguments`);
  };

  // A selector is one complex selector (an array of compounds) or a list of those.
  const isList = (selector) => !("functions" in (selector?.[0] ?? {}));
  const check = (selector) => {
    if (!Array.isArray(selector) || !selector.length)
      throw new Error(`Malformed selector "${selector}"`);
    return selector;
  };
  const withScopeExpanded = (selector, context) => {
    if (!selector.some((part) => part.functions.some((f) => f.name === "scope")) || context.scope.nodeType !== 1)
      return context;
    const scope = parentElementOrShadowHost(context.scope);
    return scope ? { ...context, scope, originalScope: context.originalScope || context.scope } : context;
  };

  const matches = (element, selector, context) => {
    check(selector);
    return cached(caches.matches, element, [selector, ...within(context)], () => {
      if (isList(selector))
        return matchesEngine("is", element, selector, context);
      const inside = withScopeExpanded(selector, context);
      return matchesCompound(element, selector[selector.length - 1], inside)
        && matchesAncestors(element, selector, selector.length - 2, inside);
    });
  };

  const query = (context, selector) => {
    check(selector);
    return cached(caches.query, selector, within(context), () => isList(selector)
      ? queryEngine("is", context, selector)
      : queryComplex(withScopeExpanded(selector, context), selector));
  };

  const queryComplex = (context, selector) => {
    const outer = scores;
    scores = new Map();
    const elements = queryCompound(context, selector[selector.length - 1])
      .filter((element) => matchesAncestors(element, selector, selector.length - 2, context));
    if (scores.size) {
      // Elements found by a layout selector come nearest first.
      elements.sort((a, b) => {
        const left = scores.get(a);
        const right = scores.get(b);
        if (left === right)
          return 0;
        if (left === undefined)
          return 1;
        return right === undefined ? -1 : left - right;
      });
    }
    scores = outer;
    return elements;
  };

  const matchesCompound = (element, compound, context) =>
    cached(caches.compound, element, [compound, ...within(context)], () => element !== context.scope
      && (!compound.css || element.matches(compound.css))
      && compound.functions.every((f) => matchesEngine(f.name, element, f.args, context)));

  const queryCss = (context, css) =>
    cached(caches.css, css, within(context), () => queryShadowing(context.scope, css, context.pierceShadow));

  const queryCompound = (context, compound) => {
    const functions = compound.functions;
    if (!functions.length)
      return queryCss(context, compound.css || "*");
    const css = compound.css === "*" ? undefined : compound.css;
    let elements;
    let first = -1;
    if (css !== undefined) {
      elements = queryCss(context, css);
    } else {
      first = Math.max(0, functions.findIndex((f) => engines[f.name].query));
      elements = queryEngine(functions[first].name, context, functions[first].args);
    }
    for (const matchable of [true, false]) {
      functions.forEach((f, i) => {
        if (i !== first && !!engines[f.name].matches === matchable)
          elements = elements.filter((e) => matchesEngine(f.name, e, f.args, context));
      });
    }
    return elements;
  };

  const matchesAncestors = (element, selector, index, context) => index < 0
    || cached(caches.ancestors, element, [selector, index, ...within(context)], () => matchesStep(element, selector, index, context));

  const matchesStep = (element, selector, index, context) => {
    const compound = selector[index];
    const combinator = compound.combinator || "";
    const step = combinator === "+" || combinator === "~" ? siblingInContext : parentInContext;
    let other = step(element, context);
    if (combinator === ">" || combinator === "+") {
      return !!other && matchesCompound(other, compound, context)
        && matchesAncestors(other, selector, index - 1, context);
    }
    for (; other; other = step(other, context)) {
      if (matchesCompound(other, compound, context)) {
        if (matchesAncestors(other, selector, index - 1, context))
          return true;
        // A further candidate cannot do better when the next step is of the same kind.
        if (index > 0 && (selector[index - 1].combinator || "") === combinator)
          break;
      }
    }
    return false;
  };

  // `:is` and `:where` are one engine and share their answers.
  const matchesEngine = (name, element, args, context) => engines[name].matches
    ? cached(caches.engineMatches, element, [engines[name], ...within(context), ...args], () => engines[name].matches(element, args, context))
    : queryEngine(name, context, args).includes(element);

  const queryEngine = (name, context, args) => engines[name].query
    ? cached(caches.engineQuery, engines[name], [...within(context), ...args], () => engines[name].query(context, args))
    : queryCss(context, "*").filter((e) => matchesEngine(name, e, args, context));

  const isEngine = {
    matches(element, args, context) {
      requireArguments("is", args);
      return args.some((selector) => matches(element, selector, context));
    },
    query(context, args) {
      requireArguments("is", args);
      const elements = args.flatMap((selector) => query(context, selector));
      return args.length === 1 ? elements : sortInDOMOrder(elements);
    },
  };

  const textContains = (name, args) => {
    const wanted = normalizeWhiteSpace(stringArgument(name, args)).toLowerCase();
    return (text) => text.normalized.toLowerCase().includes(wanted);
  };

  const engines = {
    is: isEngine,
    where: isEngine,
    not: {
      matches(element, args, context) {
        requireArguments("not", args);
        return !matches(element, args, context);
      },
    },
    has: {
      matches(element, args, context) {
        requireArguments("has", args);
        return query({ ...context, scope: element }, args).length > 0;
      },
    },
    scope: {
      matches(element, args, context) {
        noArguments("scope", args);
        const scope = context.originalScope || context.scope;
        return element === (scope.nodeType === 9 ? scope.documentElement : scope);
      },
      query(context, args) {
        noArguments("scope", args);
        const scope = context.originalScope || context.scope;
        const element = scope.nodeType === 9 ? scope.documentElement : scope;
        return element?.nodeType === 1 ? [element] : [];
      },
    },
    light: {
      matches: (element, args, context) => matches(element, args, { ...context, pierceShadow: false }),
      query: (context, args) => query({ ...context, pierceShadow: false }, args),
    },
    visible: {
      matches(element, args) {
        noArguments("visible", args);
        return isElementVisible(element);
      },
    },
    text: {
      matches: (element, args) => elementMatchesText(texts, element, textContains("text", args)) === "self",
    },
    "text-is": {
      matches(element, args) {
        const wanted = normalizeWhiteSpace(stringArgument("text-is", args));
        return elementMatchesText(texts, element, exactTextNode(wanted)) !== "none";
      },
    },
    "text-matches": {
      matches(element, args) {
        if (!args.length || args.length > 2 || args.some((arg) => typeof arg !== "string"))
          throw new Error(`"text-matches" engine expects a regexp body and optional regexp flags`);
        const pattern = new RegExp(args[0], args[1]);
        return elementMatchesText(texts, element, (text) => pattern.test(text.full)) === "self";
      },
    },
    "has-text": {
      matches(element, args) {
        const contains = textContains("has-text", args);
        return !shouldSkipForTextMatching(element) && contains(elementText(texts, element));
      },
    },
    "nth-match": {
      query(context, args) {
        const index = args[args.length - 1];
        if (args.length < 2 || typeof index !== "number" || index < 1)
          throw new Error(`"nth-match" engine expects a selector list and a one-based index`);
        const elements = isEngine.query(context, args.slice(0, -1));
        return index <= elements.length ? [elements[index - 1]] : [];
      },
    },
  };

  for (const name of layoutNames) {
    engines[name] = {
      matches(element, args, context) {
        const maxDistance = typeof args[args.length - 1] === "number" ? args[args.length - 1] : undefined;
        const selectors = maxDistance === undefined ? args : args.slice(0, -1);
        if (!selectors.length)
          throw new Error(`"${name}" engine expects a selector list and optional maximum distance in pixels`);
        const box = element.getBoundingClientRect();
        let best;
        for (const other of query(context, selectors)) {
          if (other === element)
            continue;
          const distance = layoutDistance(name, box, other.getBoundingClientRect(), maxDistance);
          if (distance !== undefined && (best === undefined || distance < best))
            best = distance;
        }
        if (best === undefined)
          return false;
        scores?.set(element, best);
        return true;
      },
    };
  }

  return { query, texts };
}
