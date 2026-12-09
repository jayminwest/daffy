// vm-live proc-run (xtask/src/live/procs.rs): a step and an agent call on a new run VM.
// The test saves it under a name of its own (for "vmlive-test"), with its
// agent-1 and its run's word, and deletes it after the run. A core test
// (crates/core/tests/procedures.rs) parses and compiles it as it is here.
export const meta = {
  name: "vmlive-test",
  description: "vm-live proc-run: a step and an agent call",
  limits: { timeout: "20m", cost: 0.5, max_passes: 1 },
  on_lost: "fail",
  notify: { failed: [] },
};

export default async function (input) {
  const word = await step("word", () => "vmlive-word");
  const reply = await agent({
    label: "echo",
    definition: "daffy-agent-1",
    tools: [],
    prompt: "Reply with the word " + word + " and nothing else.",
  });
  return { word, text: reply.text, steps: reply.steps };
}
