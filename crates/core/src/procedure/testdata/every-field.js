/* Every meta field, in every literal form the header allows. */
// A line comment before the header.
export const meta = {
  'name': 'ci-failure',
  "description": 'Diagnose a CI failure \u2014 one line.',
  trigger: {
    schedule: [
      { cron: "*/15 9-17 * * 1-5", tz: "UTC", catch_up: true, },
    ],
    agents: ["pm", "lead-2"],
    url: true,
    fleet: [{ kind: "alert", code: "agent_down" }, { kind: "run_ended", procedure: "nightly-review" }],
    slack: [{ agent: "pm", channel: "C0123ABC", match: "deploy (failed|broke)" }],
  },
  limits: {
    timeout: "90m", cost: 0.5, parallel: 16, max_calls: 10000,
    concurrency: 2, queue_max: 0, max_passes: 10,
  },
  vm: { size: "large" },
  on_lost: "restart",
  notify: { succeeded: [], failed: ["operator", "agent:pm"], cancelled: ["operator"] },
} // no semicolon: the script starts on the next line
export default async function (input) {
  return input.body;
}
