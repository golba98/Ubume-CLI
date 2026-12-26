/**
 * Goldens for `ubume_core::session::persisted_response`: the activity summary saved with a
 * reply and the assistant message persisted for completed, canceled and failed runs. Commands
 * and error lines are cut at UTF-16 offsets that land inside surrogate pairs and after spaces,
 * so the goldens carry the reference's lone surrogates; a reader drops them, as it does when
 * it reads a file the reference wrote.
 */
import { int, load, pick, rng, writeGolden } from "../lib.ts";
import { TEXTS, text } from "./session_model_corpus.ts";

const persisted = await load("src/session/persistedResponse.ts");
const random = rng(81226);
const OPERATIONS = ["created", "modified", "deleted"];
const STATUSES = ["completed", "canceled", "failed"];

function command(): string {
  const roll = random();
  if (roll < 0.3) return pick(random, ["ls", "npm test", "  npm   test  ", "git status", "", "   ", "write_file index.html"]);
  if (roll < 0.5) return `${"c".repeat(int(random, 70, 82))}${pick(random, ["😀", " 😀", "  x", "é", "\t\n z"])}${text(random)}`;
  return text(random);
}

function fileActivity(): { path: string; operation: string }[] {
  const paths = ["index.html", "src/game.js", " padded.ts ", "", "   ", "new.js", "漢字.md", "😀.txt", "a\nb"];
  return Array.from({ length: random() < 0.15 ? int(random, 18, 26) : int(random, 0, 6) }, (_, index) => ({
    path: random() < 0.7 ? pick(random, paths) : `f${index}.js`,
    operation: pick(random, OPERATIONS),
  }));
}

function errorMessage(): string | undefined {
  const roll = random();
  if (roll < 0.2) return undefined;
  if (roll < 0.35) return `\n${"e".repeat(int(random, 195, 203))}${pick(random, ["😀", " 😀", "  tail"])}\nsecond`;
  if (roll < 0.5) return pick(random, ["", "\n\n", "  \n  first  \nsecond", "\nLocal agent request failed: continuation stopped.\n\nBackend: local"]);
  return text(random);
}

const summaries: unknown[] = [];
for (let index = 0; index < 1500; index += 1) {
  const toolCommands = Array.from({ length: random() < 0.15 ? int(random, 9, 14) : int(random, 0, 5) }, command);
  if (random() < 0.3 && toolCommands.length) toolCommands.push(toolCommands[0] as string);
  const activity = fileActivity();
  summaries.push({ toolCommands, fileActivity: activity, summary: persisted.formatRunActivitySummary(toolCommands, activity) });
}

const messages: unknown[] = [];
for (let index = 0; index < 1500; index += 1) {
  const input: Record<string, unknown> = {
    status: pick(random, STATUSES),
    streamedText: random() < 0.3 ? pick(random, ["", "   ", "\n"]) : text(random),
    toolCommands: Array.from({ length: int(random, 0, 3) }, command),
    fileActivity: random() < 0.5 ? [] : fileActivity(),
  };
  if (random() < 0.5) input.renderedResponse = random() < 0.2 ? pick(random, ["", "  "]) : text(random);
  if (random() < 0.5) input.completeResponse = random() < 0.2 ? pick(random, ["", "  "]) : text(random);
  const error = errorMessage();
  if (error !== undefined) input.errorMessage = error;
  const message = persisted.buildPersistedAssistantMessage(input);
  messages.push({ input, message: message ?? null });
}

const selections = [];
for (const rendered of [undefined, "", "final answer", ...TEXTS.slice(0, 6)]) {
  for (const complete of [undefined, "", "streamed answer"]) {
    selections.push({
      rendered: rendered ?? null,
      complete: complete ?? null,
      selected: persisted.selectPersistedAssistantResponse(rendered, complete) ?? null,
    });
  }
}

writeGolden("core", "session_model_persisted_response.json", { summaries, messages, selections });
