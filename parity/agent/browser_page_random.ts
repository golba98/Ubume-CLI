// Seeded random small pages for `browser_page.ts`: elements, roles, ARIA states, references
// between ids (also missing, repeated and circular ones), hidden content, shadow roots, slots
// and CSS generated content, mixed without regard to whether the result makes sense.
import { int, pick, rng } from "../lib.ts";

const tags = ["div", "div", "div", "span", "span", "p", "a", "button", "input", "label", "select", "option", "textarea", "ul", "ol", "li", "table", "tr", "td", "th", "caption", "h1", "h3", "nav", "main", "section", "article", "aside", "header", "footer", "form", "fieldset", "legend", "figure", "figcaption", "img", "details", "summary", "dialog", "b", "em", "code", "output", "progress", "meter", "dl", "dt", "dd", "svg", "title", "optgroup", "hr", "br", "search"];
const voids = new Set(["input", "img", "hr", "br"]);
const roles = ["button", "link", "checkbox", "radio", "switch", "textbox", "combobox", "listbox", "option", "menu", "menuitem", "tab", "tabpanel", "tree", "treeitem", "grid", "gridcell", "row", "cell", "columnheader", "rowheader", "heading", "list", "listitem", "group", "region", "dialog", "status", "alert", "img", "none", "presentation", "generic", "slider", "spinbutton", "progressbar", "table", "navigation", "form", "bogus", "bogus button"];
const inputTypes = ["text", "password", "email", "number", "search", "checkbox", "radio", "range", "button", "submit", "reset", "file", "image", "hidden", "date", "color"];
const words = ["Save", "Delete", "Name", "one", "two", "Ünï", "日本", "a  b", "x", "✓", "😀", "zero\u200bwidth", "non\u00a0break", "  ", "Item 1", "\"q\"", "back\\slash"];
const styles = ["display:none", "visibility:hidden", "display:contents", "opacity:0", "cursor:pointer", "cursor:pointer", "pointer-events:none", "content-visibility:hidden", "width:0;height:0;overflow:hidden", "display:block", "display:inline-block", "visibility:visible", "position:absolute;left:-999px"];

export function randomPage(seed: number): string {
  const random = rng(seed);
  const chance = (share: number) => random() < share;
  const id = () => `i${int(random, 0, 7)}`;
  const word = () => pick(random, words);
  const quote = (value: string) => `"${value.replaceAll("&", "&amp;").replaceAll('"', "&quot;")}"`;
  let budget = int(random, 8, 28);

  function attributes(tag: string): string {
    const list: string[] = [];
    const add = (share: number, name: string, value: () => string) => {
      if (chance(share) && !list.some((a) => a.startsWith(`${name}=`))) list.push(`${name}=${quote(value())}`);
    };
    add(0.35, "id", id);
    add(0.22, "role", () => pick(random, roles));
    add(0.1, "aria-label", word);
    add(0.1, "aria-labelledby", () => (chance(0.5) ? id() : `${id()} ${id()}`));
    add(0.06, "aria-owns", id);
    add(0.08, "title", word);
    add(0.06, "aria-hidden", () => pick(random, ["true", "false", "TRUE", ""]));
    add(0.06, "aria-disabled", () => pick(random, ["true", "false"]));
    add(0.05, "aria-checked", () => pick(random, ["true", "false", "mixed"]));
    add(0.04, "aria-selected", () => pick(random, ["true", "false"]));
    add(0.04, "aria-expanded", () => pick(random, ["true", "false"]));
    add(0.04, "aria-pressed", () => pick(random, ["true", "false", "mixed"]));
    add(0.04, "aria-level", () => pick(random, ["1", "3", "0", "x"]));
    add(0.03, "aria-invalid", () => pick(random, ["true", "false", "spelling", "yes"]));
    add(0.03, "aria-valuenow", () => "5");
    add(0.02, "aria-valuetext", word);
    add(0.02, "aria-readonly", () => "true");
    add(0.18, "style", () => pick(random, styles));
    add(0.12, "class", () => pick(random, ["before", "after", "alt", "attr"]));
    add(0.08, "tabindex", () => pick(random, ["0", "-1", "x"]));
    add(0.05, "contenteditable", () => pick(random, ["true", "false", "plaintext-only"]));
    add(0.03, "slot", () => pick(random, ["s", "t"]));
    if (chance(0.04)) list.push("hidden");
    if (chance(0.06)) list.push("disabled");
    if (tag === "input") {
      add(0.8, "type", () => pick(random, inputTypes));
      add(0.4, "value", word);
      add(0.2, "placeholder", word);
      add(0.1, "list", id);
      add(0.1, "alt", word);
      if (chance(0.15)) list.push("checked");
      if (chance(0.05)) list.push("readonly");
    }
    if (tag === "label") add(0.6, "for", id);
    if (tag === "a") add(0.7, "href", () => pick(random, ["/a", "#", "data:text/plain,hi", ""]));
    if (tag === "img") add(0.6, "alt", () => (chance(0.3) ? "" : word()));
    if (tag === "th") add(0.3, "scope", () => pick(random, ["row", "col"]));
    if (tag === "select" && chance(0.3)) list.push("multiple");
    if (tag === "option" && chance(0.3)) list.push("selected");
    if ((tag === "details" || tag === "dialog") && chance(0.5)) list.push("open");
    if (tag === "div" && chance(0.1)) list.push("data-x=" + quote(word()));
    return list.map((a) => ` ${a}`).join("");
  }

  function node(depth: number): string {
    budget -= 1;
    if (chance(0.22)) return word();
    const tag = pick(random, tags);
    const open = `<${tag}${attributes(tag)}>`;
    if (voids.has(tag)) return open;
    let inside = "";
    if ((tag === "div" || tag === "span") && chance(0.07)) {
      inside += `<template shadowrootmode="open"><button><slot name="s">${word()}</slot></button>${children(depth + 1)}${chance(0.5) ? "<slot></slot>" : ""}</template>`;
    }
    inside += children(depth + 1);
    return `${open}${inside}</${tag}>`;
  }

  function children(depth: number): string {
    let out = "";
    for (let left = depth > 4 ? int(random, 0, 1) : int(random, 0, 4); left > 0 && budget > 0; left -= 1) {
      out += node(depth) + (chance(0.3) ? " " : "");
    }
    return out;
  }

  let body = "";
  while (budget > 0) body += node(0) + "\n";
  return `<!doctype html>\n<meta charset="utf-8">\n<style>.before::before{content:"pre "}.after::after{content:" post";display:block}.alt::before{content:url(data:,) / "alt"}.attr::after{content:attr(data-x)}</style>\n<body>${body}`;
}
