// The object the engine keeps for one frame. Methods, arguments and results are those of
// Playwright's InjectedScript.

const prefix = options.frame ? "f" + options.frame : "";
const nextFrame = window.requestAnimationFrame.bind(window);
const interceptor = hitTargetWatcher();
const cover = masker();
let snapshotInfo = new Map();
let thaw;

const elementByRef = (ref) => {
  const element = snapshotInfo.get(ref)?.element;
  return element?.isConnected ? [element] : [];
};

return {
  query(selector, root = document) {
    if (selector.css !== undefined)
      return queryChain("css=" + selector.css, root, elementByRef);
    if (selector.role !== undefined)
      return queryRole(root, selector.role, selector.name);
    if (selector.text !== undefined) {
      const wanted = normalizeWhiteSpace(selector.text);
      return queryText(new Map(), root, (text) => text.normalized === wanted);
    }
    if (selector.ariaRef !== undefined)
      return elementByRef(selector.ariaRef);
    throw new Error("Unknown selector");
  },

  // Only the "ai" mode exists here.
  ariaSnapshotJSON(node, { depth } = {}) {
    if (node.nodeType !== 1)
      throw new Error("Can only capture aria snapshot of Element nodes.");
    const snapshot = generateAriaTree(node, prefix, depth);
    const { json, iframeDepths } = renderAriaTree(snapshot, depth);
    snapshotInfo = snapshot.info;
    return { json, iframeRefs: snapshot.iframeRefs, iframeDepths };
  },

  async checkElementStates(node, states) {
    if (states.includes("stable")) {
      const stable = await isStable(node, nextFrame);
      if (stable === false)
        return { missingState: "stable" };
      if (stable === "error:notconnected")
        return "error:notconnected";
    }
    for (const state of states) {
      if (state === "stable")
        continue;
      const result = elementState(node, state);
      if (result.received === "error:notconnected")
        return "error:notconnected";
      if (!result.matches)
        return { missingState: state };
    }
  },

  elementState,
  expectHitTarget,
  setupHitTargetInterceptor: interceptor,
  describeIFrameStyle,
  fill,
  selectOptions,
  selectText,
  focusNode,
  previewNode,

  maskElements(elements, color = "#F0F") {
    cover.mask(elements, color);
  },

  unmask() {
    cover.unmask();
  },

  freezeAnimations() {
    thaw?.();
    thaw = freeze();
  },

  thawAnimations() {
    thaw?.();
    thaw = undefined;
  },
};
