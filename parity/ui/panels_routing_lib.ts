/**
 * Helpers shared by the routing panels' parity scripts (the model and provider pickers, the
 * sign-in, permission and setup panels), on top of `panel_lib.ts` and `panels_generic_lib.ts`.
 *
 * The pickers also read `AppLayoutBudgetContext`, which `panelContexts` does not capture:
 * `shellContexts` adds it, read from the same AppShell render the reference's app uses.
 */
import { dirname } from "node:path";
import { h, ink, layoutModule, panelContexts, type PanelContexts, React, withContexts } from "./panel_lib.ts";
import { oracle } from "../lib.ts";

// biome-ignore lint/suspicious/noExplicitAny: reference modules are untyped here.
type Any = any;

const themeModule: Any = await import(oracle("src/ui/theme.tsx"));
const appShellModule: Any = await import(oracle("src/ui/chrome/AppShell.tsx"));
const composerModel: Any = await import(oracle("src/ui/chrome/composer/composerModel.ts"));

/** The isolated data folder `panel_lib.ts` set up (the parent of the isolated home). */
export const ISOLATED_ROOT = dirname(process.env.HOME ?? "/");

/** `value` with the isolated data folder written as `/fixture`, so no path of this machine is kept. */
export function scrub<T>(value: T): T {
  return JSON.parse(JSON.stringify(value).split(ISOLATED_ROOT).join("/fixture"));
}

/** The app layout budget AppShell publishes on `screen` for a terminal of `cols` x `rows`. */
export function appLayoutBudget(cols: number, rows: number, screen: string): Any {
  const viewport = layoutModule.createTerminalViewport(cols, rows);
  const composerRows = composerModel.measureBottomComposerRows({
    permissionPending: false,
    layout: viewport,
    width: layoutModule.getContentWidth(cols),
    uiState: { kind: "IDLE" },
    value: "",
    cursor: 0,
  });
  let seen: Any = null;
  const Probe = () => {
    seen = React.useContext(layoutModule.AppLayoutBudgetContext);
    return null;
  };
  ink.renderToString(
    h(themeModule.ThemeProvider, { theme: "dark" },
      h(appShellModule.AppShell, {
        layout: viewport,
        screen,
        authState: "authenticated",
        workspaceLabel: "fixture",
        staticEvents: [],
        activeEvents: [],
        uiState: { kind: "IDLE" },
        panel: h(Probe),
        composer: h(ink.Text, null, "composer"),
        composerRows,
      })),
    { columns: cols },
  );
  if (!seen) throw new Error(`AppShell published no layout budget at ${cols}x${rows}`);
  return seen;
}

/** Every layout context AppShell gives the panel on `screen`, the budget included. */
export interface ShellContexts extends PanelContexts {
  appLayoutBudget: Any;
  /** The terminal viewport OverlayPanels passes as the `layout` prop. */
  layout: Any;
}

export function shellContexts(cols: number, rows: number, screen: string): ShellContexts {
  return {
    ...panelContexts(cols, rows, screen, false),
    appLayoutBudget: appLayoutBudget(cols, rows, screen),
    layout: layoutModule.createTerminalViewport(cols, rows),
  };
}

/** `withContexts` plus the app layout budget, when the contexts carry one. */
export function withShell(theme: string, contexts: ShellContexts | null, element: Any): Any {
  const inner = contexts
    ? h(layoutModule.AppLayoutBudgetContext.Provider, { value: contexts.appLayoutBudget }, element)
    : element;
  return withContexts(theme, contexts, inner);
}
