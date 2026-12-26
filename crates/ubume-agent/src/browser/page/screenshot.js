// Follows Playwright's screenshotter and its mask overlay (Apache-2.0,
// https://github.com/microsoft/playwright).

// The covers go in a closed shadow root in the top layer, above dialogs, and take no clicks.
function masker() {
  let pane;
  let covers;
  return {
    mask(elements, color) {
      if (!document.documentElement)
        return;
      if (!pane) {
        pane = document.createElement("x-pw-glass");
        pane.setAttribute("popover", "manual");
        Object.assign(pane.style, {
          inset: "0", width: "100%", height: "100%", maxWidth: "none", maxHeight: "none",
          padding: "0", margin: "0", border: "none", overflow: "visible",
          pointerEvents: "none", display: "flex", backgroundColor: "transparent",
        });
        covers = pane.attachShadow({ mode: "closed" });
      }
      if (!document.documentElement.contains(pane) || pane.nextElementSibling)
        document.documentElement.appendChild(pane);
      pane.hidePopover();
      pane.showPopover();
      for (const element of elements) {
        const box = element.getBoundingClientRect();
        const cover = document.createElement("x-pw-highlight");
        Object.assign(cover.style, {
          position: "absolute", display: "block", backgroundColor: color,
          left: box.x + "px", top: box.y + "px", width: box.width + "px", height: box.height + "px",
        });
        covers.appendChild(cover);
      }
    },
    unmask() {
      pane?.remove();
      pane = covers = undefined;
    },
  };
}

// Finishes finite animations, stops endless ones and hides the text caret. Returns what undoes it.
function freeze() {
  const roots = [];
  const collect = (root) => {
    roots.push(root);
    const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT);
    do {
      const node = walker.currentNode;
      if (node instanceof Element && node.shadowRoot)
        collect(node.shadowRoot);
    } while (walker.nextNode());
  };
  collect(document);
  const undo = [];

  const carets = new Map();
  for (const root of roots) {
    root.querySelectorAll("input,textarea,[contenteditable]").forEach((element) => {
      carets.set(element, [element.style.getPropertyValue("caret-color"), element.style.getPropertyPriority("caret-color")]);
      element.style.setProperty("caret-color", "transparent", "important");
    });
  }
  undo.push(() => {
    for (const [element, [value, priority]] of carets)
      element.style.setProperty("caret-color", value, priority);
  });

  const endless = new Set();
  for (const root of roots) {
    const stop = () => {
      for (const animation of root.getAnimations()) {
        if (!animation.effect || animation.playbackRate === 0 || endless.has(animation))
          continue;
        try {
          if (Number.isFinite(animation.effect.getComputedTiming().endTime)) {
            animation.finish();
          } else {
            animation.cancel();
            endless.add(animation);
          }
        } catch {
          // An animation that cannot be finished is left as it is.
        }
      }
    };
    stop();
    root.addEventListener("transitionrun", stop);
    root.addEventListener("animationstart", stop);
    undo.push(() => {
      root.removeEventListener("transitionrun", stop);
      root.removeEventListener("animationstart", stop);
    });
  }
  undo.push(() => {
    for (const animation of endless) {
      try {
        animation.play();
      } catch {
        // Its element may be gone.
      }
    }
  });
  return () => undo.forEach((one) => one());
}
