// A JS plug-in (core/harness.md, "Sandbox"). The sandbox runs prelude.js
// first, with an empty script: it froze Date at input.now, seeded
// Math.random from the input and added console. This takes away what a
// plug-in must not have (execute, ToolError), then calls the source as the
// body of a function of one parameter, input, and finishes with its return
// value. A throw ends the run as an exception. A returned promise is bad
// output: nothing a plug-in could await exists.
(function (host, source, json) {
  'use strict';
  delete globalThis.execute;
  delete globalThis.ToolError;
  const plugin = new Function('input', source);
  const value = plugin(JSON.parse(json));
  if (value !== null && (typeof value === 'object' || typeof value === 'function')
    && typeof value.then === 'function') {
    host.finish(false, 'bad output: the function returned a promise. A plug-in is not async: '
      + 'return the value itself.');
    return;
  }
  let text;
  try {
    text = JSON.stringify(value);
  } catch (e) {
    host.finish(false, 'bad output: the return value is not JSON: ' + String(e));
    return;
  }
  host.finish(true, text);
})
