// The script's environment (core/codemode.md, "Script environment"). The
// sandbox calls this once with its host functions, the script and the frozen
// time; it returns `{settle, end}`: `settle(n, outcome, json)` answers call
// `n`, and `end()` names the calls whose rejection nothing took. Only
// `execute`, `ToolError` and `console` are added; the host functions stay in
// this closure. Change it and the sandbox's RUNTIME changes too.
(function (host, script, now) {
  'use strict';
  const global = globalThis;
  const stringify = JSON.stringify;
  const parse = JSON.parse;
  // The script may replace a global: these stay the real ones.
  const RealString = String;
  const RealPromise = Promise;
  const then = RealPromise.prototype.then;

  // What is not deterministic goes: the clock, GC timing, and Atomics.wait
  // (it blocks the one thread, out of the interrupt's reach).
  for (const name of ['performance', 'navigator', 'WeakRef', 'FinalizationRegistry',
    'Atomics', 'SharedArrayBuffer']) {
    delete global[name];
  }

  const RealDate = Date;
  // `Date()` as text, from the UTC getters: the host's timezone must not
  // reach a script's output (the child runs with TZ=UTC, a replay may not).
  // The form is ECMAScript's date string with a zero offset.
  const DAY_NAMES = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
  const MONTH_NAMES = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun',
    'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
  const pad = (n, width) => RealString(n).padStart(width, '0');
  function dateText(ms) {
    const d = new RealDate(ms);
    const date = DAY_NAMES[d.getUTCDay()] + ' ' + MONTH_NAMES[d.getUTCMonth()] + ' '
      + pad(d.getUTCDate(), 2) + ' ' + pad(d.getUTCFullYear(), 4);
    const time = pad(d.getUTCHours(), 2) + ':' + pad(d.getUTCMinutes(), 2) + ':'
      + pad(d.getUTCSeconds(), 2);
    return date + ' ' + time + ' GMT+0000';
  }
  function FrozenDate(...args) {
    if (new.target === undefined) {
      return dateText(now);
    }
    return Reflect.construct(RealDate, args.length === 0 ? [now] : args, new.target);
  }
  Object.defineProperties(FrozenDate, {
    now: { value: ({ now() { return now; } }).now, writable: true, configurable: true },
    parse: { value: RealDate.parse, writable: true, configurable: true },
    UTC: { value: RealDate.UTC, writable: true, configurable: true },
    prototype: { value: RealDate.prototype },
    name: { value: 'Date' },
  });
  Object.defineProperty(RealDate.prototype, 'constructor', {
    value: FrozenDate, writable: true, configurable: true,
  });
  Object.defineProperty(Math, 'random', {
    value: function random() { return host.random(); }, writable: true, configurable: true,
  });

  class ToolError extends Error {
    constructor(code, message) {
      super(message);
      this.code = code;
    }
  }
  Object.defineProperty(ToolError.prototype, 'name', {
    value: 'ToolError', writable: true, configurable: true,
  });

  // An exception or a logged value as text: an Error as `Name: message`.
  function text(value) {
    if (typeof value === 'string') {
      return value;
    }
    try {
      if (!(value instanceof Error)) {
        const json = stringify(value);
        if (json !== undefined) {
          return json;
        }
      }
      return String(value);
    } catch (e) {
      return Object.prototype.toString.call(value);
    }
  }
  const line = (values) => values.map(text).join(' ');
  const console = {
    log(...values) { host.log(false, line(values)); },
    error(...values) { host.log(true, line(values)); },
  };

  // One `execute`'s promise and what the end must know about it: a call
  // whose rejection nothing took is a script error, not a line lost.
  const pending = Object.create(null);
  const made = [];
  const stateOf = new WeakMap();

  // The promise `execute` gives. Every way the script can take a rejection
  // reaches `then` with a rejection handler: `await p`, `p.catch(f)`,
  // `p.then(f, g)` and `Promise.all([p])`. A bare `p.then(f)` does not (the
  // rejection moves to the promise it returns, which is watched in turn), so
  // the call stays untaken until something down the chain takes it. The
  // runtime wraps `p` as a thenable because its constructor is not `Promise`.
  class Call extends RealPromise {
    then(onFulfilled, onRejected) {
      const state = stateOf.get(this);
      const takes = typeof onRejected === 'function';
      if (state !== undefined && takes) {
        state.taken = true;
      }
      const derived = then.call(this, onFulfilled, onRejected);
      if (state !== undefined && !takes) {
        stateOf.set(derived, state);
      }
      return derived;
    }
  }

  function execute(tool, args) {
    if (typeof tool !== 'string') {
      throw new TypeError('execute: the tool must be a string, as "backend.tool"');
    }
    const json = stringify(args === undefined ? {} : args);
    if (json === undefined) {
      throw new TypeError('execute: the args must be JSON');
    }
    const state = { n: 0, tool, taken: false, reason: undefined };
    const promise = new Call((resolve, reject) => {
      state.n = host.call(tool, json);
      pending[state.n] = { resolve, reject, state };
    });
    made.push(state);
    stateOf.set(promise, state);
    return promise;
  }
  function settle(n, outcome, json) {
    const call = pending[n];
    delete pending[n];
    const value = parse(json);
    if (outcome === 'ok') {
      call.resolve(value);
    } else {
      const error = new ToolError(outcome, typeof value === 'string' ? value : stringify(value));
      call.state.reason = error;
      call.reject(error);
    }
  }
  // The calls whose promise was rejected and whose rejection nothing took,
  // as the script's error ('' when there is none): the sandbox asks once
  // the body settled and every call is answered, so a handler the script
  // attached in between has run (core/codemode.md, "Output").
  function end() {
    const lost = [];
    for (const state of made) {
      if (!state.taken && state.reason !== undefined) {
        lost.push('execute(' + stringify(state.tool) + ') (call ' + state.n + '): '
          + text(state.reason));
      }
    }
    if (lost.length === 0) {
      return '';
    }
    return (lost.length === 1 ? 'unhandled rejection: ' : 'unhandled rejections: ')
      + lost.join('; ');
  }

  for (const [name, value] of [['Date', FrozenDate], ['execute', execute],
    ['ToolError', ToolError], ['console', console]]) {
    Object.defineProperty(global, name, { value, writable: true, configurable: true });
  }

  const AsyncFunction = (async function () {}).constructor;
  let body;
  try {
    body = new AsyncFunction(script);
  } catch (e) {
    host.finish(false, text(e));
    return { settle, end };
  }
  then.call(body(), (value) => {
    let json;
    try {
      json = stringify(value);
    } catch (e) {
      host.finish(false, 'the return value is not JSON: ' + text(e));
      return;
    }
    host.finish(true, json);
  }, (e) => host.finish(false, text(e)));
  return { settle, end };
})
