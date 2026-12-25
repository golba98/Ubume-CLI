//! The JavaScript that runs before a script does: its hooks, and how values leave it. Reference:
//! `dsh-workflow-worker-thread` `worker.cjs` (`realm.ts` and `runtime.ts`).
//!
//! It takes hold of the built-ins it needs before the script can replace them. What it counts and
//! decides about agents is in Rust, behind `native`. Every value crosses as JSON text.

use ubume_json::{Value, parse};

/// A function of `native` and `args` (JSON, or null) that sets up the globals and returns the
/// functions the engine calls: `drive(promise)`, `settle(seq, reply)` and `release()`, which
/// lets every call that waits for a place go on, to fail when the run is cancelled.
pub(super) const PRELUDE: &str = r#"(function (native, argsText) {
'use strict';
const global = globalThis;
const P = Promise, A = Array, S = Set, O = Object, Str = String, Num = Number, E = Error, W = WeakSet;
const isArray = A.isArray, keys = O.keys, getProto = O.getPrototypeOf, setProto = O.setPrototypeOf;
const symbols = O.getOwnPropertySymbols, define = O.defineProperty, create = O.create, freeze = O.freeze;
const isFinite = Num.isFinite, isInteger = Num.isInteger;
const stringify = JSON.stringify, parse = JSON.parse, apply = Reflect.apply;
const thenMethod = P.prototype.then;
const then = (promise, onValue, onError) => apply(thenMethod, promise, [onValue, onError]);
const bind = (object, name) => { const method = object[name]; return (self, ...rest) => apply(method, self, rest); };
const setHas = bind(S.prototype, 'has'), setAdd = bind(S.prototype, 'add'), setDelete = bind(S.prototype, 'delete');
const weakHas = bind(W.prototype, 'has'), weakAdd = bind(W.prototype, 'add');
const indexOf = bind(Str.prototype, 'indexOf'), slice = bind(Str.prototype, 'slice');
const put = (target, key, value) => define(target, key, { value, enumerable: true, writable: true, configurable: true });

// Errors of the hooks themselves: parallel() and pipeline() pass them on.
const fatal = new W();
const failure = (message) => {
  const error = new E(message);
  define(error, 'name', { value: 'WorkflowError', writable: true, configurable: true });
  weakAdd(fatal, error);
  return error;
};
const isFatal = (error) => typeof error === 'object' && error !== null && weakHas(fatal, error);

// What V8 would give as `stack`, with the frames of the script only.
const renderThrown = (error) => {
  try {
    const stack = error?.stack;
    if (native.isError(error) && typeof stack === 'string' && (stack === '' || indexOf(stack, '    at ') === 0)) {
      const name = error.name, message = error.message;
      const head = name === undefined ? 'Error' : Str(name);
      const text = message === undefined ? '' : Str(message);
      const title = head && text ? head + ': ' + text : head || text;
      const frames = native.frames(stack);
      return frames ? title + '\n' + frames : title;
    }
    if (typeof stack === 'string' && stack.length > 0) return stack;
    const message = error?.message;
    if (typeof message === 'string' && message.length > 0) return message;
    return Str(error);
  } catch {
    return '[unrenderable thrown value]';
  }
};

class MaterializeError extends E {
  constructor(path, reason) {
    super(path + ': ' + reason);
  }
}
const materialize = (value, path, seen) => {
  switch (typeof value) {
    case 'boolean':
    case 'string': return value;
    case 'number':
      if (!isFinite(value)) throw new MaterializeError(path, 'non-finite numbers are not JSON data');
      return value;
    case 'bigint': throw new MaterializeError(path, 'bigints are not JSON data');
    case 'function': throw new MaterializeError(path, 'functions are not plain JSON data');
    case 'symbol': throw new MaterializeError(path, 'symbols are not plain JSON data');
    case 'undefined': throw new MaterializeError(path, 'undefined is not JSON data');
  }
  if (value === null) return null;
  if (setHas(seen, value)) throw new MaterializeError(path, 'circular references are not JSON data');
  setAdd(seen, value);
  try {
    return isArray(value) ? materializeArray(value, path, seen) : materializeObject(value, path, seen);
  } finally {
    setDelete(seen, value);
  }
};
// The copies have no prototype, so that nothing the script adds to one changes how they are written.
const materializeArray = (value, path, seen) => {
  const out = [];
  setProto(out, null);
  for (let index = 0; index < value.length; index++) {
    if (!(index in value)) throw new MaterializeError(path + '[' + index + ']', 'sparse arrays are not JSON data');
    put(out, index, materialize(value[index], path + '[' + index + ']', seen));
  }
  const own = keys(value);
  for (let at = 0; at < own.length; at++) {
    const index = Num(own[at]);
    if (!isInteger(index) || index < 0 || index >= value.length) throw new MaterializeError(path + '.' + own[at], 'arrays with non-index properties are not JSON data');
  }
  if (symbols(value).length > 0) throw new MaterializeError(path, 'symbol-keyed properties are not plain JSON data');
  return out;
};
const materializeObject = (value, path, seen) => {
  const proto = getProto(value);
  if (proto !== null && getProto(proto) !== null) throw new MaterializeError(path, 'only plain objects and arrays are JSON data (exotic prototype)');
  if (symbols(value).length > 0) throw new MaterializeError(path, 'symbol-keyed properties are not plain JSON data');
  const out = create(null);
  const own = keys(value);
  for (let at = 0; at < own.length; at++) put(out, own[at], materialize(value[own[at]], path + '.' + own[at], seen));
  return out;
};
const materializeFromRealm = (value, root) => {
  if (value === undefined) return undefined;
  try {
    return materialize(value, root, new S());
  } catch (error) {
    if (error instanceof MaterializeError) throw error;
    throw new MaterializeError(root, 'reading the value threw: ' + renderThrown(error));
  }
};

