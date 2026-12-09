// vm-live proc-budget (xtask/src/live/procs.rs): two agent calls under a cost the first one spends;
// the second is refused, then a push that raises it and a resume end the run.
// The test saves it under a name of its own (for "vmlive-test"), with its
// agent-1 and its run's word, and deletes it after the run. A core test
// (crates/core/tests/procedures.rs) parses and compiles it as it is here.
export const meta = {
  name: "vmlive-test",
  description: "vm-live proc-budget: limits.cost stops the run",
  limits: { timeout: "20m", cost: 0.0001, max_passes: 3 },
  on_lost: "fail",
  notify: { failed: [] },
};

export default async function (input) {
  const one = await agent({
    label: "one",
    definition: "daffy-agent-1",
    tools: [],
    prompt: "Write three sentences about the sea. vmlive-word",
  });
  const two = await agent({
    label: "two",
    definition: "daffy-agent-1",
    tools: [],
    prompt: "Reply with the word ok.",
  });
  return { one: one.cost, two: two.cost };
}
