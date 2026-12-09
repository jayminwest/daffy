// vm-live proc-resume (xtask/src/live/procs.rs): a step that spins long enough for the test to
// stop daffy-proc.service on the run VM; the next pass replays call 1.
// The test saves it under a name of its own (for "vmlive-test"), with its
// agent-1 and its run's word, and deletes it after the run. A core test
// (crates/core/tests/procedures.rs) parses and compiles it as it is here.
export const meta = {
  name: "vmlive-test",
  description: "vm-live proc-resume: a long step, its VM stopped mid-run",
  limits: { timeout: "40m", max_passes: 3 },
  on_lost: "resume",
  notify: { failed: [] },
};

// Iterations of the spin step: about a minute of QuickJS on a run VM.
const SPIN = 3000000000;

export default async function (input) {
  const first = await step("first", () => "vmlive-word");
  const spun = await step("spin", () => {
    let i = 0;
    while (i < SPIN) i++;
    return i;
  });
  const last = await step("last", () => first + "-done");
  return { first, spun, last };
}
