/**
 * Goldens for the pure part of `config/persistence.ts`: `parseSettingsData`,
 * `serializeSettings`, `getDefaultSettings` and `extractLegacyRuntime` over a seeded corpus
 * of settings-file contents (see `config_files_corpus.ts`).
 *
 * Each case stores the data as JSON text, the parsed settings and their serialized form as
 * `JSON.stringify` writes them, and the legacy runtime (or that the reference threw). The
 * platform is the host's (`darwin`), which only decides how writable roots are compared.
 */
import { isolate, oracle, rng, runtimeInfo, writeGolden } from "../lib.ts";
import { settingsData } from "./config_files_corpus.ts";

isolate();
const persistence = await import(oracle("src/config/persistence.ts"));

const random = rng(8_122_026);

function legacyOf(data: unknown): unknown {
  try {
    return { runtime: persistence.extractLegacyRuntime(data) };
  } catch (error) {
    return { error: (error as Error).constructor.name };
  }
}

const FIXED: string[] = [
  "{}",
  "null",
  "[]",
  '"INVALID_JSON_STRING"',
  '{"backend":"codex-subprocess","model":"gpt-5.4-mini","mode":"suggest","reasoning_level":"medium"}',
  '{"ui":{"layout_style":"gemini-shell","theme":"purple","workspace_display_mode":"dir","terminal_title_mode":"dir","show_busy_loader":true}}',
  '{"directory_display_mode":"normal"}',
  '{"directoryDisplayMode":"simple"}',
  '{"update_check":{"enabled":false,"interval_hours":-1,"skipped_update_version":"v1.2.3"},"header":{"show_brand":false,"show_model":true,"show_context":true}}',
  '{"ui":{"customTheme":null}}',
  '{"ui":{"customTheme":null,"custom_theme":null}}',
  '{"ui":{"custom_theme":{"__proto__":{"a":1},"constructor":"c","10":"x","2":"y"}}}',
  '{"runtime":{"policy":{"writableRoots":"abc"}}}',
  '{"runtime":{"policy":{"writableRoots":5}}}',
  '{"runtime":{"policy":{"writableRoots":{}}}}',
  '{"runtime":[]}',
  '{"runtime":null,"model":"x"}',
];

const cases = [];
const texts = [...FIXED];
for (let index = 0; index < 1900; index += 1) texts.push(JSON.stringify(settingsData(random)));
for (const text of texts) {
  const data = JSON.parse(text);
  const parsed = persistence.parseSettingsData(data);
  cases.push({
    data: text,
    parsed: JSON.stringify(parsed),
    serialized: JSON.stringify(persistence.serializeSettings(parsed)),
    legacy: legacyOf(data),
  });
}

writeGolden("core", "config_files_settings.json", {
  runtime: runtimeInfo(),
  defaults: JSON.stringify(persistence.getDefaultSettings()),
  defaultUpdateCheck: JSON.stringify(persistence.DEFAULT_UPDATE_CHECK_SETTINGS),
  cases,
});