const throwIfCancelled = () => {
  const message = native.cancelled();
  if (message) throw failure(message);
};
const SUPPORTED = ['label', 'phase', 'schema', 'provider', 'model'];
const DEFERRED = ['effort', 'isolation', 'agentType'];
const includes = (list, value) => {
  for (let at = 0; at < list.length; at++) if (list[at] === value) return true;
  return false;
};
const readAgentOptions = (raw) => {
  if (raw === undefined) return create(null);
  let opts;
  try {
    opts = materializeFromRealm(raw, 'agent() options');
  } catch (error) {
    throw failure('agent() options must be plain JSON data — ' + error.message);
  }
  if (typeof opts !== 'object' || opts === null || isArray(opts)) throw failure('agent() options must be an object');
  const own = keys(opts);
  for (let at = 0; at < own.length; at++) {
    const key = own[at];
    if (includes(SUPPORTED, key)) continue;
    if (includes(DEFERRED, key)) throw failure('agent() option "' + key + '" is deferred and not supported by this engine (supported: label, phase, schema, provider, model)');
    throw failure('agent() option "' + key + '" is not recognized (supported: label, phase, schema, provider, model)');
  }
  for (let at = 0; at < SUPPORTED.length; at++) {
    const key = SUPPORTED[at];
    if (key !== 'schema' && opts[key] !== undefined && typeof opts[key] !== 'string') throw failure('agent() option "' + key + '" must be a string');
  }
  if (opts.schema !== undefined) {
    const refused = native.schema(stringify(opts.schema));
    if (refused) throw failure('agent() schema is outside the supported subset — ' + refused);
  }
  return opts;
};
const defaultLabel = (prompt) => {
  const newline = indexOf(prompt, '\n');
  const line = newline === -1 ? prompt : slice(prompt, 0, newline);
  return line.length <= 48 ? line : slice(line, 0, 47) + '…';
};

let currentPhase;
const waiting = create(null);
// The calls that wait for a place, first come first served.
const parked = create(null);
let head = 0, tail = 0;
const next = () => {
  const go = parked[head];
  delete parked[head++];
  go();
};
const agent = async (prompt, rawOpts) => {
  throwIfCancelled();
  if (typeof prompt !== 'string' || prompt.length === 0) throw failure('agent() requires a non-empty prompt string');
  const opts = readAgentOptions(rawOpts);
  const seq = native.reserve();
  if (seq === 0) throw failure(native.cap());
  const request = create(null);
  request.prompt = prompt;
  request.label = opts.label ?? defaultLabel(prompt);
  request.phase = opts.phase ?? currentPhase;
  request.schema = opts.schema;
  request.provider = opts.provider;
  request.model = opts.model;
  // Until it has a place, what it asks stays here.
  if (!native.acquire()) {
    await new P((resolve) => { parked[tail++] = resolve; });
    throwIfCancelled();
  }
  const reply = await new P((resolve) => {
    waiting[seq] = resolve;
    native.request(seq, stringify(request));
  });
  if (reply.error !== undefined) throw failure(reply.error);
  return reply.ok;
};

