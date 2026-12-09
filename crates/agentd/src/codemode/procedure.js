// A procedure (core/procedure.md, "Script environment"). The sandbox runs
// prelude.js first, with a script that never settles; this adds agent, step,
// execute and ProcError, takes away ToolError, and makes Date the run clock:
// the run's started_at until call 1 is answered, then the ended_at of the
// last answered call. It returns the driver's functions. Change it and
// procedure.rs's RUNTIME changes too.
(function (host, inputJson, startedAt) {
  'use strict';
  const global = globalThis;
  const stringify = JSON.stringify;
  const parse = JSON.parse;
  const RealString = String;
  const RealPromise = Promise;
  const then = RealPromise.prototype.then;
  const resolved = (v) => RealPromise.resolve(v);
  // The prelude's Date: `new BaseDate(ms)` is a real date.
  const BaseDate = Date;
  let clock = startedAt;

  const DAY_NAMES = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
  const MONTH_NAMES = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun',
    'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
  const pad = (n, width) => RealString(n).padStart(width, '0');
  function dateText(ms) {
    const d = new BaseDate(ms);
    return DAY_NAMES[d.getUTCDay()] + ' ' + MONTH_NAMES[d.getUTCMonth()] + ' '
      + pad(d.getUTCDate(), 2) + ' ' + pad(d.getUTCFullYear(), 4) + ' '
      + pad(d.getUTCHours(), 2) + ':' + pad(d.getUTCMinutes(), 2) + ':'
      + pad(d.getUTCSeconds(), 2) + ' GMT+0000';
  }
  function ClockDate(...args) {
    if (new.target === undefined) {
      return dateText(clock);
    }
    return Reflect.construct(BaseDate, args.length === 0 ? [clock] : args, new.target);
  }
  Object.defineProperties(ClockDate, {
    now: { value: ({ now() { return clock; } }).now, writable: true, configurable: true },
    parse: { value: BaseDate.parse, writable: true, configurable: true },
    UTC: { value: BaseDate.UTC, writable: true, configurable: true },
    prototype: { value: BaseDate.prototype },
    name: { value: 'Date' },
  });
  Object.defineProperty(BaseDate.prototype, 'constructor', {
    value: ClockDate, writable: true, configurable: true,
  });

  class ProcError extends Error {
    constructor(code, message, n) {
      super(message);
      this.code = code;
      this.n = n;
    }
  }
  Object.defineProperty(ProcError.prototype, 'name', {
    value: 'ProcError', writable: true, configurable: true,
  });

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
      return RealString(value);
    } catch (e) {
      return Object.prototype.toString.call(value);
    }
  }
  // An exception with the line it was thrown at, when its stack says.
  function where(e) {
    const at = e !== null && typeof e === 'object' ? /:(\d+):(\d+)/.exec(RealString(e.stack || '')) : null;
    return at ? text(e) + ' at line ' + at[1] + ':' + at[2] : text(e);
  }

  let inStep = false;
  const pending = Object.create(null);
  const steps = Object.create(null);
  function nested(what) {
    return RealPromise.reject(new ProcError('nested_call',
      what + ' inside a step: a step may not call agent, step or execute. Make the call outside it.', 0));
  }
  function call(kind, name, json, fn) {
    return new RealPromise((resolve, reject) => {
      const n = host.proc_call(kind, name, json);
      pending[n] = { resolve, reject };
      if (fn !== undefined) {
        steps[n] = fn;
      }
    });
  }
  function agent(opts) {
    if (inStep) {
      return nested('agent()');
    }
    if (opts === null || typeof opts !== 'object') {
      throw new TypeError('agent: opts must be an object with a prompt');
    }
    const json = stringify(opts);
    return call('agent', typeof opts.label === 'string' ? opts.label : 'agent', json);
  }
  function step(name, fn) {
    if (inStep) {
      return nested('step()');
    }
    if (typeof name !== 'string' || typeof fn !== 'function') {
      throw new TypeError('step: give a name (a string) and a function');
    }
    return call('step', name, '{}', fn);
  }
  function execute(tool, args) {
    if (inStep) {
      return nested('execute()');
    }
    if (typeof tool !== 'string') {
      throw new TypeError('execute: the tool must be a string, as "backend.tool"');
    }
    const json = stringify(args === undefined ? {} : args);
    if (json === undefined) {
      throw new TypeError('execute: the args must be JSON');
    }
    return call('execute', tool, json);
  }

  // Step n runs its fn. The driver runs every job it enables, then asks
  // stepEnd(n): nothing else runs meanwhile, so fn sees one state.
  function runStep(n) {
    const fn = steps[n];
    const out = { state: 'pending' };
    steps[n] = out;
    inStep = true;
    let value;
    try {
      value = fn();
    } catch (e) {
      out.state = 'error';
      out.message = where(e);
      return;
    }
    then.call(resolved(value), (v) => { out.state = 'ok'; out.value = v; },
      (e) => { out.state = 'error'; out.message = where(e); });
  }
  // [outcome, value]: ok and the value's JSON text, else the code and its message.
  function stepEnd(n) {
    inStep = false;
    const out = steps[n];
    delete steps[n];
    if (out.state === 'pending') {
      return ['step_error', 'the step awaits a promise that nothing settles'];
    }
    if (out.state === 'error') {
      return ['step_error', out.message];
    }
    let json;
    try {
      json = stringify(out.value);
    } catch (e) {
      return ['bad_value', 'the step value is not JSON: ' + text(e)];
    }
    if (json === undefined) {
      return ['bad_value', 'the step value is not JSON: return a value, not undefined or a function'];
    }
    return ['ok', json];
  }
  function settle(n, outcome, json, endedAt) {
    clock = endedAt;
    const call = pending[n];
    delete pending[n];
    delete steps[n];
    const value = parse(json);
    if (outcome === 'ok') {
      call.resolve(value);
    } else {
      call.reject(new ProcError(outcome, typeof value === 'string' ? value : stringify(value), n));
    }
  }
  // The module evaluated (its promise) and its namespace: run the default export.
  function start(evaluated, namespace) {
    then.call(evaluated, () => {
      const main = namespace.default;
      if (typeof main !== 'function') {
        host.finish(false, 'script_invalid: the file has no default export function. '
          + 'Give export default async function (input) { ... }');
        return;
      }
      let value;
      try {
        value = main(parse(inputJson));
      } catch (e) {
        host.finish(false, 'script_error: ' + where(e));
        return;
      }
      then.call(resolved(value), (v) => {
        let json;
        try {
          json = stringify(v === undefined ? null : v);
        } catch (e) {
          host.finish(false, 'bad_result: the result is not JSON: ' + text(e));
          return;
        }
        if (json === undefined) {
          host.finish(false, 'bad_result: the result is not JSON: a function');
          return;
        }
        host.finish(true, json);
      }, (e) => host.finish(false, 'script_error: ' + where(e)));
    }, (e) => host.finish(false, 'script_error: ' + where(e)));
  }

  delete global.ToolError;
  for (const [name, value] of [['Date', ClockDate], ['agent', agent], ['step', step],
    ['execute', execute], ['ProcError', ProcError]]) {
    Object.defineProperty(global, name, { value, writable: true, configurable: true });
  }
  return { settle, runStep, stepEnd, start };
})
