// alert-triage: triage a fleet alert as fleetd raises it. The script
// reads the fleet's state around the alert through the fleet tools, one
// cheap agent call sorts it (act now, watch, or noise) and names the
// operator's next command, and the triage goes to daffy-pm. Reads only:
// it acknowledges, pauses and restarts nothing.
//
// Save it:   daffy proc add alert-triage procedures/alert-triage.js
// Grants:    daffy tools grant proc:alert-triage fleet.status
//            daffy tools grant proc:alert-triage fleet.alerts
//            daffy tools grant proc:alert-triage fleet.events
// Run once:  daffy proc run alert-triage --args '{"event":{"seq":1,"kind":"alert","agent":"daffy-pm","payload":{"code":"agent_down","text":"test"}}}' --wait
//
// Not proc_failed: a failed triage raises one, and the chain would end
// only at daffy.fleet.proc.maxDepth.
export const meta = {
  name: "alert-triage",
  description: "Triage a fleet alert as it is raised: act now, watch or noise; report to daffy-pm.",
  trigger: {
    fleet: [
      { kind: "alert", code: "agent_down" },
      { kind: "alert", code: "replication_lag" },
      { kind: "alert", code: "replica_corrupt" },
      { kind: "alert", code: "budget" },
      { kind: "alert", code: "fleet_budget" },
      { kind: "alert", code: "disk_low" },
      { kind: "alert", code: "exe_api_down" },
      { kind: "alert", code: "exe_proc_down" },
      { kind: "alert", code: "tool_backend_down" },
      { kind: "alert", code: "proc_vm_orphan" },
    ],
    agents: ["daffy-pm"],
  },
  limits: { timeout: "15m", cost: 0.5, parallel: 3, max_calls: 10, queue_max: 20 },
  on_lost: "resume",
  notify: { succeeded: ["agent:daffy-pm"], failed: ["operator"] },
};

const TRIAGER = "anthropic/claude-haiku-4.5";
const PROVIDER = { provider: { upstream: "amazon-bedrock" } };
// The events of the alert's agent before the alert that the agent call sees.
const BEFORE = 40;

function json(value) {
  if (typeof value !== "string") return value;
  try {
    return JSON.parse(value);
  } catch {
    return value;
  }
}

// The alert: the fleet trigger's row, or args.event of a manual run.
function alertOf(input) {
  const e = input.event || (input.args && input.args.event);
  if (!e || typeof e !== "object") throw new Error("no alert: a fleet trigger gives input.event; a manual run needs args.event");
  const p = e.payload && typeof e.payload === "object" ? e.payload : {};
  return {
    seq: Number(e.seq) || 0,
    ts: e.ts || null,
    agent: e.agent || null,
    code: String(p.code || e.code || "unknown"),
    text: String(p.text || e.text || ""),
  };
}

// A fleet tool's answer, or its error as a value: one missing grant
// leaves the triage with less, not with none.
async function read(tool, args) {
  try {
    return json(await execute(tool, args));
  } catch (e) {
    return { error: e.code + ": " + e.message };
  }
}

export default async function (input) {
  const alert = await step("alert", () => alertOf(input));
  const who = alert.agent ? { agent: alert.agent } : {};
  const [status, recent, events] = await Promise.all([
    read("fleet.status", who),
    read("fleet.alerts", { open: false, since: "24h", limit: 20, ...who }),
    alert.agent
      ? read("fleet.events", { agent: alert.agent, after: Math.max(0, alert.seq - BEFORE), limit: BEFORE })
      : Promise.resolve(null),
  ]);

  const triage = await agent({
    label: "triage",
    model: TRIAGER,
    harness: PROVIDER,
    tools: [],
    context: {
      identity:
        "You triage alerts of a Daffy fleet: durable agents, each on its own VM, supervised by fleetd. " +
        "The operator runs `daffy` on the fleet VM (daffy fleet status, daffy fleet alerts, daffy restore, " +
        "daffy fleet kill). Use only the facts you are given. Be brief.",
    },
    prompt:
      "Alert " + alert.code + (alert.agent ? " about " + alert.agent : " about the fleet") +
      " (fleet event " + alert.seq + "): " + alert.text + "\n\n" +
      "Fleet status: " + JSON.stringify(status) + "\n\n" +
      "Alerts of the last 24 h: " + JSON.stringify(recent) + "\n\n" +
      (events ? "The agent's fleet events before it: " + JSON.stringify(events) + "\n\n" : "") +
      "Answer in this form, at most 150 words:\n" +
      "SEVERITY: act-now | watch | noise\n" +
      "WHY: one or two sentences: what happened and whether it repeats.\n" +
      "NEXT: the one command or check the operator should run first, or none.",
  });

  const severity = (/SEVERITY:\s*(act-now|watch|noise)/.exec(triage.text) || [])[1] || "unknown";
  return { alert, severity, triage: triage.text };
}