const assertItemCap = (length, hook) => {
  const refused = native.items(length, hook);
  if (refused) throw failure(refused);
};
// Promise.all over `count` promises, made in order.
const all = (count, make) => new P((resolve, reject) => {
  const out = new A(count);
  let left = count;
  if (left === 0) resolve(out);
  for (let index = 0; index < count; index++) {
    then(make(index), (value) => {
      put(out, index, value);
      if (--left === 0) resolve(out);
    }, reject);
  }
});
const parallel = async (rawThunks) => {
  throwIfCancelled();
  if (!isArray(rawThunks)) throw failure('parallel() requires an array of zero-argument functions');
  const count = rawThunks.length;
  assertItemCap(count, 'parallel()');
  const thunks = new A(count);
  for (let index = 0; index < count; index++) {
    if (!(index in rawThunks)) continue;
    if (typeof rawThunks[index] !== 'function') throw failure('parallel() item ' + index + ' is not a function');
    put(thunks, index, rawThunks[index]);
  }
  const run = async (index) => {
    const thunk = thunks[index];
    if (thunk === undefined) return undefined;
    try {
      return await thunk();
    } catch (error) {
      if (isFatal(error)) throw error;
      return null;
    }
  };
  // Not returned as a promise: that would look up `then`, which the script can replace.
  return await all(count, run);
};
const pipeline = async (items, rawStages) => {
  throwIfCancelled();
  if (!isArray(items)) throw failure('pipeline() requires an items array');
  const count = items.length;
  assertItemCap(count, 'pipeline()');
  if (rawStages.length === 0) throw failure('pipeline() requires at least one stage function');
  for (let index = 0; index < rawStages.length; index++) {
    if (typeof rawStages[index] !== 'function') throw failure('pipeline() stage ' + index + ' is not a function');
  }
  const run = async (index) => {
    if (!(index in items)) return undefined;
    const item = items[index];
    let value = item;
    try {
      for (let at = 0; at < rawStages.length; at++) value = await apply(rawStages[at], undefined, [value, item, index]);
      return value;
    } catch (error) {
      if (isFatal(error)) throw error;
      return null;
    }
  };
  // Not returned as a promise: that would look up `then`, which the script can replace.
  return await all(count, run);
};
const phase = (title) => {
  throwIfCancelled();
  if (typeof title !== 'string' || title.length === 0) throw failure('phase() requires a non-empty title string');
  currentPhase = title;
  native.phase(stringify(title));
};
const log = (message) => {
  throwIfCancelled();
  if (typeof message !== 'string') throw failure('log() requires a message string');
  native.log(stringify(message));
};

const hooks = {
  agent: (prompt, opts) => agent(prompt, opts),
  parallel: (thunks) => parallel(thunks),
  // Not spread again: that would use the iterator of the script's arrays.
  pipeline: (items, ...stages) => pipeline(items, stages),
  phase: (title) => { phase(title); },
  log: (message) => { log(message); },
};
const names = keys(hooks);
for (let at = 0; at < names.length; at++) global[names[at]] = freeze(hooks[names[at]]);
global.args = typeof argsText === 'string' ? parse(argsText) : undefined;
// The reference's order, not that of code units. Locales and options are not looked at.
const compared = {
  localeCompare(that) {
    if (this === undefined || this === null) throw new TypeError('String.prototype.localeCompare called on null or undefined');
    return native.compare(stringify(Str(this)), stringify(Str(that)));
  },
};
define(Str.prototype, 'localeCompare', { value: compared.localeCompare, writable: true, configurable: true });
// V8 has no such function.
delete global.queueMicrotask;
// A V8 context has a console that writes nowhere.
const console = {};
const methods = ['debug', 'error', 'info', 'log', 'warn', 'dir', 'dirxml', 'table', 'trace', 'group',
  'groupCollapsed', 'groupEnd', 'clear', 'count', 'countReset', 'assert', 'profile', 'profileEnd',
  'time', 'timeLog', 'timeEnd', 'timeStamp'];
for (let at = 0; at < methods.length; at++) put(console, methods[at], () => {});
define(global, 'console', { value: console, writable: true, configurable: true });

const drive = async (script) => {
  try {
    const raw = await script;
    throwIfCancelled();
    if (raw === undefined) return native.done(true, 'null');
    let value;
    try {
      value = materializeFromRealm(raw, 'workflow result');
    } catch (error) {
      throw failure("the workflow's return value is not plain JSON data — " + error.message + '. Return only JSON-serializable objects/arrays/scalars.');
    }
    native.done(true, stringify(value));
  } catch (error) {
    native.done(false, stringify(renderThrown(error)));
  }
};
const settle = (seq, reply) => {
  const resolve = waiting[seq];
  delete waiting[seq];
  if (resolve !== undefined) resolve(parse(reply));
  // The place goes to the call that has waited longest.
  if (head < tail) next();
  else native.release();
};
const release = () => {
  while (head < tail) next();
};
return [drive, settle, release];
})"#;

/// The value of a JSON text the prelude wrote. A lone surrogate is dropped: a Rust string cannot
/// hold one.
pub(super) fn from_script(text: &str) -> Value {
    parse(text).unwrap_or(Value::Null)
}
