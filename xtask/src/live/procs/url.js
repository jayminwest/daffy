// vm-live proc-url (xtask/src/live/procs.rs): a run started by one curl to the trigger URL.
// The test saves it under a name of its own (for "vmlive-test"), with its
// agent-1 and its run's word, and deletes it after the run. A core test
// (crates/core/tests/procedures.rs) parses and compiles it as it is here.
export const meta = {
  name: "vmlive-test",
  description: "vm-live proc-url: the trigger URL's body back as the result",
  trigger: { url: true },
  limits: { timeout: "20m", max_passes: 1 },
  on_lost: "fail",
  notify: { failed: [] },
};

export default async function (input) {
  return { kind: input.trigger.kind, body: input.body };
}
