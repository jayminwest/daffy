// vm-live proc-fork (xtask/src/live/procs.rs): three steps; the test forks the finished run at call 2.
// The test saves it under a name of its own (for "vmlive-test"), with its
// agent-1 and its run's word, and deletes it after the run. A core test
// (crates/core/tests/procedures.rs) parses and compiles it as it is here.
export const meta = {
  name: "vmlive-test",
  description: "vm-live proc-fork: three steps, forked at call 2",
  limits: { timeout: "20m", max_passes: 1 },
  on_lost: "fail",
  notify: { failed: [] },
};

export default async function (input) {
  const a = await step("a", () => "vmlive-word");
  const b = await step("b", () => Math.floor(Math.random() * 1000000));
  const c = await step("c", () => a + "-" + b);
  return { a, b, c };
}
